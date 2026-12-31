//! Zen Mode primitives — `pr_create`, `ci_watch`, `pr_merge`.
//!
//! Each function does one thing. The orchestrator sequences them per its
//! Merge Conditions policy; no primitive implies what the next should do.
//! Same shape as the readiness probe primitives: Rust performs the I/O,
//! the orchestrator's prompt makes the decisions.
//!
//! `pr_create` resolves the task's durable named branch through its assigned
//! workspace repository, without trusting that workspace's current checkout.
//! `ci_watch` and `pr_merge` run on the project's first local machine — by
//! convention the hub — because by the time the orchestrator is watching CI
//! the branch is already on origin and gh is happy from any checkout of the
//! repo.
//!
//! CI polling uses one GraphQL snapshot per iteration so the PR head, latest
//! commit, check results, and requiredness all come from the same response.
//! This keeps the timeout in stdlib timers and prevents head movement between
//! separate metadata and check-result commands from authorizing a merge.
//!
//! ## Probe vs. the hub's primary checkout
//!
//! The readiness probe runs entirely inside a throwaway *detached* worktree and
//! only advances the durable task ref (via compare-and-swap) after every fact
//! and local check has inspected the exact reviewed commit. Advancing that ref
//! is the one moment the probe touches shared repository state, and git refuses
//! to move a ref that is HEAD of a live worktree.
//!
//! The hub's **primary** checkout (`machine.work_dir`, the repository's main
//! worktree) can legitimately end up parked on a task branch — a human left it
//! there, or `shelbi merge --rebase` (`integrate_branch`) ran `git rebase
//! <target> <branch>`, which checks the branch out first and, if the rebase
//! conflicts and bails before the follow-up `checkout <target>`, leaves the
//! primary sitting on `<branch>`. A repo cloned without a local default branch
//! (only `origin/main`) has no natural branch to rest on, so the primary stays
//! pinned to whatever was last checked out. None of this involves an active
//! worker, so [`free_task_ref_for_advance`] self-recovers by detaching the
//! primary in place (working tree untouched) rather than dead-ending the probe.
//! A *linked* `.shelbi/wt/*` worktree holding the branch is a real worker
//! collision and still blocks, with a structured error naming it and the fix.

use std::path::{Component, Path, PathBuf};
use std::process::Output;
use std::time::{Duration, Instant};

use serde::Serialize;
use shelbi_core::{
    checks_for_task_in_workflow, danger_paths_for_workflow, Column, Error, Host, Machine,
    MergeStrategy, PrState, Project, Result, ResultOutcome, StatusCategory, Issue, TransitionAction, Workflow, WorkflowStatus,
    WorkspaceSpec,
};

use crate::branch;
use crate::danger_glob::Glob;
use crate::git::{
    commit_subject, compose_pr_body, gh_pr_merge, locate_hub_workdir, locate_workspace_worktree,
    login_shell_prefix, lookup_merged_pr, lookup_open_pr_in_repository, lookup_origin_repository,
    lookup_origin_repository_selector, lookup_origin_repository_with_push_target,
    lookup_pr_identity, lookup_repository_governed, origin_push_target, parse_pr_number_from_url,
    pr_head_contains_tip, pr_title, repository_owner_and_name,
    resolve_branch_tip, run_in_dir, run_login_shell_script_with_deadline, squash_merge_subject,
    GovernedGh, MergedPr, RepositoryIdentity,
};
use crate::workspace::{rebase_workspace_branch_onto_default, workspace_worktree, RebaseOutcome};

/// How often `ci_watch` re-reads the atomic CI snapshot while waiting for the
/// pending bucket to clear. Matches gh's own `--watch` default.
const CI_POLL_INTERVAL: Duration = Duration::from_secs(10);

/// How long a no-required-checks PR whose head shows *no GitHub Actions check
/// runs at all* must be observed before an otherwise-passing snapshot is graded
/// green. This closes the premature-green race: in the seconds right after a
/// force-push, GitHub has not yet created the head commit's `app-ci` run, so the
/// only reported context can be an already-green third-party status (e.g.
/// Vercel). Until GitHub attaches an Actions run — or this grace elapses, which
/// means the repo/PR genuinely has no Actions CI (a docs-only diff that skips
/// every path filter) — the verdict stays pending instead of green. The grace
/// only ever delays a PR with zero Actions runs; a real code PR leaves the grace
/// window the instant its first Actions run attaches and is then graded on that
/// run's progress, so it adds no latency to normal CI.
pub(crate) const CI_SETTLE_GRACE: Duration = Duration::from_secs(60);

/// Which set of checks [`ci_watch`] is watching on this poll loop.
#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WatchMode {
    /// Poll `gh pr checks --required` — the strict path used when the
    /// target repo *does* configure branch-protection required status
    /// checks. Only the required set counts.
    Required,
    /// Poll `gh pr checks` (no `--required`) — the fallback used when
    /// the target repo has no required checks configured (unprotected
    /// branch or protected-but-no-required-set). Every check reported
    /// on the PR counts.
    AllReported,
}

/// Outcome of a `gh pr checks` poll loop. In required-checks mode the
/// verdict reflects only the required set; in all-reported mode it
/// reflects every check reported on the PR.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CiVerdict {
    /// All required checks finished in a passing bucket.
    Green,
    /// At least one required check landed in a failing bucket. We surface
    /// the first failing check by name with whatever short message the
    /// gh output gave us, so the orchestrator can quote it back to the
    /// user without needing to re-run gh.
    Red { check: String, summary: String },
    /// The user-supplied (or project-default) timeout fired before all
    /// required checks resolved.
    Timeout,
}

/// Result of a pinned Zen merge request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PrMergeOutcome {
    /// GitHub reports the PR landed; its merge SHA can still be pending.
    Merged(Option<String>),
}

/// Repository, base, and head provenance frozen by one successful Zen probe.
/// Every publication, CI, and merge command receives this exact bundle rather
/// than independently recomputing mutable workflow, remote, or ref state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PinnedPrIdentity {
    pub repository: String,
    pub repository_id: String,
    pub base_branch: String,
    pub base_sha: String,
    /// Exact squash integration commit constructed from `base_sha` and
    /// `head_sha`. This is the PR head CI grades and the only object Zen may
    /// lease onto the base ref.
    pub integration_sha: String,
    pub head_sha: String,
    /// The task branch tip as it stood *before* this probe's optional rebase —
    /// the commit the remote task branch is expected to still point at when
    /// `pr-create` publishes. Equal to `head_sha` when no rebase moved the
    /// branch. When the probe rebased onto a moved base, `head_sha` is the
    /// locally constructed (never-pushed) rebased head while this is the
    /// still-published pre-rebase head. `pr-create` accepts this OID as a
    /// legitimate remote tip to replace, because the flow itself rebased away
    /// from it — it is not a concurrent update.
    ///
    /// `None` when the caller (an older orchestrator prompt) did not supply it;
    /// the guard then falls back to its pre-existing reviewed-head /
    /// integration / ancestor acceptance, so the rebased-head case stays
    /// unpublishable exactly as it did before this field existed.
    pub published_head_sha: Option<String>,
}

impl PinnedPrIdentity {
    fn verify_repository(&self, repository: &RepositoryIdentity, phase: &str) -> Result<()> {
        if repository.selector != self.repository || repository.id != self.repository_id {
            return Err(Error::Other(format!(
                "repository identity changed after the Zen probe: expected {} (id {}), found \
                 {} (id {}) {phase}; refusing to continue the pinned PR flow (re-run \
                 `shelbi zen probe`)",
                self.repository,
                self.repository_id,
                repository.selector,
                repository.id
            )));
        }
        Ok(())
    }
}

impl CiVerdict {
    /// Single-line wire format printed on stdout by `shelbi zen ci-watch`.
    /// Colon-delimited so the orchestrator's prompt can match on prefix
    /// (`green` / `red:` / `timeout`) without parsing JSON. Internal
    /// colons in the check name and summary are flattened so the line
    /// stays exactly three fields.
    pub fn as_line(&self) -> String {
        match self {
            CiVerdict::Green => "green".to_string(),
            CiVerdict::Red { check, summary } => {
                let safe_check = check.replace(':', "_");
                let safe_summary = summary.replace(['\n', ':'], " ");
                let trimmed = safe_summary.trim();
                format!("red:{safe_check}:{trimmed}")
            }
            CiVerdict::Timeout => "timeout".to_string(),
        }
    }
}

/// Detect the "no required checks reported" message gh emits when the
/// target branch has no branch-protection required status checks
/// configured. Matched on message text — gh conflates this case with a
/// real failure by returning exit 1 in both, so the wire text is the
/// only disambiguator.
pub fn is_no_required_checks_message(stdout: &str, stderr: &str) -> bool {
    let needle = "no required checks reported";
    stdout.contains(needle) || stderr.contains(needle)
}

/// Detect gh's "no checks reported on the '<branch>' branch" message —
/// the zero-checks-at-all case. This is what `gh pr checks` (no
/// `--required`) prints when the PR has no checks whatsoever: e.g. a
/// docs-only diff whose path filters skip every CI workflow. Distinct
/// from [`is_no_required_checks_message`], which only appears under
/// `--required` and whose text ("no *required* checks reported") does
/// not contain this needle. When this fires in the all-reported
/// fallback there are no checks to grade, so `ci_watch` falls back to
/// the PR's merge state to decide green.
pub fn is_no_checks_reported_message(stdout: &str, stderr: &str) -> bool {
    let needle = "no checks reported";
    stdout.contains(needle) || stderr.contains(needle)
}

/// gh's `mergeStateStatus`, distilled to the three outcomes `ci_watch`'s
/// no-checks fallback cares about.
#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MergeReadiness {
    /// `CLEAN` — GitHub considers the PR mergeable with nothing pending.
    /// This is the only value the fallback treats as green.
    Clean,
    /// `UNKNOWN` / empty — GitHub hasn't finished computing mergeability.
    /// Transient; keep polling until it resolves or the deadline fires.
    Pending,
    /// Anything else (`BLOCKED`, `DIRTY`, `BEHIND`, `UNSTABLE`, `DRAFT`,
    /// `HAS_HOOKS`, ...) — not mergeable-and-green right now. Keep polling
    /// too: some of these clear on their own (a required review lands, the
    /// base updates) and the caller's deadline bounds the wait.
    Blocked,
}

/// Map a raw gh `mergeStateStatus` string to a [`MergeReadiness`].
#[cfg(test)]
fn classify_merge_state(status: &str) -> MergeReadiness {
    match status.trim().to_ascii_uppercase().as_str() {
        "CLEAN" => MergeReadiness::Clean,
        "" | "UNKNOWN" => MergeReadiness::Pending,
        _ => MergeReadiness::Blocked,
    }
}

/// What a single `gh pr checks` poll tells `ci_watch` to do next. Pure
/// function of the poll's exit code and output plus the current
/// [`WatchMode`], so the branchy verdict logic is unit-testable without
/// spawning gh.
#[cfg(test)]
#[derive(Debug, Clone, PartialEq, Eq)]
enum PollOutcome {
    /// Required-checks mode, exit 0 — every required check passed. Green
    /// outright; the strict path never consults merge state.
    Green,
    /// A watched check landed in a failing bucket. Surfaced verbatim.
    Red { check: String, summary: String },
    /// A watched check is still pending (gh exit 8). Sleep and re-poll.
    Pending,
    /// Required mode saw "no required checks reported" — switch to the
    /// all-reported fallback and re-poll immediately.
    FlipToAllReported,
    /// All-reported fallback: either every reported check passed, or the
    /// PR has no checks at all. Neither settles the verdict on its own —
    /// consult the PR's merge state and go green only when it's CLEAN.
    ConfirmMergeState,
}

/// Interpret one `gh pr checks` poll. `code` is the process exit code.
#[cfg(test)]
fn classify_poll(mode: WatchMode, code: i32, stdout: &str, stderr: &str) -> PollOutcome {
    match code {
        // 0 — every watched check passed.
        0 => match mode {
            WatchMode::Required => PollOutcome::Green,
            // In the fallback, all-green checks are necessary but not
            // sufficient: gate on merge state so a repo with only
            // non-required checks still lands on CLEAN before we call it.
            WatchMode::AllReported => PollOutcome::ConfirmMergeState,
        },
        // 8 — at least one watched check is still pending.
        8 => PollOutcome::Pending,
        // Any other non-zero — a failure, OR a "no (required) checks"
        // sentinel that gh conflates with failure via the same exit code.
        _ => match mode {
            WatchMode::Required => {
                if is_no_required_checks_message(stdout, stderr) {
                    PollOutcome::FlipToAllReported
                } else {
                    red_from_output(stdout, stderr)
                }
            }
            WatchMode::AllReported => {
                if is_no_checks_reported_message(stdout, stderr) {
                    // No checks exist at all — defer to merge state.
                    PollOutcome::ConfirmMergeState
                } else {
                    red_from_output(stdout, stderr)
                }
            }
        },
    }
}

/// Build a [`PollOutcome::Red`] from failing `gh pr checks` output,
/// falling back to the last output line when no row parses as a failure.
#[cfg(test)]
fn red_from_output(stdout: &str, stderr: &str) -> PollOutcome {
    let (check, summary) = first_failing_check(stdout).unwrap_or_else(|| {
        let fallback = stdout
            .lines()
            .last()
            .or_else(|| stderr.lines().last())
            .unwrap_or("")
            .trim()
            .to_string();
        ("unknown".to_string(), fallback)
    });
    PollOutcome::Red { check, summary }
}

/// How the PR-head verification tolerates GitHub's eventually-consistent PR
/// API. Immediately after a push the branch ref is authoritative, but the
/// PR object's `headRefOid` can still report the pre-push commit for a few
/// seconds. We re-read the PR view a bounded number of times, sleeping
/// `backoff` between attempts, before falling back to the authoritative remote
/// ref to classify the mismatch as transient (retry-safe) or real.
#[derive(Debug, Clone, Copy)]
struct PrHeadVerifyRetry {
    /// Total PR-view reads (>= 1). Attempt 1 is the initial read.
    attempts: u32,
    /// Fixed delay slept between attempts.
    backoff: Duration,
}

impl Default for PrHeadVerifyRetry {
    fn default() -> Self {
        // ~10s total across five gaps — comfortably longer than the PR API's
        // usual propagation lag without stalling the merge flow for minutes.
        Self {
            attempts: 6,
            backoff: Duration::from_secs(2),
        }
    }
}

/// Push the task's branch and open a PR, pinned to the exact branch commit
/// previously reviewed by a Zen probe. Idempotent: if an open PR for the
/// branch already exists, reuse it only after verifying that its head is the
/// exact task branch commit that was pushed.
pub fn pr_create_at_head(
    project: &Project,
    project_name: &str,
    task: &Issue,
    task_body: &str,
    expected: &PinnedPrIdentity,
) -> Result<u64> {
    require_github(project)?;
    let pr = pr_create_impl(
        project,
        project_name,
        task,
        task_body,
        expected,
        PrHeadVerifyRetry::default(),
    )?;
    // Creating or realigning the PR moved its head: `record_opened` replaces
    // the record and forgets the CI of the old one.
    if let (Ok((host, worktree)), Some(branch)) =
        (locate_workspace_worktree(project, task), task.branch.as_deref())
    {
        let wt = worktree.to_string_lossy();
        let repository = lookup_origin_repository(&host, &wt).ok();
        let repo = crate::pr_record::PrRepo {
            host: &host,
            wt: &wt,
            repository: repository.as_ref().map(|r| r.selector.as_str()),
        };
        crate::pr_record::record_opened(project, &repo, task, branch, pr, None);
    }
    crate::zen_flow::note_published(project, &task.id, pr, expected);
    Ok(pr)
}

fn pr_create_impl(
    project: &Project,
    project_name: &str,
    task: &Issue,
    task_body: &str,
    expected: &PinnedPrIdentity,
    head_retry: PrHeadVerifyRetry,
) -> Result<u64> {
    let (host, worktree) = locate_workspace_worktree(project, task)?;
    let wt = worktree.to_string_lossy().into_owned();
    // The probe already resolved workflow/dependency policy and froze the
    // resulting base. Do not reload mutable workflow config here. The durable
    // task branch recorded at dispatch and the probe identity are the only
    // cross-phase authorities.
    let branch = task
        .branch
        .as_deref()
        .filter(|branch| !branch.trim().is_empty())
        .ok_or_else(|| {
            Error::Other(format!(
                "task `{}` has no durable branch to publish; re-run dispatch and the Zen probe",
                task.id
            ))
        })?;
    shelbi_core::validate_branch(branch)
        .map_err(|error| Error::Other(format!("cannot publish task branch `{branch}`: {error}")))?;

    // Handoff detaches the finished worktree and immediately frees its slot.
    // A later dispatch may therefore put this worktree's HEAD on an unrelated
    // task while the old task remains assigned to the workspace in Review.
    // The surviving named task ref is the durable authority; the worktree is
    // only an execution anchor for git and gh.
    let local_ref = format!("refs/heads/{branch}");
    let branch_commit = format!("{local_ref}^{{commit}}");
    let operation_head = probe_head_sha(&host, &worktree, &branch_commit)?;
    if expected.head_sha != operation_head {
        return Err(Error::Other(format!(
            "task branch `{branch}` moved since it was probed: expected {}, found \
             {operation_head}; refusing to push or report a PR ready for CI or merge \
             (re-run `shelbi zen probe {}`)",
            expected.head_sha,
            task.id
        )));
    }

    let (origin_repository, push_target) =
        lookup_origin_repository_with_push_target(&host, &wt)?;
    expected.verify_repository(&origin_repository, "before publishing")?;
    let current_base_sha = remote_branch_sha(
        &host,
        &wt,
        &push_target,
        &expected.base_branch,
        "before publishing",
    )?;
    if current_base_sha != expected.base_sha {
        return Err(Error::Other(format!(
            "base `{}` moved after the Zen probe: expected {}, found {} before publishing; \
             refusing to create or reuse a PR (re-run `shelbi zen probe {}`)",
            expected.base_branch, expected.base_sha, current_base_sha, task.id
        )));
    }

    verify_integration_commit(
        &host,
        &wt,
        &expected.base_sha,
        &expected.head_sha,
        &expected.integration_sha,
    )?;

    // Publish the exact integration object as the PR head so hosted CI grades
    // the same commit the final base-ref lease may land. Replacing the remote
    // task ref is itself leased to the reviewed task head (or the already
    // published integration OID on retry); an unrelated update is never
    // overwritten.
    //
    // The probe may have rebased the branch onto a moved base, advancing the
    // durable local ref to a never-pushed `head_sha` while the remote tip still
    // holds the pre-rebase `published_head_sha`. That pre-rebase commit is the
    // flow's own prior state — the exact tip the probe rebased away from — so
    // it is an accepted lease target, not a concurrent update. `published_head`
    // comes from `--match-published-head-commit` when the orchestrator passes
    // it, and otherwise from the durable record the same probe wrote, so a
    // prompt that forgets the flag no longer dead-ends every branch whose base
    // moved after handoff. With neither, the ancestor/integration fallbacks
    // below apply exactly as before.
    let recorded_published_head = match expected.published_head_sha {
        Some(_) => None,
        None => crate::zen_flow::recorded_published_head(project, &task.id, expected),
    };
    let published_head = expected
        .published_head_sha
        .as_deref()
        .or(recorded_published_head.as_deref());
    let remote_task_head = optional_remote_branch_sha(&host, &wt, &push_target, branch)?;
    refuse_empty_integration_over_pr_head(
        &host,
        &worktree,
        &push_target,
        branch,
        task,
        expected,
        remote_task_head.as_deref(),
    )?;
    let remote_is_reviewed_ancestor = match remote_task_head.as_deref() {
        Some(oid)
            if oid != expected.head_sha
                && oid != expected.integration_sha
                && Some(oid) != published_head =>
        {
            let ancestor = run_in_dir(
                &host,
                &wt,
                &["git", "merge-base", "--is-ancestor", oid, &expected.head_sha],
            )?;
            ancestor.status.success()
                || verify_integration_commit(
                    &host,
                    &wt,
                    &expected.base_sha,
                    &expected.head_sha,
                    oid,
                )
                .is_ok()
        }
        _ => true,
    };
    if !remote_is_reviewed_ancestor {
        // With no pre-rebase tip pinned, the likeliest cause is the flow's own
        // rebase, not a foreign push: say how to pin it rather than sending the
        // caller back to a re-probe that changes nothing.
        let unpinned_hint = if published_head.is_none() {
            format!(
                " No pre-rebase tip was pinned: neither `--match-published-head-commit` nor a \
                 Zen flow record for this probe named one. If {} is the tip the probe rebased \
                 from, re-run `shelbi zen pr-create {}` with `--match-published-head-commit \
                 <published_head_sha>` from the probe report.",
                remote_task_head.as_deref().unwrap_or("(deleted)"),
                task.id
            )
        } else {
            String::new()
        };
        return Err(Error::Other(format!(
            "remote task branch `{branch}` moved to {}, which is none of the reviewed head {}, \
             the published integration {}, or the pre-rebase tip {} the probe recorded; refusing \
             to replace what looks like a concurrent update.{unpinned_hint} Re-run \
             `shelbi zen probe {}` — the probe re-reads the live remote tip, so if the branch \
             has simply settled at a new commit the fresh report reconciles it. If this recurs, \
             an actor outside this flow is pushing to `{branch}`; stop that push (or reassign \
             the branch) before retrying, because Zen will keep refusing to overwrite an \
             unreviewed remote head.",
            remote_task_head.as_deref().unwrap_or("(deleted)"),
            expected.head_sha,
            expected.integration_sha,
            published_head.unwrap_or("(none)"),
            task.id
        )));
    }
    let lease = format!(
        "--force-with-lease={local_ref}:{}",
        remote_task_head.as_deref().unwrap_or("")
    );
    let refspec = format!("{}:{local_ref}", expected.integration_sha);
    let push = run_in_dir(
        &host,
        &wt,
        &["git", "push", &lease, &push_target, "--", &refspec],
    )?;
    if !push.status.success() {
        let mut stderr = String::from_utf8_lossy(&push.stderr).into_owned();
        if !stderr.is_empty() && !stderr.ends_with('\n') {
            stderr.push('\n');
        }
        stderr.push_str(&format!(
            "shelbi: integration commit {} for reviewed task head {operation_head} was not \
             pushed; refusing to \
             reuse or create a PR because the remote branch may have been rewritten or diverged"
            , expected.integration_sha
        ));
        return Err(Error::Command {
            cmd: format!("git -C {wt} push {lease} <probed-repository> -- {refspec}"),
            status: push.status.to_string(),
            stderr: stderr.replace(&push_target, "<probed-repository>"),
        });
    }
    // Origin now holds the integration commit, put there by Shelbi. Say so
    // before anything below can fail, or a bounce's re-handoff would find
    // origin on a commit no record vouches for and block the push.
    record_integration_push(
        &host,
        &worktree,
        task,
        branch,
        remote_task_head.as_deref(),
        &expected.integration_sha,
    );
    verify_task_branch_head(
        &host,
        &worktree,
        branch,
        &operation_head,
        "while it was being pushed",
    )?;
    let current_repository = lookup_origin_repository(&host, &wt)?;
    expected.verify_repository(&current_repository, "after publishing")?;

    // Idempotency, after the push: an existing PR now has the opportunity to
    // advance to the reviewed task commit. Picking `state=open` intentionally;
    // a closed or merged PR for this branch is stale and a fresh push warrants
    // a fresh PR. A server-side push hook may also have opened a PR, so this
    // lookup covers both normal reuse and that race window.
    if let Some(num) =
        lookup_open_pr_in_repository(&project.name, &host, &wt, branch, &origin_repository)?
    {
        verify_pr_identity(
            &host,
            &worktree,
            branch,
            &expected.base_branch,
            &expected.base_sha,
            published_head,
            &origin_repository,
            &push_target,
            num,
            &operation_head,
            &expected.integration_sha,
            head_retry,
        )?;
        return Ok(num);
    }

    // The probe chose what the change is called when it built this commit
    // (`change_title`). The PR takes the same title.
    let title = commit_subject(&host, &wt, &expected.integration_sha)?;
    let task_path = shelbi_state::task_path(project_name, &task.id)?
        .to_string_lossy()
        .into_owned();
    let body = compose_pr_body(&host, &wt, &task.id, task_body, &task_path);
    verify_task_branch_head(
        &host,
        &worktree,
        branch,
        &operation_head,
        "before a new PR was created",
    )?;

    let out = run_in_dir(
        &host,
        &wt,
        &[
            "gh",
            "pr",
            "create",
            "--repo",
            &origin_repository.selector,
            "--head",
            branch,
            "--base",
            &expected.base_branch,
            "--title",
            &title,
            "--body",
            &body,
        ],
    )?;
    if !out.status.success() {
        return Err(Error::Command {
            cmd: format!(
                "gh pr create --repo {} --head {branch} --base {}",
                origin_repository.selector, expected.base_branch
            ),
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
    verify_pr_identity(
        &host,
        &worktree,
        branch,
        &expected.base_branch,
        &expected.base_sha,
        published_head,
        &origin_repository,
        &push_target,
        num,
        &operation_head,
        &expected.integration_sha,
        head_retry,
    )?;
    Ok(num)
}

/// Record `pr-create`'s push of `integration` to `origin/<branch>` the way the
/// handoff records its own pushes: a `push` line on `events.log` (hub-wide) and
/// the worktree's pushed-tip sidecar. The integration commit squashes the
/// reviewed head onto the base, so it is never an ancestor of a bounced
/// worker's next commit; the handoff push may force over it only because these
/// records name it as Shelbi's. `remote_before` is the tip the push leased
/// against. Recording is best-effort: the push already landed, and the Zen flow
/// record is the fallback provenance.
fn record_integration_push(
    host: &Host,
    worktree: &Path,
    task: &Issue,
    branch: &str,
    remote_before: Option<&str>,
    integration: &str,
) {
    fn short(sha: &str) -> &str {
        sha.get(..7).unwrap_or(sha)
    }
    let (status, detail) = match remote_before {
        Some(before) if before == integration => {
            ("up-to-date", format!("local={}", short(integration)))
        }
        Some(before) => (
            "force-pushed",
            format!("integration_{}..{}", short(before), short(integration)),
        ),
        None => ("pushed", format!("integration_(new)..{}", short(integration))),
    };
    let workspace = task.assigned_to.as_deref().unwrap_or_default();
    if let Err(e) = shelbi_state::append_push_event(&task.id, workspace, branch, status, &detail) {
        tracing::warn!(task = %task.id, error = %e, "pr-create push not recorded on events.log");
    }
    if let Err(e) = crate::workspace::record_pushed_tip(host, worktree, branch, integration) {
        tracing::warn!(task = %task.id, error = %e, "pr-create push not recorded in the pushed-tip sidecar");
    }
}

/// Prove that `pr` still names the exact reviewed task branch commit before
/// its number is allowed to reach CI watching or merging.
///
/// The structural fields (head/base branch, base OID, head repository) are
/// checked once and fail closed on mismatch. The head OID is treated
/// differently: GitHub's PR API is eventually consistent, so right after a push
/// the PR object can still report the pre-push commit even though the branch
/// ref already advanced. That single field is re-read with backoff
/// (`head_retry`). If it never converges, the authoritative remote branch ref
/// decides the verdict:
///
/// - remote ref == `pushed_head` → the branch is correct and GitHub's PR view
///   is merely lagging beyond our budget. Returns [`Error::TransientVerification`]
///   so the caller can retry the (idempotent) publish rather than treating it
///   as a hard mismatch — this is the false failure the guard used to report on
///   its own just-completed push.
/// - remote ref != `pushed_head` → the branch itself moved after our push (a
///   real concurrent update / wrong PR). Returns [`Error::Other`]: do not merge.
#[allow(clippy::too_many_arguments)]
fn verify_pr_identity(
    host: &Host,
    worktree: &std::path::Path,
    branch: &str,
    target: &str,
    expected_base_sha: &str,
    published_head: Option<&str>,
    origin_repository: &RepositoryIdentity,
    push_target: &str,
    pr: u64,
    reviewed_head: &str,
    pushed_head: &str,
    head_retry: PrHeadVerifyRetry,
) -> Result<()> {
    let wt = worktree.to_string_lossy().into_owned();
    verify_task_branch_head(
        host,
        worktree,
        branch,
        reviewed_head,
        "before its PR head was verified",
    )?;

    let attempts = head_retry.attempts.max(1);
    let mut last_head_oid = String::new();
    for attempt in 0..attempts {
        let identity = lookup_pr_identity(host, &wt, origin_repository, pr)?;
        verify_task_branch_head(
            host,
            worktree,
            branch,
            reviewed_head,
            "while its PR head was being verified",
        )?;
        verify_pr_structural_identity(
            host,
            worktree,
            &identity,
            branch,
            target,
            expected_base_sha,
            published_head,
            origin_repository,
            pr,
        )?;
        if identity.head_oid == pushed_head {
            return Ok(());
        }
        last_head_oid = identity.head_oid;
        if attempt + 1 < attempts {
            std::thread::sleep(head_retry.backoff);
        }
    }

    // The PR view still disagrees after every retry. The remote branch ref is
    // strongly consistent (unlike the PR object), so it is the tiebreaker
    // between "GitHub is slow" and "someone moved the branch".
    let remote_tip = optional_remote_branch_sha(host, &wt, push_target, branch)?;
    if remote_tip.as_deref() == Some(pushed_head) {
        return Err(Error::TransientVerification(format!(
            "open PR #{pr} for branch `{branch}` still reports head {last_head_oid} through \
             GitHub's API, but the branch ref already points at the pushed integration commit \
             {pushed_head}; GitHub's eventually-consistent PR view has not caught up. Re-run \
             `shelbi zen pr-create` (idempotent) once it propagates"
        )));
    }
    Err(Error::Other(format!(
        "open PR #{pr} for branch `{branch}` points to {last_head_oid}, but the reviewed \
         integration candidate is {pushed_head} (remote tip {}); refusing to report the stale \
         PR ready for CI or merge",
        remote_tip.as_deref().unwrap_or("absent")
    )))
}

/// Check every non-head field of a PR's identity against the reviewed
/// provenance. These fields do not lag GitHub's API the way the head OID does
/// right after a push, so a mismatch here is always a hard, non-retryable
/// refusal.
#[allow(clippy::too_many_arguments)]
fn verify_pr_structural_identity(
    host: &Host,
    worktree: &std::path::Path,
    identity: &crate::git::PrIdentity,
    branch: &str,
    target: &str,
    expected_base_sha: &str,
    published_head: Option<&str>,
    origin_repository: &RepositoryIdentity,
    pr: u64,
) -> Result<()> {
    if identity.head_ref != branch {
        return Err(Error::Other(format!(
            "open PR #{pr} reports head branch `{}`, but Shelbi pushed reviewed branch \
             `{branch}`; refusing to reuse a different PR",
            identity.head_ref
        )));
    }
    if identity.base_ref != target {
        return Err(Error::Other(format!(
            "open PR #{pr} for branch `{branch}` targets base `{}`, but this project requires \
             `{target}`; refusing to reuse or merge a PR into the wrong base",
            identity.base_ref
        )));
    }
    if identity.base_oid != expected_base_sha {
        // An auto-opened PR records the base ref's tip at handoff time. When the
        // base moves before the Zen probe runs, the probe rebases the branch
        // onto the current base, but the PR keeps reporting the pre-rebase base
        // until its head branch is pushed again — which `pr-create` has just
        // done. GitHub synchronizes the PR onto the reviewed base off that push,
        // so a recorded base equal to the flow's own prior state (the commit the
        // still-published pre-rebase head was built on) is not a base moving out
        // from under us; it is the base we are resynchronizing away from. Accept
        // it and let the push carry the PR forward. Any base the probe never
        // recorded stays a hard refusal.
        let accepts_prior_base = match published_head {
            Some(published_head) => base_is_flow_prior_state(
                host,
                worktree,
                &identity.base_oid,
                published_head,
                expected_base_sha,
            )?,
            None => false,
        };
        if !accepts_prior_base {
            return Err(Error::Other(format!(
                "open PR #{pr} for branch `{branch}` reports base `{target}` at {}, but the Zen \
                 probe reviewed base commit {expected_base_sha}; refusing to reuse or merge a PR \
                 after its base moved",
                identity.base_oid
            )));
        }
    }
    if identity.head_repository.id != origin_repository.id {
        return Err(Error::Other(format!(
            "open PR #{pr} for branch `{branch}` comes from repository `{}` (id {}), but \
             Shelbi pushed `{}` (id {}); refusing to reuse a same-named branch from another \
             repository",
            identity.head_repository.name_with_owner,
            identity.head_repository.id,
            origin_repository.name_with_owner,
            origin_repository.id
        )));
    }
    Ok(())
}

/// True when `base_oid` — the base a reused PR still reports — is the exact base
/// the flow's own handoff push saw: the commit the probe's still-published
/// pre-rebase head (`published_head`) was built on. That commit is the merge
/// base of the published head and the reviewed base (`reviewed_base`): the
/// probe rebased the branch from it onto `reviewed_base`, and the auto-opened
/// PR recorded it as its base. Recognizing it lets the head push `pr-create`
/// just performed resynchronize the PR onto `reviewed_base` instead of
/// dead-ending on the base-moved guard. Any other base — one the probe never
/// recorded — returns false so the caller still refuses. Reachability of
/// `published_head` is not assumed: if `merge-base` cannot resolve it the
/// answer is a conservative false.
fn base_is_flow_prior_state(
    host: &Host,
    worktree: &std::path::Path,
    base_oid: &str,
    published_head: &str,
    reviewed_base: &str,
) -> Result<bool> {
    let wt = worktree.to_string_lossy().into_owned();
    let out = run_in_dir(
        host,
        &wt,
        &["git", "merge-base", published_head, reviewed_base],
    )?;
    if !out.status.success() {
        return Ok(false);
    }
    let merge_base = String::from_utf8_lossy(&out.stdout).trim().to_string();
    Ok(!merge_base.is_empty() && merge_base == base_oid)
}

/// Re-read the durable task branch ref and require it to stay on the commit
/// this PR operation snapshotted. The assigned worktree's `HEAD` is
/// intentionally irrelevant because the slot may already serve another task.
fn verify_task_branch_head(
    host: &Host,
    worktree: &std::path::Path,
    branch: &str,
    expected_head: &str,
    context: &str,
) -> Result<()> {
    let local_ref = format!("refs/heads/{branch}^{{commit}}");
    let current_head = probe_head_sha(host, worktree, &local_ref)?;
    if current_head != expected_head {
        return Err(Error::Other(format!(
            "task branch `{branch}` moved from {expected_head} to {current_head} {context}; \
             refusing to report its PR ready for CI or merge"
        )));
    }
    Ok(())
}

/// Resolve one branch through the exact remote target whose repository
/// identity was frozen above. This avoids re-reading a mutable `origin`
/// between provenance verification and publication.
pub(crate) fn remote_branch_sha(
    host: &Host,
    wt: &str,
    remote: &str,
    branch: &str,
    phase: &str,
) -> Result<String> {
    let remote_ref = format!("refs/heads/{branch}");
    let out = run_in_dir(
        host,
        wt,
        &[
            "git",
            "ls-remote",
            "--exit-code",
            "--refs",
            remote,
            &remote_ref,
        ],
    )?;
    if !out.status.success() {
        return Err(Error::Command {
            cmd: format!(
                "git -C {wt} ls-remote --exit-code --refs <probed-repository> {remote_ref}"
            ),
            status: out.status.to_string(),
            stderr: String::from_utf8_lossy(&out.stderr)
                .replace(remote, "<probed-repository>"),
        });
    }
    let rows: Vec<_> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(str::to_string)
        .collect();
    let [row] = rows.as_slice() else {
        return Err(Error::Other(format!(
            "remote `{branch}` resolved to {} refs {phase}; refusing ambiguous base \
             provenance",
            rows.len()
        )));
    };
    let mut fields = row.split_whitespace();
    let sha = fields.next().unwrap_or("");
    let resolved_ref = fields.next().unwrap_or("");
    if sha.is_empty() || resolved_ref != remote_ref || fields.next().is_some() {
        return Err(Error::Other(format!(
            "remote `{branch}` returned malformed ref data {phase}; refusing ambiguous base \
             provenance"
        )));
    }
    Ok(sha.to_string())
}

fn optional_remote_branch_sha(
    host: &Host,
    wt: &str,
    remote: &str,
    branch: &str,
) -> Result<Option<String>> {
    let remote_ref = format!("refs/heads/{branch}");
    let out = run_in_dir(host, wt, &["git", "ls-remote", "--refs", remote, &remote_ref])?;
    if !out.status.success() {
        return Err(Error::Command {
            cmd: format!("git ls-remote --refs <probed-repository> {remote_ref}"),
            status: out.status.to_string(),
            stderr: String::from_utf8_lossy(&out.stderr).replace(remote, "<probed-repository>"),
        });
    }
    let stdout = String::from_utf8_lossy(&out.stdout);
    let mut lines = stdout.lines().filter(|line| !line.trim().is_empty());
    let first = lines.next();
    if lines.next().is_some() {
        return Err(Error::Other(format!(
            "remote returned multiple values for {remote_ref}; refusing an ambiguous lease"
        )));
    }
    first
        .map(|line| {
            line.split_whitespace()
                .next()
                .filter(|oid| !oid.is_empty())
                .map(str::to_string)
                .ok_or_else(|| Error::Other(format!("invalid ls-remote row `{line}`")))
        })
        .transpose()
}

/// Poll one atomic GitHub GraphQL snapshot until every watched check settles
/// or `timeout` elapses. `expected` is the exact repository/base/head identity
/// frozen by the probe. Every response binds that identity, latest commit,
/// requiredness, and check results; the response that observes green is also
/// the final provenance check.
///
/// Two modes, selected at runtime:
///
/// - **Required-checks mode** — when GitHub marks any rollup contexts as
///   required for this PR, only those contexts count.
/// - **All-reported fallback** — when no reported context is required,
///   Every check reported on the PR counts. In this mode a green
///   verdict is confirmed against the PR's `mergeStateStatus`: all
///   reported checks passing (or *no checks at all* — e.g. a docs-only
///   diff that skips every CI path filter) yields `green` only once gh
///   reports the PR `CLEAN`. Until then we keep polling.
///
/// The fallback supports repositories without protected required contexts
/// while the merge-state confirmation closes the zero-checks hole: a CLEAN PR
/// with no checks can be green, but a missing required context which has not
/// started yet leaves GitHub BLOCKED and keeps polling.
///
/// A rate limit, or a dropped connection, that ends before the timeout is waited
/// out and named on stderr. One that doesn't is an error.
pub fn ci_watch(
    project: &Project,
    pr: u64,
    expected: &PinnedPrIdentity,
    timeout: Duration,
) -> Result<CiVerdict> {
    require_github(project)?;
    ci_watch_with_poll_interval(project, pr, expected, timeout, CI_POLL_INTERVAL, CI_SETTLE_GRACE)
}

/// Refuse a PR or CI step on a project that isn't on GitHub, saying so
/// plainly ([`shelbi_state::git_host::not_on_github_message`]) instead of
/// letting `gh` fail with its own words.
fn require_github(project: &Project) -> Result<()> {
    if shelbi_state::git_host::for_project(project).on_github() {
        return Ok(());
    }
    Err(Error::Other(shelbi_state::git_host::not_on_github_message(project)))
}

fn ci_watch_with_poll_interval(
    project: &Project,
    pr: u64,
    expected: &PinnedPrIdentity,
    timeout: Duration,
    poll_interval: Duration,
    settle_grace: Duration,
) -> Result<CiVerdict> {
    let say = |line: &str| eprintln!("ci-watch: {line}");
    let verdict =
        poll_ci_until_verdict(project, pr, expected, timeout, poll_interval, settle_grace, &say)?;
    crate::zen_flow::note_ci_verdict(project, pr, expected, &verdict);
    Ok(verdict)
}

fn poll_ci_until_verdict(
    project: &Project,
    pr: u64,
    expected: &PinnedPrIdentity,
    timeout: Duration,
    poll_interval: Duration,
    settle_grace: Duration,
    say: &dyn Fn(&str),
) -> Result<CiVerdict> {
    let (host, dir) = locate_hub_workdir(project)?;
    let wt = dir.to_string_lossy().into_owned();
    let origin = origin_push_target(&host, &wt)?;
    let started = Instant::now();
    let deadline = started + timeout;
    let repository = wait_out_github(project, origin.gh_host(), deadline, say, || {
        lookup_repository_governed(&project.name, &host, &wt, &origin)
    })?;
    expected.verify_repository(&repository, "before CI watch")?;
    loop {
        // This single response is the preflight, the poll, and the final
        // green authority. There is no interval in which checks can be read
        // from a transient B while both surrounding head reads see A.
        let snapshot = wait_out_github(project, &repository.host, deadline, say, || {
            ci_snapshot(&project.name, &host, &wt, &repository, pr)
        })?;
        verify_ci_watch_snapshot(&snapshot, pr, expected, "while polling checks")?;
        // `started` tracks the pinned head: `ci_watch` runs immediately after
        // `pr-create` publishes this exact commit, and head movement is rejected
        // above, so elapsed-since-start is the age of the commit under watch.
        let settle_satisfied = started.elapsed() >= settle_grace;
        if let Some(verdict) = classify_ci_snapshot(&snapshot, settle_satisfied) {
            return Ok(verdict);
        }

        let now = Instant::now();
        if now >= deadline {
            return Ok(CiVerdict::Timeout);
        }
        // Don't oversleep the deadline — sleep at most until it fires so
        // the user-visible timeout is honored within ~one poll interval.
        let remaining = deadline.saturating_duration_since(now);
        std::thread::sleep(remaining.min(poll_interval));
    }
}

/// Run one GitHub read of [`ci_watch`], waiting out a rate limit or a dropped
/// connection that ends before `deadline` and saying so through `say`. A wait
/// that would outlast the deadline fails with the error that caused it, as does
/// any other failure. Reads parked by another process wait the same way.
fn wait_out_github<T>(
    project: &Project,
    gh_host: &str,
    deadline: Instant,
    say: &dyn Fn(&str),
    read: impl Fn() -> Result<T>,
) -> Result<T> {
    loop {
        let err = match read() {
            Ok(value) => return Ok(value),
            Err(err) => err,
        };
        let Some(retry) = shelbi_state::graphql_retry(&project.name, gh_host, &err) else {
            return Err(err);
        };
        let wait = Duration::from_secs((retry.at - chrono::Utc::now().timestamp()).max(1) as u64);
        let reason = if retry.rate_limited {
            "GitHub's rate limit is spent"
        } else {
            "Can't reach GitHub"
        };
        let until = chrono::DateTime::from_timestamp(retry.at, 0)
            .map(|at| at.with_timezone(&chrono::Local).format("%H:%M:%S").to_string())
            .unwrap_or_default();
        if wait >= deadline.saturating_duration_since(Instant::now()) {
            say(&format!("{reason}. The next try, at {until}, is past this watch's timeout."));
            return Err(err);
        }
        say(&format!("{reason}. Waiting until {until} to check again."));
        std::thread::sleep(wait);
    }
}

/// The in-review set for the scoped CI poll: every task in a `handoff`-category
/// status, paired with its resolved task branch. Category is resolved through
/// the task's workflow (mirroring [`dry_run_tick`]) rather than the literal
/// `review` column, so a custom workflow whose handoff status is renamed still
/// counts. A task whose branch can't be resolved is skipped rather than failing
/// the whole sweep.
pub(crate) fn in_review_tasks_with_branch(project: &Project) -> Result<Vec<(Issue, String)>> {
    let mut out = Vec::new();
    // Only Handoff-category (review) tasks are kept below, and those are always
    // open, so the cheap open-only read suffices.
    for tf in open_board(project)? {
        let workflow = load_task_workflow(&project.name, &tf.task);
        let workflow_ref = workflow.as_ref();
        let status = workflow_ref.and_then(|w| resolve_task_status(&tf.task, w));
        let category = status
            .map(|s| s.category)
            .unwrap_or_else(|| tf.task.column.category());
        if category != StatusCategory::Handoff {
            continue;
        }
        match branch::branch_name_for_task(project, workflow_ref, &tf.task) {
            Ok(branch) => out.push((tf.task.clone(), branch)),
            Err(e) => {
                tracing::debug!(
                    task = %tf.task.id, error = %e,
                    "scoped CI poll: branch resolve failed"
                );
            }
        }
    }
    Ok(out)
}

/// Upper bound on how many review-category tasks one GitHub-merge reconcile
/// tick will probe. Each probe is a `gh pr list` round-trip, so a board with a
/// huge review column can't turn one reconcile tick into a long serial run of
/// `gh` calls that keeps the (already off-hot-path) sweep busy far past its
/// interval. The overflow is logged and picked up next tick — the pass is
/// idempotent, so nothing is lost, just deferred.
const MAX_GITHUB_RECONCILE_PER_TICK: usize = 25;

/// One task the GitHub-merge reconcile advanced review→done because its PR was
/// already merged on GitHub. Returned to the hub poller so it can log the move
/// and free the review slot that was serving the now-done task.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GithubMergeReconcile {
    pub task_id: String,
    /// The workspace the task was assigned to at reconcile time (a review slot,
    /// normally) — `None` if it carried no assignment.
    pub workspace: Option<String>,
    pub pr: u64,
    /// GitHub's recorded merge-commit oid, when it reported one.
    pub merge_commit: Option<String>,
}

/// A review-category task eligible for GitHub-merge reconcile: it sits in a
/// handoff status whose forward edge auto-merges (so a GitHub merge is
/// equivalent to Shelbi's own accept) and has a resolvable branch to look a PR
/// up by. Human-review-only umbrella tasks are excluded before a candidate is
/// built — see [`github_merge_reconcile_candidates`].
struct GithubReconcileCandidate {
    task: Issue,
    body: String,
    workflow: Workflow,
    branch: String,
    from_status: String,
    to_status: String,
    to_column: Column,
    workspace: Option<String>,
}

/// Reconcile review-category tasks whose PR was merged on GitHub out-of-band:
/// advance each straight to done with the local merge **skipped** (GitHub has
/// already integrated the branch), running the edge's remaining cleanup, and
/// emit a `reason=poller:github-merge-reconcile` transition so the orchestrator
/// and the activity feed see the move like any other.
///
/// This is the automated superset of a human clicking Accept on a task whose PR
/// a teammate already merged on GitHub (the ContextStore `sign-commits` / PR
/// #236 stuck-in-review incident). It does NOT depend on the "already-integrated
/// branch is idempotent" merge fix, because it skips the merge action entirely
/// via [`crate::transition::execute_transition_except`].
///
/// Runs off the hub poller's slow reconcile clock (never the 5s workspace tick).
/// Best-effort throughout: a missing / unauthenticated / offline `gh`, a branch
/// with no merged PR, or a per-task apply failure is logged and skipped — one
/// bad task never stalls the sweep or crashes the poller. A branch whose PR is
/// still open or closed-unmerged produces no merged-PR row and is left in
/// review, untouched.
pub fn github_merge_reconcile(project: &Project) -> Result<Vec<GithubMergeReconcile>> {
    // Nothing merges out-of-band on GitHub for a project that isn't there.
    if !shelbi_state::git_host::for_project(project).on_github() {
        return Ok(Vec::new());
    }
    let candidates = github_merge_reconcile_candidates(project)?;
    if candidates.is_empty() {
        // No auto-mergeable review task on the board — make no GitHub call at
        // all, mirroring the scoped CI poll's conditional design.
        return Ok(Vec::new());
    }
    let (host, dir) = locate_hub_workdir(project)?;
    let wt = dir.to_string_lossy().into_owned();
    reconcile_candidates_with(project, candidates, |cand| {
        let Some(merged) = lookup_merged_pr(&host, &wt, &cand.branch)? else {
            return Ok(None);
        };
        // Resolve the branch's CURRENT tip and whether the merged PR actually
        // integrated it. A reopened issue re-dispatched on the same branch has
        // a fresh, un-merged tip that the old PR's head does not contain; a
        // branch that was merged and deleted has no tip left to protect.
        let branch_tip = resolve_branch_tip(&host, &wt, &cand.branch)?;
        let tip_in_pr_head = match &branch_tip {
            Some(tip) => pr_head_contains_tip(&host, &wt, tip, &merged.head)?,
            None => true,
        };
        Ok(Some(MergeEvidence {
            merged,
            branch_tip,
            tip_in_pr_head,
        }))
    })
}

/// What one reconcile candidate's branch looks like against the merged PR
/// GitHub reports for it — the evidence [`reconcile_candidates_with`] decides
/// on. Resolved by the real caller via `gh` + `git` in the hub worktree, and
/// injected directly by tests so the finalize / leave-in-review decision is
/// exercised without a live repository.
struct MergeEvidence {
    /// The merged PR GitHub reports for the candidate's branch head.
    merged: MergedPr,
    /// The branch's current tip (local, else remote-tracking). `None` when the
    /// branch ref is gone everywhere — the merged-and-deleted finished state,
    /// where there is no un-integrated work to protect.
    branch_tip: Option<String>,
    /// Whether [`Self::branch_tip`] is contained in the merged PR's recorded
    /// head. Conventionally `true` when `branch_tip` is `None` (nothing left to
    /// protect), so the only blocking case is a *present* tip the PR omits.
    tip_in_pr_head: bool,
}

/// Drive the reconcile over an already-selected candidate set with the
/// per-branch merged-PR lookup injected, so a test can exercise the
/// merged-PR → auto-advance path (and the umbrella / open-PR skips) without a
/// live `gh` / GitHub. The default caller ([`github_merge_reconcile`]) resolves
/// the hub host / worktree / origin repository once and injects the real
/// `gh pr list --state merged` lookup.
fn reconcile_candidates_with<F>(
    project: &Project,
    candidates: Vec<GithubReconcileCandidate>,
    resolve_evidence: F,
) -> Result<Vec<GithubMergeReconcile>>
where
    F: Fn(&GithubReconcileCandidate) -> Result<Option<MergeEvidence>>,
{
    let mut reconciled = Vec::new();
    for (i, cand) in candidates.into_iter().enumerate() {
        if i >= MAX_GITHUB_RECONCILE_PER_TICK {
            tracing::debug!(
                project = %project.name,
                cap = MAX_GITHUB_RECONCILE_PER_TICK,
                "github-merge reconcile per-tick cap reached; deferring remaining review tasks to the next tick"
            );
            break;
        }
        let evidence = match resolve_evidence(&cand) {
            Ok(Some(e)) => e,
            // No merged PR (open / closed-unmerged / none) — leave it in review.
            Ok(None) => continue,
            Err(e) => {
                tracing::debug!(
                    task = %cand.task.id, branch = %cand.branch, error = %e,
                    "github-merge reconcile: merged-PR lookup failed (gh missing / offline / unauthenticated?)"
                );
                continue;
            }
        };
        let MergeEvidence {
            merged,
            branch_tip,
            tip_in_pr_head,
        } = evidence;
        // Stale-PR guard #1 — reused branch. If the branch still points at a
        // tip the merged PR does NOT contain, the PR belongs to an earlier
        // cycle of this branch (the issue was reopened and re-dispatched) and
        // the new work was never merged. Finalizing here is the bug that
        // stranded `rt-merge-main-into-umbrella` in a worktree while the board
        // said done — so leave the task in review. A branch with no tip left
        // (merged and deleted) sets `tip_in_pr_head = true` and falls through,
        // preserving the finished-case finalize the pass exists for.
        if branch_tip.is_some() && !tip_in_pr_head {
            tracing::info!(
                task = %cand.task.id, branch = %cand.branch,
                tip = branch_tip.as_deref().unwrap_or("-"),
                pr = merged.pr, pr_head = %merged.head,
                "github-merge reconcile: branch tip is not contained in the merged PR head (stale PR on a reused branch); leaving in review"
            );
            continue;
        }
        // Stale-PR guard #2 — merge predates this cycle. A PR that merged
        // before the task's most recent handoff into review (`updated_at`, a
        // time at or after the current cycle's dispatch/reopen) belongs to a
        // previous cycle. Only meaningful while the branch is still present:
        // in the merged-and-deleted finished state there is no later cycle to
        // be stale against, and skipping it there avoids over-blocking the
        // out-of-band-merge finalize the pass was built for. A missing
        // `merged_at` (the brief pre-materialize window) is not proof the PR
        // is stale, so it does not block — guard #1 already covers the reused
        // branch, and the next tick re-checks with a materialized timestamp.
        if branch_tip.is_some() {
            if let Some(merged_at) = merged.merged_at {
                if merged_at < cand.task.updated_at {
                    tracing::info!(
                        task = %cand.task.id, branch = %cand.branch,
                        pr = merged.pr,
                        merged_at = %merged_at, handoff_at = %cand.task.updated_at,
                        "github-merge reconcile: PR merged before the task's latest handoff (stale PR from a previous cycle); leaving in review"
                    );
                    continue;
                }
            }
        }
        match apply_github_merge_reconcile(project, &cand, &merged) {
            Ok(true) => {
                tracing::info!(
                    task = %cand.task.id, pr = merged.pr,
                    sha = merged.sha.as_deref().unwrap_or("-"),
                    "github-merge reconcile: advanced review -> done (merge skipped; PR already merged on GitHub)"
                );
                reconciled.push(GithubMergeReconcile {
                    task_id: cand.task.id.clone(),
                    workspace: cand.workspace.clone(),
                    pr: merged.pr,
                    merge_commit: merged.sha.clone(),
                });
            }
            // The task had already left review (a prior tick moved it) — no-op.
            Ok(false) => {}
            Err(e) => tracing::warn!(
                task = %cand.task.id, error = %e,
                "github-merge reconcile: advancing the task failed; leaving it in review for the next tick"
            ),
        }
    }
    Ok(reconciled)
}

/// Decide the review→done move to auto-make for a task sitting in handoff
/// status `from`, when its PR is already merged on GitHub.
///
/// Returns `Some((to_status, to_column))` only when the forward edge out of
/// `from` **auto-merges** ([`Workflow::fires_merge_bar`]) and lands on a
/// terminal (`done`) status — the condition under which a GitHub merge is
/// equivalent to Shelbi's own Accept, so advancing (with the merge skipped) is
/// safe. Returns `None` for a human-review-only track — the umbrella
/// `app-feature` / `site-update` flows, whose handoff status has no outgoing
/// merge edge (a human does the integration) — and for a handoff status whose
/// forward status is missing or not terminal.
fn auto_reconcile_target(workflow: &Workflow, from: &str) -> Option<(String, Column)> {
    if !workflow.fires_merge_bar(from) {
        return None;
    }
    let forward = workflow.forward_status(from)?;
    let to_column = Column::from_status_id(&forward.id);
    (to_column.category() == StatusCategory::Done).then(|| (forward.id.clone(), to_column))
}

/// Select the review-category tasks eligible for GitHub-merge reconcile: those
/// in a [`StatusCategory::Handoff`] status whose forward edge auto-merges (see
/// [`auto_reconcile_target`], which also encodes the human-review-only umbrella
/// exclusion) and whose branch resolves. A task whose branch can't be resolved
/// is skipped rather than failing the whole sweep.
fn github_merge_reconcile_candidates(project: &Project) -> Result<Vec<GithubReconcileCandidate>> {
    let mut out = Vec::new();
    // Reconcile candidates are Handoff-category tasks awaiting an out-of-band
    // merge — all still open — so the open-only read is the right, cheap scope
    // here (a task that already reconciled to `done` needs no further action).
    for tf in open_board(project)? {
        // Fall back to the default workflow when the task's workflow can't be
        // loaded — the same resilience [`crate::review_ui::approve_review_task`]
        // and the ready-handoff path use, so a transient workflow-YAML issue
        // doesn't strand an otherwise-reconcilable task.
        let workflow = load_task_workflow(&project.name, &tf.task)
            .unwrap_or_else(shelbi_core::default_workflow);
        let Some(status) = resolve_task_status(&tf.task, &workflow) else {
            continue;
        };
        if status.category != StatusCategory::Handoff {
            continue;
        }
        let from_status = status.id.clone();
        let Some((to_status, to_column)) = auto_reconcile_target(&workflow, &from_status) else {
            // Not an auto-mergeable review track — the umbrella /
            // human-review-only exclusion, or a non-terminal forward status.
            continue;
        };
        let branch = match branch::branch_name_for_task(project, Some(&workflow), &tf.task) {
            Ok(b) => b,
            Err(e) => {
                tracing::debug!(
                    task = %tf.task.id, error = %e,
                    "github-merge reconcile: branch resolve failed"
                );
                continue;
            }
        };
        out.push(GithubReconcileCandidate {
            workspace: tf.task.assigned_to.clone(),
            from_status,
            to_status,
            to_column,
            branch,
            workflow,
            task: tf.task,
            body: tf.body,
        });
    }
    Ok(out)
}

/// Advance one candidate review→done because its PR is already merged on
/// GitHub. Moves the board first (the transition is the source of truth even if
/// the best-effort cleanup below fails), emits the reconcile event, then fires
/// the edge's remaining actions with `merge` **skipped** — GitHub already
/// merged, so re-running the merge would fail "no commits beyond target" and
/// short-circuit the real cleanup (branch delete, `run:`/`ready:`). Mirrors the
/// ordering of [`crate::review_ui::approve_review_task`]'s post-merge cleanup.
///
/// Returns `Ok(true)` when it made the move, `Ok(false)` when the task had
/// already left the handoff status (a prior tick handled it).
fn apply_github_merge_reconcile(
    project: &Project,
    cand: &GithubReconcileCandidate,
    merged: &MergedPr,
) -> Result<bool> {
    crate::pr_record::note_finished(project, merged.pr, cand.task.branch.as_deref(), PrState::Merged);
    crate::zen_flow::finish(project, &cand.task.id);
    let store = shelbi_state::resolve_issue_store(&project.name, &project.issue_tracker)?;
    let Some(shelbi_state::StatusMove { from, to, workflow: wf }) =
        store.move_status(&cand.task.id, &cand.to_column, "github-merge-reconcile")?
    else {
        return Ok(false);
    };
    shelbi_state::append_github_merge_reconcile_event(
        &project.name,
        &cand.task.id,
        &wf,
        from,
        to,
        merged.pr,
        merged.sha.as_deref(),
    )?;
    if let Err(e) = crate::transition::execute_transition_except(
        project,
        &project.name,
        &cand.task,
        &cand.body,
        &cand.workflow,
        &cand.from_status,
        &cand.to_status,
        &[TransitionAction::Merge],
    ) {
        tracing::warn!(
            task = %cand.task.id, error = %e,
            "github-merge reconcile: post-move cleanup failed (move already landed)"
        );
    }
    Ok(true)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CiSnapshot {
    pub(crate) repository_id: String,
    pub(crate) base_ref: String,
    pub(crate) base_oid: String,
    pub(crate) head_oid: String,
    pub(crate) head_repository_id: String,
    pub(crate) merge_state: String,
    pub(crate) checks: Vec<CiSnapshotCheck>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CiSnapshotCheck {
    name: String,
    link: String,
    state: SnapshotCheckState,
    raw_state: String,
    is_required: bool,
    /// Whether this row is a GitHub Actions check run (as opposed to a legacy
    /// commit status like Vercel's `Vercel Preview Comments`). The
    /// no-required-checks fallback uses this as positive evidence that the
    /// repository's Actions CI has actually attached its runs to this head:
    /// right after a push the only reported context can be an already-green
    /// third-party status, and treating that as a complete, passing check set
    /// is exactly the premature-green bug.
    is_github_actions: bool,
}

impl CiSnapshot {
    /// Whether any check, required or not, has yet to finish.
    pub(crate) fn has_pending_check(&self) -> bool {
        self.checks.iter().any(|check| check.state == SnapshotCheckState::Pending)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SnapshotCheckState {
    Pass,
    Pending,
    Fail,
}

/// What a CI snapshot reads of a pull request, in GraphQL. `$number` is how the
/// enclosing query spells the PR's own number, which `isRequired` needs.
///
/// `isRequired` is deliberately queried on every context: name/URL alone are not
/// unique across reruns, and an optional passing check must never stand in for a
/// pending required one.
macro_rules! ci_pull_request_fields {
    ($number:literal) => {
        concat!(
            r#"
      state
      baseRefName
      baseRefOid
      headRefOid
      headRepository { id }
      mergeStateStatus
      commits(last: 1) {
        nodes {
          commit {
            oid
            statusCheckRollup {
              contexts(first: 100) {
                totalCount
                pageInfo { hasNextPage }
                nodes {
                  __typename
                  ... on CheckRun {
                    name
                    status
                    conclusion
                    detailsUrl
                    isRequired(pullRequestNumber: "#,
            $number,
            r#")
                    checkSuite { app { slug } }
                  }
                  ... on StatusContext {
                    context
                    state
                    targetUrl
                    isRequired(pullRequestNumber: "#,
            $number,
            r#")
                  }
                }
              }
            }
          }
        }
      }"#
        )
    };
}

/// Atomic PR-head and check provenance query for one pull request.
pub(crate) const CI_SNAPSHOT_QUERY: &str = concat!(
    r#"
query ShelbiCiSnapshot($owner: String!, $name: String!, $number: Int!) {
  rateLimit { cost remaining resetAt }
  repository(owner: $owner, name: $name) {
    id
    pullRequest(number: $number) {"#,
    ci_pull_request_fields!("$number"),
    r#"
    }
  }
}
"#
);

/// The same fields for PR `number`, to read several pull requests in one query.
pub(crate) fn ci_fields_of_pull_request(number: u64) -> String {
    ci_pull_request_fields!("__NUMBER__").replace("__NUMBER__", &number.to_string())
}

/// Read the PR head, latest commit, requiredness, and complete status rollup
/// in one GraphQL response. This is the provenance boundary for a green
/// verdict: separate head and check commands cannot detect A -> B -> A.
/// Pagination deliberately fails closed because a second request would no
/// longer be an atomic snapshot of the same PR head.
fn ci_snapshot(
    project: &str,
    host: &Host,
    wt: &str,
    repository: &RepositoryIdentity,
    pr: u64,
) -> Result<CiSnapshot> {
    let (owner, name) = repository_owner_and_name(repository, "CI")?;
    let query = format!("query={CI_SNAPSHOT_QUERY}");
    let owner_field = format!("owner={owner}");
    let name_field = format!("name={name}");
    let number_field = format!("number={pr}");
    let args = [
        "gh",
        "api",
        "graphql",
        "--hostname",
        repository.host.as_str(),
        "-f",
        query.as_str(),
        "-F",
        owner_field.as_str(),
        "-F",
        name_field.as_str(),
        "-F",
        number_field.as_str(),
    ];
    let what = format!(
        "api graphql --hostname {} <Shelbi CI snapshot for PR #{pr}>",
        repository.host
    );
    let gh = GovernedGh { project, gh_host: &repository.host, caller: "ci-watch", what: &what };
    let body = gh.run(host, wt, &args)?;
    let value: serde_json::Value = serde_json::from_str(&body).map_err(|error| {
        Error::Other(format!(
            "GitHub returned invalid CI snapshot JSON for PR #{pr}: {error}"
        ))
    })?;
    if let Some(error) = graphql_errors(&value).first() {
        return Err(Error::Other(format!(
            "GitHub GraphQL returned errors for PR #{pr}; refusing an incomplete CI snapshot: {}",
            graphql_error_message(error)
        )));
    }
    let api_repository = value.pointer("/data/repository").ok_or_else(|| {
        Error::Other(format!(
            "GitHub CI snapshot could not find repository {}",
            repository.name_with_owner
        ))
    })?;
    let api_repository_id = api_repository
        .get("id")
        .and_then(serde_json::Value::as_str)
        .filter(|id| !id.is_empty())
        .ok_or_else(|| {
            Error::Other(format!(
                "GitHub CI snapshot omitted the immutable repository id for {}",
                repository.name_with_owner
            ))
        })?;
    let pull_request = api_repository
        .get("pullRequest")
        .filter(|value| !value.is_null())
        .ok_or_else(|| {
            Error::Other(format!(
                "GitHub CI snapshot could not find PR #{pr} in {}",
                repository.name_with_owner
            ))
        })?;
    parse_pull_request_snapshot(api_repository_id, pr, pull_request)
}

/// The errors a GraphQL response carries, if any.
pub(crate) fn graphql_errors(value: &serde_json::Value) -> &[serde_json::Value] {
    match value.get("errors") {
        Some(serde_json::Value::Array(errors)) => errors,
        None | Some(serde_json::Value::Null) => &[],
        Some(other) => std::slice::from_ref(other),
    }
}

pub(crate) fn graphql_error_message(error: &serde_json::Value) -> &str {
    error
        .get("message")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("no message")
}

/// Parse a `pullRequest` read with [`CI_SNAPSHOT_QUERY`]'s fields, failing
/// closed on anything that isn't one open PR's head with its complete checks.
pub(crate) fn parse_pull_request_snapshot(
    repository_id: &str,
    pr: u64,
    pull_request: &serde_json::Value,
) -> Result<CiSnapshot> {
    let state = pull_request
        .get("state")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("");
    if state != "OPEN" {
        return Err(Error::Other(format!(
            "GitHub PR #{pr} is `{state}`, not OPEN; refusing to grade it for a future merge"
        )));
    }
    let base_ref = pull_request
        .get("baseRefName")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("");
    let base_oid = pull_request
        .get("baseRefOid")
        .and_then(serde_json::Value::as_str)
        .filter(|oid| !oid.is_empty())
        .ok_or_else(|| Error::Other(format!("GitHub PR #{pr}: baseRefOid is empty")))?;
    let head_repository_id = pull_request
        .pointer("/headRepository/id")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("");
    let head_oid = pull_request
        .get("headRefOid")
        .and_then(serde_json::Value::as_str)
        .filter(|head| !head.is_empty())
        .ok_or_else(|| Error::Other(format!("GitHub PR #{pr}: headRefOid is empty")))?
        .to_string();
    let merge_state = pull_request
        .get("mergeStateStatus")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("")
        .to_string();
    let commits = pull_request
        .pointer("/commits/nodes")
        .and_then(serde_json::Value::as_array)
        .ok_or_else(|| {
            Error::Other(format!(
                "GitHub PR #{pr}: latest commit is missing from the CI snapshot"
            ))
        })?;
    let [latest] = commits.as_slice() else {
        return Err(Error::Other(format!(
            "GitHub PR #{pr}: expected exactly one latest commit in the CI snapshot, found {}",
            commits.len()
        )));
    };
    let commit = latest.get("commit").ok_or_else(|| {
        Error::Other(format!(
            "GitHub PR #{pr}: latest commit payload is missing from the CI snapshot"
        ))
    })?;
    let commit_oid = commit
        .get("oid")
        .and_then(serde_json::Value::as_str)
        .filter(|oid| !oid.is_empty())
        .ok_or_else(|| Error::Other(format!("GitHub PR #{pr}: latest commit OID is empty")))?;
    if commit_oid != head_oid {
        return Err(Error::Other(format!(
            "GitHub PR #{pr} returned a non-atomic CI snapshot: headRefOid {head_oid} differs from latest commit {commit_oid}; refusing to grade checks"
        )));
    }
    let checks = parse_rollup_checks(&format!("PR #{pr}"), commit)?;
    Ok(CiSnapshot {
        repository_id: repository_id.to_string(),
        base_ref: base_ref.to_string(),
        base_oid: base_oid.to_string(),
        head_oid,
        head_repository_id: head_repository_id.to_string(),
        merge_state,
        checks,
    })
}

/// Parse a commit's `statusCheckRollup` into checks, failing closed on a
/// paginated or incomplete rollup. `subject` (`PR #12`, `commit abc123`) names
/// what is being graded in errors.
pub(crate) fn parse_rollup_checks(subject: &str, commit: &serde_json::Value) -> Result<Vec<CiSnapshotCheck>> {
    match commit.get("statusCheckRollup") {
        Some(serde_json::Value::Null) => Ok(Vec::new()),
        Some(rollup) => {
            let contexts = rollup.get("contexts").ok_or_else(|| {
                Error::Other(format!(
                    "GitHub {subject}: status-check contexts are missing from the CI snapshot"
                ))
            })?;
            let has_next_page = contexts
                .pointer("/pageInfo/hasNextPage")
                .and_then(serde_json::Value::as_bool)
                .ok_or_else(|| {
                    Error::Other(format!(
                        "GitHub {subject}: status-check pagination metadata is missing"
                    ))
                })?;
            if has_next_page {
                return Err(Error::Other(format!(
                    "{subject} has more than 100 status contexts; refusing a non-atomic paginated CI verdict"
                )));
            }
            let nodes = contexts
                .get("nodes")
                .and_then(serde_json::Value::as_array)
                .ok_or_else(|| {
                    Error::Other(format!(
                        "GitHub {subject}: status-check nodes are missing from the CI snapshot"
                    ))
                })?;
            let total_count = contexts
                .get("totalCount")
                .and_then(serde_json::Value::as_u64)
                .ok_or_else(|| {
                    Error::Other(format!(
                        "GitHub {subject}: status-check totalCount is missing"
                    ))
                })?;
            if total_count != nodes.len() as u64 {
                return Err(Error::Other(format!(
                    "GitHub {subject}: status-check snapshot contains {} of {total_count} contexts; refusing an incomplete CI verdict",
                    nodes.len()
                )));
            }
            Ok(nodes
                .iter()
                .map(|check| parse_snapshot_check_for(subject, check))
                .collect::<Result<Vec<_>>>()?
                .into_iter()
                .flatten()
                .collect())
        }
        None => Err(Error::Other(format!(
            "GitHub {subject}: statusCheckRollup is missing from the CI snapshot"
        ))),
    }
}

/// Parse one status-rollup node. Returns `Ok(None)` for an empty/unnamed
/// rollup placeholder (GitHub occasionally emits `{"name":null,"status":null}`
/// rows); those are ignored rather than counted as a passing check or treated
/// as a fatal snapshot error. A node that *does* carry a name but is otherwise
/// unparseable still fails closed.
#[cfg(test)]
fn parse_snapshot_check(pr: u64, check: &serde_json::Value) -> Result<Option<CiSnapshotCheck>> {
    parse_snapshot_check_for(&format!("PR #{pr}"), check)
}

/// [`parse_snapshot_check`] naming the graded `subject` in its errors.
fn parse_snapshot_check_for(
    subject: &str,
    check: &serde_json::Value,
) -> Result<Option<CiSnapshotCheck>> {
    let Some(name) = check
        .get("name")
        .or_else(|| check.get("context"))
        .and_then(serde_json::Value::as_str)
        .filter(|name| !name.is_empty())
        .map(str::to_string)
    else {
        // No name and no context: a null rollup placeholder. Skip it.
        return Ok(None);
    };
    let link = check
        .get("detailsUrl")
        .or_else(|| check.get("targetUrl"))
        .and_then(serde_json::Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let raw_state = check
        .get("conclusion")
        .and_then(serde_json::Value::as_str)
        .filter(|state| !state.is_empty())
        .or_else(|| check.get("state").and_then(serde_json::Value::as_str))
        .or_else(|| check.get("status").and_then(serde_json::Value::as_str))
        .ok_or_else(|| {
            Error::Other(format!(
                "{subject} CI snapshot check `{name}` has no state; refusing an unprovable verdict"
            ))
        })?
        .to_string();
    let state = match raw_state.to_ascii_uppercase().as_str() {
        "SUCCESS" | "NEUTRAL" | "SKIPPED" => SnapshotCheckState::Pass,
        "EXPECTED" | "PENDING" | "QUEUED" | "IN_PROGRESS" | "WAITING" | "REQUESTED" => {
            SnapshotCheckState::Pending
        }
        "ERROR" | "FAILURE" | "CANCELLED" | "CANCELED" | "TIMED_OUT"
        | "ACTION_REQUIRED" | "STARTUP_FAILURE" | "STALE" => SnapshotCheckState::Fail,
        unknown => {
            return Err(Error::Other(format!(
                "{subject} CI snapshot check `{name}` has unknown state `{unknown}`; refusing an unprovable verdict"
            )));
        }
    };
    let is_required = check
        .get("isRequired")
        .and_then(serde_json::Value::as_bool)
        .ok_or_else(|| {
            Error::Other(format!(
                "{subject} CI snapshot check `{name}` has no requiredness; refusing an unprovable verdict"
            ))
        })?;
    // A `checkSuite.app.slug` of `github-actions` marks a CheckRun that a
    // workflow in this repository produced. Legacy commit statuses
    // (StatusContext — e.g. Vercel) have no checkSuite and are not Actions.
    let is_github_actions = check
        .pointer("/checkSuite/app/slug")
        .and_then(serde_json::Value::as_str)
        == Some("github-actions");
    Ok(Some(CiSnapshotCheck {
        name,
        link,
        state,
        raw_state,
        is_required,
        is_github_actions,
    }))
}

/// Grade an atomic snapshot. If GitHub identifies any required contexts, only
/// that set gates CI. `BLOCKED` still waits for a configured required context
/// that has not reported, while `UNSTABLE` is allowed after all reported
/// required rows pass because it can reflect only an optional failure. Without
/// any required rows, every reported context gates and the PR must be CLEAN.
///
/// `settle_satisfied` only matters on the no-required-checks fallback: it says
/// the caller has observed this head long enough ([`CI_SETTLE_GRACE`]) that an
/// all-passing-but-Actions-free snapshot can be trusted as "no Actions CI
/// applies" rather than "the Actions run has not attached yet". While it is
/// false, an otherwise-green fallback snapshot with no GitHub Actions run stays
/// pending — the premature-green guard. It is ignored when GitHub Actions runs
/// are already attached (they are the authoritative in-band signal) and when the
/// repo configures required contexts (the required set plus merge state gate).
pub(crate) fn classify_ci_snapshot(snapshot: &CiSnapshot, settle_satisfied: bool) -> Option<CiVerdict> {
    let required: Vec<_> = snapshot
        .checks
        .iter()
        .filter(|check| check.is_required)
        .collect();
    let has_required = !required.is_empty();
    let watched: Vec<_> = if !has_required {
        snapshot.checks.iter().collect()
    } else {
        required
    };
    if let Some(check) = watched
        .iter()
        .find(|check| check.state == SnapshotCheckState::Fail)
    {
        return Some(CiVerdict::Red {
            check: check.name.clone(),
            summary: check.raw_state.clone(),
        });
    }
    if watched
        .iter()
        .any(|check| check.state == SnapshotCheckState::Pending)
    {
        return None;
    }
    let merge_state = snapshot.merge_state.trim().to_ascii_uppercase();
    let merge_ready = if has_required {
        matches!(merge_state.as_str(), "CLEAN" | "UNSTABLE")
    } else {
        merge_state == "CLEAN"
    };
    if !merge_ready {
        return None;
    }
    if has_required {
        // A configured required set that all passed, on a merge-ready PR, is the
        // authoritative verdict — GitHub keeps the PR BLOCKED until every
        // required context reports, so there is no premature-green window here.
        return Some(CiVerdict::Green);
    }
    // No required contexts: this is the premature-green-vulnerable path. An
    // all-passing snapshot right after a push can simply be missing the
    // repository's `app-ci` run, which GitHub has not created yet — the only
    // reported context so far might be an already-green third-party status.
    // Require positive evidence that GitHub Actions attached a run to this head,
    // or that the settle grace has elapsed (the PR genuinely triggers no Actions
    // workflow, e.g. a docs-only diff). An empty or partial check set before
    // that is pending, not green.
    let actions_attached = snapshot
        .checks
        .iter()
        .any(|check| check.is_github_actions);
    if actions_attached || settle_satisfied {
        Some(CiVerdict::Green)
    } else {
        None
    }
}

fn verify_ci_watch_snapshot(
    snapshot: &CiSnapshot,
    pr: u64,
    expected: &PinnedPrIdentity,
    phase: &str,
) -> Result<()> {
    if snapshot.repository_id != expected.repository_id {
        return Err(Error::Other(format!(
            "PR #{pr} repository moved during CI watch: expected repository id {}, found {} \
             {phase}; refusing to report checks from a different repository",
            expected.repository_id, snapshot.repository_id
        )));
    }
    if snapshot.base_ref != expected.base_branch || snapshot.base_oid != expected.base_sha {
        return Err(Error::Other(format!(
            "PR #{pr} base moved during CI watch: expected `{}` at {}, found `{}` at {} \
             {phase}; refusing to report checks against a different base",
            expected.base_branch,
            expected.base_sha,
            snapshot.base_ref,
            snapshot.base_oid
        )));
    }
    if snapshot.head_repository_id != expected.repository_id {
        return Err(Error::Other(format!(
            "PR #{pr} head repository moved during CI watch: expected repository id {}, \
             found {} {phase}; refusing to grade a same-named fork",
            expected.repository_id, snapshot.head_repository_id
        )));
    }
    if snapshot.head_oid != expected.integration_sha {
        return Err(Error::Other(format!(
            "PR #{pr} moved during CI watch: expected reviewed head {}, found \
             {} {phase}; refusing to report checks for a different commit \
             (re-run `shelbi zen probe` and restart the pinned PR flow)",
            expected.integration_sha,
            snapshot.head_oid
        )));
    }
    Ok(())
}

/// Integrate the prebuilt candidate by atomically advancing the exact base ref
/// from the exact reviewed base OID. GitHub's PR mutation is deliberately not
/// the integration boundary because it cannot lease the base identity.
pub fn pr_merge(
    project: &Project,
    pr: u64,
    expected: &PinnedPrIdentity,
) -> Result<PrMergeOutcome> {
    require_github(project)?;
    let outcome = land_pr(project, pr, expected)?;
    crate::pr_record::note_finished(project, pr, None, PrState::Merged);
    Ok(outcome)
}

fn land_pr(
    project: &Project,
    pr: u64,
    expected: &PinnedPrIdentity,
) -> Result<PrMergeOutcome> {
    let (host, dir) = locate_hub_workdir(project)?;
    let wt = dir.to_string_lossy().into_owned();
    let (repository, push_target) = lookup_origin_repository_with_push_target(&host, &wt)?;
    expected.verify_repository(&repository, "before merge reconciliation")?;
    ensure_commit_available(
        &host,
        &wt,
        &push_target,
        &expected.head_sha,
        "reviewed head",
    )?;
    ensure_commit_available(
        &host,
        &wt,
        &push_target,
        &expected.integration_sha,
        "integration candidate",
    )?;
    verify_integration_commit(
        &host,
        &wt,
        &expected.base_sha,
        &expected.head_sha,
        &expected.integration_sha,
    )?;
    if !adds_to_base(
        &host,
        std::path::Path::new(&wt),
        &expected.base_sha,
        &expected.integration_sha,
    )? {
        return Err(Error::Other(format!(
            "PR #{pr}'s integration commit {} changes nothing on base `{}`; refusing to land an \
             empty PR. No ref was updated. Re-run `shelbi zen probe`",
            expected.integration_sha, expected.base_branch
        )));
    }

    if project.merge_strategy().as_str() != "squash" {
        return Err(unsupported_exact_ref_message(
            pr,
            &format!(
                "merge strategy `{}` cannot be represented by Zen's single-parent candidate",
                project.merge_strategy().as_str()
            ),
        ));
    }

    let identity = lookup_pr_identity(&host, &wt, &repository, pr)?;
    if identity.base_ref != expected.base_branch {
        return Err(Error::Other(format!(
            "PR #{pr} targets base `{}`, expected reviewed base `{}`; no ref was updated. \
             Retarget the PR back or merge it manually after review",
            identity.base_ref, expected.base_branch
        )));
    }
    if identity.head_repository.id != expected.repository_id {
        return Err(Error::Other(format!(
            "PR #{pr} head repository id `{}` does not match probed repository id `{}`; \
             refusing to merge a same-named fork",
            identity.head_repository.id, expected.repository_id
        )));
    }
    if identity.head_oid != expected.integration_sha {
        return Err(Error::Other(format!(
            "PR #{pr} moved before integration: expected candidate {}, found {}; re-run the \
             pinned Zen probe and CI flow",
            expected.integration_sha, identity.head_oid
        )));
    }

    let current_base = remote_branch_sha(
        &host,
        &wt,
        &push_target,
        &expected.base_branch,
        "before exact-ref integration",
    )?;
    if current_base == expected.integration_sha {
        // Retry/reconciliation accepts only this exact repository, base ref,
        // reviewed head-derived candidate tuple. The candidate's parent/tree
        // proof above binds the original B/H pair.
        return Ok(PrMergeOutcome::Merged(Some(expected.integration_sha.clone())));
    }
    if current_base != expected.base_sha || identity.base_oid != expected.base_sha {
        return Err(Error::Other(format!(
            "reviewed base `{}` moved: expected {}, remote is {}, and PR reports {}; no ref \
             was updated. Re-run `shelbi zen probe` or merge PR #{pr} manually",
            expected.base_branch, expected.base_sha, current_base, identity.base_oid
        )));
    }

    let pending = pending_merge_snapshot(&host, &wt, &repository, pr)?;
    verify_pending_merge_identity(pr, &pending, expected)?;
    if pending.state != "OPEN" {
        return Err(unsupported_exact_ref_message(
            pr,
            &format!("PR state `{}` is not an open exact-ref candidate", pending.state),
        ));
    }
    if pending.auto_merge_enabled || pending.merge_queue_present || pending.merge_queue_available {
        return Err(unsupported_exact_ref_message(
            pr,
            "auto-merge or a merge queue controls this branch",
        ));
    }
    match classify_base_merge_capability(
        &host,
        &wt,
        &repository,
        &expected.base_branch,
        project.merge_strategy().as_str(),
        pr,
    )? {
        // A satisfiable `pull_request` rule forbids the direct leased push but
        // permits the repository's own PR merge — land through it.
        BaseMergeCapability::PullRequestMerge => {
            return merge_via_pull_request(&host, &wt, &repository, &push_target, pr, expected);
        }
        // No rule requires a PR: keep the cryptographically pinned leased push,
        // unless it would land under another title than the PR has now (edited
        // on GitHub, or given before the branch's later commits). Renaming a
        // commit makes one CI never graded, but GitHub's squash merge of the
        // graded head takes the PR's title.
        BaseMergeCapability::LeasedPush => {
            let title = pr_title(&host, &wt, pr, Some(&repository.selector))?;
            let subject = commit_subject(&host, &wt, &expected.integration_sha)?;
            if subject != title && subject != squash_merge_subject(&title, pr) {
                return merge_via_pull_request(&host, &wt, &repository, &push_target, pr, expected);
            }
        }
    }

    let base_ref = format!("refs/heads/{}", expected.base_branch);
    let lease = format!("--force-with-lease={base_ref}:{}", expected.base_sha);
    let refspec = format!("{}:{base_ref}", expected.integration_sha);
    let push = run_in_dir(
        &host,
        &wt,
        &["git", "push", &lease, &push_target, "--", &refspec],
    )?;
    if !push.status.success() {
        return Err(Error::Other(format!(
            "exact-ref integration for PR #{pr} was rejected before landing: {}. No other \
             ref is eligible. Merge the PR manually after checking branch protection, \
             required-PR rules, and repository permissions",
            String::from_utf8_lossy(&push.stderr).trim()
        )));
    }
    let landed = remote_branch_sha(
        &host,
        &wt,
        &push_target,
        &expected.base_branch,
        "after exact-ref integration",
    )?;
    if landed != expected.integration_sha {
        return Err(Error::Other(format!(
            "base ref `{}` did not resolve to leased candidate {} after a successful push; \
             found {landed}. Stop automation and inspect the repository",
            expected.base_branch, expected.integration_sha
        )));
    }
    delete_remote_head_branch(
        &host,
        &wt,
        &push_target,
        &repository.selector,
        pr,
        &expected.integration_sha,
        false,
    );
    Ok(PrMergeOutcome::Merged(Some(expected.integration_sha.clone())))
}

/// Land the reviewed integration candidate through GitHub's own PR squash
/// merge. Used when the base branch carries a satisfiable `pull_request` rule:
/// the direct leased push is forbidden, but the PR merge is the repository's
/// required workflow. Also used when the PR's title isn't the candidate's:
/// GitHub can land the graded commit under it, a push can't.
/// `--match-head-commit` pins the merge to the exact reviewed head so GitHub can
/// only act on what Zen verified — if the head moved, GitHub refuses and nothing
/// lands.
fn merge_via_pull_request(
    host: &Host,
    wt: &str,
    repository: &RepositoryIdentity,
    push_target: &str,
    pr: u64,
    expected: &PinnedPrIdentity,
) -> Result<PrMergeOutcome> {
    // Shares the exact `gh pr merge` primitive with the per-workflow `merge`
    // action and `shelbi merge`; here we pin the repo and the reviewed head so
    // GitHub can only act on the commit Zen verified. We also pin the squash
    // title to the PR title so a feature-plus-fixup branch isn't retitled
    // after the last commit (see `git::squash_merge_subject`).
    let subject = squash_merge_subject(
        &pr_title(host, wt, pr, Some(&repository.selector))?,
        pr,
    );
    let merge = gh_pr_merge(
        host,
        wt,
        pr,
        MergeStrategy::Squash,
        Some(&repository.selector),
        Some(&subject),
        Some(&expected.integration_sha),
    )?;
    if !merge.status.success() {
        return Err(unsupported_exact_ref_message(
            pr,
            &format!(
                "GitHub declined the PR squash-merge: {}",
                String::from_utf8_lossy(&merge.stderr).trim()
            ),
        ));
    }
    // Best-effort head-branch cleanup; a deletion rule degrades this to a
    // warning rather than a merge failure.
    delete_remote_head_branch(
        host,
        wt,
        push_target,
        &repository.selector,
        pr,
        &expected.integration_sha,
        true,
    );
    // GitHub authored a fresh squash commit whose SHA Zen cannot predict;
    // surface it when recorded, otherwise report the merge as landed.
    Ok(PrMergeOutcome::Merged(merged_commit_oid(
        host,
        wt,
        &repository.selector,
        pr,
    )))
}

/// Read the recorded merge commit SHA for a merged PR. Best-effort — returns
/// `None` when GitHub has not yet published it.
fn merged_commit_oid(host: &Host, wt: &str, repository: &str, pr: u64) -> Option<String> {
    let pr_str = pr.to_string();
    let out = run_in_dir(
        host,
        wt,
        &[
            "gh",
            "pr",
            "view",
            &pr_str,
            "--repo",
            repository,
            "--json",
            "mergeCommit",
            "--jq",
            ".mergeCommit.oid // empty",
        ],
    )
    .ok()?;
    if !out.status.success() {
        return None;
    }
    let oid = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (!oid.is_empty()).then_some(oid)
}

fn unsupported_exact_ref_message(pr: u64, reason: &str) -> Error {
    Error::Other(format!(
        "Zen cannot safely auto-integrate PR #{pr}: {reason}. No code was landed. Have a human \
         review and merge the PR with the repository's required GitHub workflow"
    ))
}

fn ensure_commit_available(
    host: &Host,
    wt: &str,
    remote: &str,
    oid: &str,
    label: &str,
) -> Result<()> {
    let object = format!("{oid}^{{commit}}");
    let present = run_in_dir(host, wt, &["git", "cat-file", "-e", &object])?;
    if present.status.success() {
        return Ok(());
    }
    let fetch = run_in_dir(host, wt, &["git", "fetch", "--no-tags", remote, oid])?;
    if !fetch.status.success() {
        return Err(Error::Other(format!(
            "could not fetch exact {label} {oid} from the verified repository: {}; no ref was updated",
            String::from_utf8_lossy(&fetch.stderr).trim()
        )));
    }
    let present = run_in_dir(host, wt, &["git", "cat-file", "-e", &object])?;
    if !present.status.success() {
        return Err(Error::Other(format!(
            "verified repository did not provide exact {label} {oid}; no ref was updated"
        )));
    }
    Ok(())
}

/// How Zen may land the reviewed integration candidate given the base
/// branch's active rules and classic protection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BaseMergeCapability {
    /// No active rule requires a pull request, so Zen leases the integration
    /// commit directly onto the base ref — the cryptographically pinned path.
    LeasedPush,
    /// A satisfiable `pull_request` rule governs the base branch, so the
    /// candidate must land through GitHub's own PR merge.
    PullRequestMerge,
}

fn rule_type(rule: &serde_json::Value) -> &str {
    rule.get("type").and_then(serde_json::Value::as_str).unwrap_or_default()
}

/// Decide how PR #`pr` may land on `base_branch`. Instead of bailing on the
/// mere presence of a ruleset, this inspects each rule's parameters:
///
/// - `deletion` / `non_fast_forward` (and other non-PR rules) never block a
///   fast-forward integration and fall through to the leased-push path.
/// - a satisfiable `pull_request` rule (no required approvals, no required
///   code-owner review, and the configured merge method allowed) routes to
///   GitHub's PR merge — the repository's required workflow.
/// - genuinely blocking parameters (required approvals, required code-owner
///   review, a disallowed merge method, or a required merge queue) refuse with
///   the specific offending rule named.
fn classify_base_merge_capability(
    host: &Host,
    wt: &str,
    repository: &RepositoryIdentity,
    base_branch: &str,
    merge_method: &str,
    pr: u64,
) -> Result<BaseMergeCapability> {
    let (owner, name) = repository_owner_and_name(repository, "base merge capability")?;
    let rules_path = format!("repos/{owner}/{name}/rules/branches/{base_branch}");
    let rules = run_in_dir(
        host,
        wt,
        &["gh", "api", "--hostname", repository.host.as_str(), &rules_path],
    )?;
    if !rules.status.success() {
        return Err(unsupported_exact_ref_message(
            pr,
            "active branch rules could not be proven absent",
        ));
    }
    let active_rules: serde_json::Value = serde_json::from_slice(&rules.stdout).map_err(|error| {
        Error::Other(format!(
            "GitHub returned invalid active-rules JSON for `{base_branch}`: {error}"
        ))
    })?;
    let active_rules = active_rules.as_array().ok_or_else(|| {
        Error::Other(format!(
            "GitHub returned non-array active-rules JSON for `{base_branch}`"
        ))
    })?;

    // A required merge queue is a hard stop: Zen neither enqueues nor waits on
    // queue admission.
    if active_rules.iter().any(|rule| rule_type(rule) == "merge_queue") {
        return Err(unsupported_exact_ref_message(
            pr,
            &format!("the base branch `{base_branch}` requires a merge queue (`merge_queue` rule)"),
        ));
    }

    // A `pull_request` rule forbids the direct leased push, but if its
    // parameters are satisfiable Zen lands through GitHub's PR merge instead.
    if let Some(rule) = active_rules
        .iter()
        .find(|rule| rule_type(rule) == "pull_request")
    {
        let params = rule.get("parameters");
        let approvals = params
            .and_then(|params| params.get("required_approving_review_count"))
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(0);
        if approvals > 0 {
            return Err(unsupported_exact_ref_message(
                pr,
                &format!(
                    "the base branch `{base_branch}` `pull_request` rule requires \
                     {approvals} approving review(s)"
                ),
            ));
        }
        if params
            .and_then(|params| params.get("require_code_owner_review"))
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false)
        {
            return Err(unsupported_exact_ref_message(
                pr,
                &format!(
                    "the base branch `{base_branch}` `pull_request` rule requires code-owner review"
                ),
            ));
        }
        // `allowed_merge_methods` absent means every method is allowed.
        if let Some(methods) = params
            .and_then(|params| params.get("allowed_merge_methods"))
            .and_then(serde_json::Value::as_array)
        {
            let allowed = methods
                .iter()
                .filter_map(serde_json::Value::as_str)
                .any(|method| method.eq_ignore_ascii_case(merge_method));
            if !allowed {
                return Err(unsupported_exact_ref_message(
                    pr,
                    &format!(
                        "the base branch `{base_branch}` `pull_request` rule does not allow the \
                         `{merge_method}` merge method"
                    ),
                ));
            }
        }
        return Ok(BaseMergeCapability::PullRequestMerge);
    }

    // No `pull_request` or `merge_queue` rule. `deletion`, `non_fast_forward`,
    // required-check, and similar rules do not block a fast-forward leased push
    // of the integration commit, so fall through to the classic
    // branch-protection probe and the pinned leased-push path.
    let protection_path = format!("repos/{owner}/{name}/branches/{base_branch}/protection");
    let protection = run_in_dir(
        host,
        wt,
        &[
            "gh",
            "api",
            "--hostname",
            repository.host.as_str(),
            &protection_path,
        ],
    )?;
    if protection.status.success() {
        return Err(unsupported_exact_ref_message(
            pr,
            "the base branch is protected and may require GitHub's non-leased PR mutation",
        ));
    }
    let stderr = String::from_utf8_lossy(&protection.stderr).to_ascii_lowercase();
    if !stderr.contains("404") && !stderr.contains("not found") {
        return Err(unsupported_exact_ref_message(
            pr,
            "branch-protection state could not be proven absent",
        ));
    }
    Ok(BaseMergeCapability::LeasedPush)
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct PendingMergeSnapshot {
    repository_id: String,
    state: String,
    head_oid: String,
    base_ref: String,
    base_oid: String,
    head_repository_id: String,
    auto_merge_enabled: bool,
    merge_queue_present: bool,
    merge_queue_available: bool,
}

const PENDING_MERGE_QUERY: &str = r#"
query ShelbiPendingMerge($owner: String!, $name: String!, $number: Int!) {
  repository(owner: $owner, name: $name) {
    id
    pullRequest(number: $number) {
      state
      headRefOid
      baseRefName
      baseRefOid
      headRepository { id }
      autoMergeRequest { enabledAt }
      mergeQueue { id }
      mergeQueueEntry { id }
    }
  }
}
"#;

fn verify_pending_merge_identity(
    pr: u64,
    snapshot: &PendingMergeSnapshot,
    expected: &PinnedPrIdentity,
) -> Result<()> {
    if snapshot.repository_id != expected.repository_id {
        return Err(Error::Other(format!(
            "PR #{pr} repository id `{}` no longer matches probed repository id `{}` while \
             reconciling its pinned merge request",
            snapshot.repository_id, expected.repository_id
        )));
    }
    if snapshot.base_ref != expected.base_branch || snapshot.base_oid != expected.base_sha {
        return Err(Error::Other(format!(
            "PR #{pr} targets base `{}` at {}, expected `{}` at {} while reconciling its \
             pinned merge request",
            snapshot.base_ref, snapshot.base_oid, expected.base_branch, expected.base_sha
        )));
    }
    if snapshot.head_repository_id != expected.repository_id {
        return Err(Error::Other(format!(
            "PR #{pr} head repository id `{}` no longer matches probed repository id `{}` while \
             reconciling its pinned merge request",
            snapshot.head_repository_id, expected.repository_id
        )));
    }
    verify_cancelled_merge_head(pr, snapshot, &expected.integration_sha)
}

fn verify_cancelled_merge_head(
    pr: u64,
    snapshot: &PendingMergeSnapshot,
    expected_head: &str,
) -> Result<()> {
    if snapshot.head_oid == expected_head {
        return Ok(());
    }
    Err(Error::Other(format!(
        "PR #{pr} moved after its pinned merge request: expected reviewed head {expected_head}, \
         found {}; refusing to report an asynchronous merge for a different commit",
        snapshot.head_oid
    )))
}

fn pending_merge_snapshot(
    host: &Host,
    wt: &str,
    repository: &RepositoryIdentity,
    pr: u64,
) -> Result<PendingMergeSnapshot> {
    let (owner, name) = repository_owner_and_name(repository, "merge-cancellation")?;
    let query = format!("query={PENDING_MERGE_QUERY}");
    let owner_field = format!("owner={owner}");
    let name_field = format!("name={name}");
    let number_field = format!("number={pr}");
    let out = run_in_dir(
        host,
        wt,
        &[
            "gh",
            "api",
            "graphql",
            "--hostname",
            repository.host.as_str(),
            "-f",
            query.as_str(),
            "-F",
            owner_field.as_str(),
            "-F",
            name_field.as_str(),
            "-F",
            number_field.as_str(),
        ],
    )?;
    if !out.status.success() {
        return Err(Error::Command {
            cmd: format!(
                "gh api graphql --hostname {} <Shelbi pending merge snapshot for PR #{pr}>",
                repository.host
            ),
            status: out.status.to_string(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        });
    }
    let value: serde_json::Value = serde_json::from_slice(&out.stdout).map_err(|error| {
        Error::Other(format!(
            "GitHub returned invalid pending-merge JSON for PR #{pr}: {error}"
        ))
    })?;
    reject_graphql_errors(&value, pr, "pending merge snapshot")?;
    parse_pending_merge_snapshot(&value, repository, pr)
}

fn parse_pending_merge_snapshot(
    value: &serde_json::Value,
    repository: &RepositoryIdentity,
    pr: u64,
) -> Result<PendingMergeSnapshot> {
    let api_repository = value.pointer("/data/repository").ok_or_else(|| {
        Error::Other(format!(
            "GitHub pending merge snapshot could not find repository {}",
            repository.name_with_owner
        ))
    })?;
    let repository_id = api_repository
        .get("id")
        .and_then(serde_json::Value::as_str)
        .filter(|id| !id.is_empty())
        .ok_or_else(|| Error::Other("pending merge snapshot omitted repository id".into()))?;
    if repository_id != repository.id {
        return Err(Error::Other(format!(
            "GitHub pending merge snapshot resolved {} as repository id {repository_id}, expected {}",
            repository.name_with_owner, repository.id
        )));
    }
    let pull_request = api_repository
        .get("pullRequest")
        .filter(|value| !value.is_null())
        .ok_or_else(|| Error::Other(format!("GitHub could not find PR #{pr}")))?;
    let required_string = |field: &str| -> Result<String> {
        pull_request
            .get(field)
            .and_then(serde_json::Value::as_str)
            .filter(|value| !value.is_empty())
            .map(str::to_string)
            .ok_or_else(|| {
                Error::Other(format!(
                    "GitHub pending merge snapshot omitted `{field}` for PR #{pr}"
                ))
            })
    };
    Ok(PendingMergeSnapshot {
        repository_id: repository_id.to_string(),
        state: required_string("state")?,
        head_oid: required_string("headRefOid")?,
        base_ref: required_string("baseRefName")?,
        base_oid: required_string("baseRefOid")?,
        head_repository_id: pull_request
            .pointer("/headRepository/id")
            .and_then(serde_json::Value::as_str)
            .filter(|id| !id.is_empty())
            .map(str::to_string)
            .ok_or_else(|| {
                Error::Other(format!(
                    "GitHub pending merge snapshot omitted head repository id for PR #{pr}"
                ))
            })?,
        auto_merge_enabled: pull_request
            .get("autoMergeRequest")
            .is_some_and(|value| !value.is_null()),
        merge_queue_present: pull_request
            .get("mergeQueueEntry")
            .is_some_and(|value| !value.is_null()),
        merge_queue_available: pull_request
            .get("mergeQueue")
            .is_some_and(|value| !value.is_null()),
    })
}

fn delete_remote_head_branch(
    host: &Host,
    wt: &str,
    push_target: &str,
    repository: &str,
    pr: u64,
    expected_head: &str,
    warn_on_failure: bool,
) {
    let pr_str = pr.to_string();
    let view = run_in_dir(
        host,
        wt,
        &[
            "gh",
            "pr",
            "view",
            &pr_str,
            "--repo",
            repository,
            "--json",
            "headRefName",
            "--jq",
            ".headRefName // empty",
        ],
    );
    let head_ref = match view {
        Ok(out) if out.status.success() => String::from_utf8_lossy(&out.stdout).trim().to_string(),
        _ => return,
    };
    if head_ref.is_empty() {
        return;
    }
    let lease = format!("--force-with-lease=refs/heads/{head_ref}:{expected_head}");
    let refspec = format!(":refs/heads/{head_ref}");
    let deleted = run_in_dir(host, wt, &["git", "push", &lease, push_target, &refspec]);
    if warn_on_failure && !matches!(&deleted, Ok(out) if out.status.success()) {
        // The merge already landed; a `deletion` rule (or a moved head) can
        // still block the head-branch cleanup. Degrade to a warning rather
        // than failing the command.
        eprintln!(
            "warning: PR #{pr} merged, but its head branch `{head_ref}` could not be deleted \
             (it may be covered by a deletion rule); delete it manually"
        );
    }
}

fn reject_graphql_errors(value: &serde_json::Value, pr: u64, operation: &str) -> Result<()> {
    if let Some(errors) = value.get("errors") {
        if !matches!(errors, serde_json::Value::Null)
            && !errors
                .as_array()
                .is_some_and(|errors| errors.is_empty())
        {
            return Err(Error::Other(format!(
                "GitHub GraphQL returned errors for PR #{pr} during {operation}"
            )));
        }
    }
    Ok(())
}

/// Best-effort extraction of the first failing required check from the
/// `gh pr checks` output. Rows are tab-separated:
/// `NAME\tSTATUS\tELAPSED\tURL\t[description]`. Status buckets that count
/// as "failing" mirror gh's own buckets: `fail`, `failure`, `cancel`,
/// `cancelled`, `error`.
pub fn first_failing_check(stdout: &str) -> Option<(String, String)> {
    for line in stdout.lines() {
        let cols: Vec<&str> = line.split('\t').collect();
        if cols.len() < 2 {
            continue;
        }
        let name = cols[0].trim();
        let status = cols[1].trim().to_ascii_lowercase();
        let is_fail = matches!(
            status.as_str(),
            "fail" | "failure" | "cancel" | "cancelled" | "error" | "timed_out"
        );
        if !is_fail {
            continue;
        }
        let summary = cols
            .get(4)
            .or_else(|| cols.get(3))
            .copied()
            .unwrap_or("")
            .trim()
            .to_string();
        return Some((name.to_string(), summary));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEST_BASE_SHA: &str = "cccccccccccccccccccccccccccccccccccccccc";

    #[test]
    fn first_failing_check_picks_the_first_fail() {
        let stdout = "lint\tpass\t1m0s\thttps://example/lint\n\
                      build\tfail\t2m0s\thttps://example/build\tcompilation error\n\
                      test\tpending\t0s\thttps://example/test\t\n";
        let got = first_failing_check(stdout).unwrap();
        assert_eq!(got.0, "build");
        assert_eq!(got.1, "compilation error");
    }

    #[test]
    fn first_failing_check_handles_no_failures() {
        let stdout = "lint\tpass\t1m0s\thttps://example/lint\n\
                      build\tpass\t2m0s\thttps://example/build\n";
        assert!(first_failing_check(stdout).is_none());
    }

    #[test]
    fn first_failing_check_handles_alt_fail_buckets() {
        let stdout = "deploy\tcancelled\t30s\thttps://example/deploy\tjob cancelled\n";
        let got = first_failing_check(stdout).unwrap();
        assert_eq!(got.0, "deploy");
        assert_eq!(got.1, "job cancelled");
    }

    #[test]
    fn ci_verdict_wire_format_is_single_line_three_fields() {
        assert_eq!(CiVerdict::Green.as_line(), "green");
        assert_eq!(CiVerdict::Timeout.as_line(), "timeout");
        let red = CiVerdict::Red {
            check: "build".into(),
            summary: "cargo test\nfailed".into(),
        };
        let line = red.as_line();
        assert!(!line.contains('\n'));
        assert!(line.starts_with("red:build:"));
    }

    #[test]
    fn ci_verdict_red_strips_internal_colons() {
        let red = CiVerdict::Red {
            check: "lint:strict".into(),
            summary: "module: oops".into(),
        };
        let line = red.as_line();
        // The wire format keeps exactly three colon-delimited fields so
        // the orchestrator's prompt can split on `:` without ambiguity.
        assert_eq!(line.matches(':').count(), 2);
        assert!(line.starts_with("red:lint_strict:"));
    }

    #[test]
    fn detects_no_required_checks_message_in_stdout() {
        // gh's "no required checks" wire text — exact match on the
        // needle is what triggers the fallback to all-reported mode.
        let stdout = "no required checks reported on the 'main' branch\n";
        assert!(is_no_required_checks_message(stdout, ""));
    }

    #[test]
    fn detects_no_required_checks_message_in_stderr() {
        // gh has flipped between stdout and stderr for this message
        // across versions; both surfaces need to trigger the fallback.
        let stderr = "no required checks reported on the 'develop' branch\n";
        assert!(is_no_required_checks_message("", stderr));
    }

    #[test]
    fn does_not_confuse_real_failures_with_no_required_checks() {
        // A real failing required check must not trip the fallback —
        // an unrelated check output that happens to mention "required"
        // shouldn't either.
        let stdout = "build\tfail\t2m0s\thttps://example/build\tcompilation error\n";
        assert!(!is_no_required_checks_message(stdout, ""));
        let stdout = "no checks reported on the 'feature' branch\n"; // gh's "no checks at all" variant
        assert!(!is_no_required_checks_message(stdout, ""));
    }

    #[test]
    fn detects_no_checks_reported_message() {
        // gh's zero-checks-at-all wire text (no `--required`).
        let stdout = "no checks reported on the 'feature' branch\n";
        assert!(is_no_checks_reported_message(stdout, ""));
        assert!(is_no_checks_reported_message("", stdout));
    }

    #[test]
    fn no_required_message_is_not_a_no_checks_message() {
        // The "no *required* checks reported" text (required mode only)
        // must not be mistaken for the zero-checks case — its substring
        // is "required checks reported", never "no checks reported".
        let stdout = "no required checks reported on the 'main' branch\n";
        assert!(!is_no_checks_reported_message(stdout, ""));
    }

    #[test]
    fn classify_merge_state_maps_gh_statuses() {
        assert_eq!(classify_merge_state("CLEAN"), MergeReadiness::Clean);
        assert_eq!(classify_merge_state("clean"), MergeReadiness::Clean);
        assert_eq!(classify_merge_state(" CLEAN \n"), MergeReadiness::Clean);
        assert_eq!(classify_merge_state("UNKNOWN"), MergeReadiness::Pending);
        assert_eq!(classify_merge_state(""), MergeReadiness::Pending);
        for blocked in ["BLOCKED", "DIRTY", "BEHIND", "UNSTABLE", "DRAFT"] {
            assert_eq!(
                classify_merge_state(blocked),
                MergeReadiness::Blocked,
                "{blocked} should be Blocked"
            );
        }
    }

    #[test]
    fn reported_required_pass_cannot_hide_a_missing_required_context() {
        let snapshot = CiSnapshot {
            repository_id: "R_origin".into(),
            base_ref: "main".into(),
            base_oid: TEST_BASE_SHA.into(),
            head_oid: "reviewed".into(),
            head_repository_id: "R_origin".into(),
            merge_state: "BLOCKED".into(),
            checks: vec![CiSnapshotCheck {
                name: "build".into(),
                link: "https://example/build".into(),
                state: SnapshotCheckState::Pass,
                raw_state: "SUCCESS".into(),
                is_required: true,
                is_github_actions: true,
            }],
        };

        assert_eq!(
            classify_ci_snapshot(&snapshot, true),
            None,
            "GitHub BLOCKED can mean another configured required context has not reported yet"
        );
    }

    #[test]
    fn optional_failure_does_not_block_passing_required_checks() {
        let snapshot = CiSnapshot {
            repository_id: "R_origin".into(),
            base_ref: "main".into(),
            base_oid: TEST_BASE_SHA.into(),
            head_oid: "reviewed".into(),
            head_repository_id: "R_origin".into(),
            merge_state: "UNSTABLE".into(),
            checks: vec![
                CiSnapshotCheck {
                    name: "required-build".into(),
                    link: "https://example/required".into(),
                    state: SnapshotCheckState::Pass,
                    raw_state: "SUCCESS".into(),
                    is_required: true,
                    is_github_actions: true,
                },
                CiSnapshotCheck {
                    name: "optional-preview".into(),
                    link: "https://example/optional".into(),
                    state: SnapshotCheckState::Fail,
                    raw_state: "FAILURE".into(),
                    is_required: false,
                    is_github_actions: false,
                },
            ],
        };

        assert_eq!(classify_ci_snapshot(&snapshot, true), Some(CiVerdict::Green));
    }

    /// Build a single rollup check for the premature-green fallback tests.
    fn fallback_check(
        name: &str,
        state: SnapshotCheckState,
        is_github_actions: bool,
    ) -> CiSnapshotCheck {
        CiSnapshotCheck {
            name: name.into(),
            link: format!("https://example/{name}"),
            state,
            raw_state: match state {
                SnapshotCheckState::Pass => "SUCCESS",
                SnapshotCheckState::Pending => "IN_PROGRESS",
                SnapshotCheckState::Fail => "FAILURE",
            }
            .into(),
            // None of these fallback checks are branch-protection required — the
            // repo is unprotected, which is exactly the vulnerable path.
            is_required: false,
            is_github_actions,
        }
    }

    /// A CLEAN, no-required-checks snapshot carrying `checks` — the shape a
    /// freshly-pushed PR on an unprotected repo presents to the grader.
    fn fallback_snapshot(checks: Vec<CiSnapshotCheck>) -> CiSnapshot {
        CiSnapshot {
            repository_id: "R_origin".into(),
            base_ref: "main".into(),
            base_oid: TEST_BASE_SHA.into(),
            head_oid: "reviewed".into(),
            head_repository_id: "R_origin".into(),
            merge_state: "CLEAN".into(),
            checks,
        }
    }

    #[test]
    fn fallback_third_party_only_is_pending_until_the_actions_run_or_grace() {
        // The premature-green race: seconds after a push the only reported
        // context is an already-green third-party status (Vercel). The repo's
        // `app-ci` run has not been created yet.
        let snapshot = fallback_snapshot(vec![fallback_check(
            "Vercel Preview Comments",
            SnapshotCheckState::Pass,
            false,
        )]);
        assert_eq!(
            classify_ci_snapshot(&snapshot, false),
            None,
            "an all-passing but Actions-free snapshot right after a push is pending, not green"
        );
        // Once the settle grace elapses, this is a PR that genuinely triggers no
        // Actions workflow (a docs-only diff) — grade it green on merge state.
        assert_eq!(
            classify_ci_snapshot(&snapshot, true),
            Some(CiVerdict::Green),
            "after the settle grace a no-Actions PR is green on CLEAN merge state"
        );
    }

    #[test]
    fn fallback_empty_check_set_is_pending_until_grace() {
        // No checks at all right after a push: still pending, never immediate
        // green.
        let snapshot = fallback_snapshot(vec![]);
        assert_eq!(classify_ci_snapshot(&snapshot, false), None);
        assert_eq!(
            classify_ci_snapshot(&snapshot, true),
            Some(CiVerdict::Green)
        );
    }

    #[test]
    fn fallback_attached_actions_run_is_green_before_the_grace() {
        // The authoritative signal: GitHub Actions has attached a completed run
        // for this head. That is green immediately — no need to wait out the
        // grace that only guards the Actions-free window.
        let snapshot = fallback_snapshot(vec![
            fallback_check("build", SnapshotCheckState::Pass, true),
            fallback_check("Vercel Preview Comments", SnapshotCheckState::Pass, false),
        ]);
        assert_eq!(
            classify_ci_snapshot(&snapshot, false),
            Some(CiVerdict::Green),
            "a completed Actions run is positive evidence; no settle wait needed"
        );
    }

    #[test]
    fn fallback_partial_actions_jobs_stay_pending() {
        // app-ci has attached but one job is still running. Pending regardless of
        // how long we have observed the head — the grace never promotes a
        // partial-but-present check set.
        let snapshot = fallback_snapshot(vec![
            fallback_check("msrv", SnapshotCheckState::Pass, true),
            fallback_check("build", SnapshotCheckState::Pass, true),
            fallback_check("smoke", SnapshotCheckState::Pending, true),
            fallback_check("Vercel Preview Comments", SnapshotCheckState::Pass, false),
        ]);
        assert_eq!(classify_ci_snapshot(&snapshot, false), None);
        assert_eq!(classify_ci_snapshot(&snapshot, true), None);
    }

    #[test]
    fn fallback_failed_actions_job_is_red() {
        let snapshot = fallback_snapshot(vec![
            fallback_check("build", SnapshotCheckState::Fail, true),
            fallback_check("Vercel Preview Comments", SnapshotCheckState::Pass, false),
        ]);
        assert_eq!(
            classify_ci_snapshot(&snapshot, true),
            Some(CiVerdict::Red {
                check: "build".into(),
                summary: "FAILURE".into(),
            })
        );
    }

    #[test]
    fn parse_snapshot_check_skips_null_rollup_placeholders() {
        // GitHub occasionally emits a nameless rollup placeholder. It must be
        // ignored, not counted as a passing check and not a fatal error.
        let null_node = serde_json::json!({ "name": null, "status": null });
        assert_eq!(parse_snapshot_check(1, &null_node).unwrap(), None);

        // A GitHub Actions CheckRun is tagged as such via its check suite's app.
        let actions = serde_json::json!({
            "__typename": "CheckRun",
            "name": "build",
            "status": "COMPLETED",
            "conclusion": "SUCCESS",
            "detailsUrl": "https://example/build",
            "isRequired": false,
            "checkSuite": { "app": { "slug": "github-actions" } },
        });
        let parsed = parse_snapshot_check(1, &actions).unwrap().unwrap();
        assert!(parsed.is_github_actions, "an Actions CheckRun must be tagged");
        assert_eq!(parsed.state, SnapshotCheckState::Pass);

        // A legacy commit status (Vercel) has no check suite and is not Actions.
        let status = serde_json::json!({
            "__typename": "StatusContext",
            "context": "Vercel Preview Comments",
            "state": "SUCCESS",
            "targetUrl": "https://example/vercel",
            "isRequired": false,
        });
        let parsed = parse_snapshot_check(1, &status).unwrap().unwrap();
        assert!(
            !parsed.is_github_actions,
            "a legacy commit status is not a GitHub Actions run"
        );
    }

    #[test]
    fn classify_poll_required_mode() {
        // Exit 0 in the strict path is green outright — no merge-state
        // detour.
        assert_eq!(
            classify_poll(WatchMode::Required, 0, "", ""),
            PollOutcome::Green
        );
        // Exit 8 is pending.
        assert_eq!(
            classify_poll(WatchMode::Required, 8, "", ""),
            PollOutcome::Pending
        );
        // "no required checks" flips to the fallback.
        assert_eq!(
            classify_poll(
                WatchMode::Required,
                1,
                "no required checks reported on the 'main' branch\n",
                "",
            ),
            PollOutcome::FlipToAllReported
        );
        // A genuine required-check failure stays red with the check named.
        let red = classify_poll(
            WatchMode::Required,
            1,
            "build\tfail\t2m0s\thttps://example/build\tcompilation error\n",
            "",
        );
        assert_eq!(
            red,
            PollOutcome::Red {
                check: "build".into(),
                summary: "compilation error".into(),
            }
        );
    }

    #[test]
    fn classify_poll_all_reported_mode() {
        // All reported checks passing → confirm merge state, don't go
        // green blind.
        assert_eq!(
            classify_poll(WatchMode::AllReported, 0, "", ""),
            PollOutcome::ConfirmMergeState
        );
        // Exit 8 is still pending.
        assert_eq!(
            classify_poll(WatchMode::AllReported, 8, "", ""),
            PollOutcome::Pending
        );
        // No checks at all → confirm merge state (the zero-checks fix).
        assert_eq!(
            classify_poll(
                WatchMode::AllReported,
                1,
                "no checks reported on the 'docs-only' branch\n",
                "",
            ),
            PollOutcome::ConfirmMergeState
        );
        // A non-required check that actually failed still goes red.
        let red = classify_poll(
            WatchMode::AllReported,
            1,
            "Vercel\tfail\t30s\thttps://example/vercel\tbuild error\n",
            "",
        );
        assert_eq!(
            red,
            PollOutcome::Red {
                check: "Vercel".into(),
                summary: "build error".into(),
            }
        );
    }
}

#[cfg(all(test, unix))]
mod pr_create_tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::ffi::OsString;
    use std::path::{Path, PathBuf};
    use std::process::Command;

    use shelbi_core::{
        AgentRunnerSpec, GitConfig, HeartbeatConfig, MachineKind, MergeStrategy, OrchestratorSpec,
        ZenConfig, ZenDangerPaths,
    };

    const TASK_BRANCH: &str = "jlong/reviewed-head";
    const REPLACEMENT_BRANCH: &str = "jlong/replacement-task";
    const PROJECT_NAME: &str = "pr-create-test";
    const ORIGIN_REPOSITORY_ID: &str = "R_origin";
    const ORIGIN_REPOSITORY_NAME: &str = "example/repo";
    const CI_BASE_SHA: &str = "cccccccccccccccccccccccccccccccccccccccc";

    /// Every `gh pr view --json` / `gh pr list --json` field gh 2.46.0 knows
    /// (Ubuntu's packaged gh, as found on remote Linux machines). Newer gh
    /// adds fields such as `baseRefOid`; production code must not depend on
    /// them, so every stub below rejects anything outside this list.
    const GH_2_46_PR_JSON_FIELDS: &str = "additions,assignees,author,autoMergeRequest,\
        baseRefName,body,changedFiles,closed,closedAt,comments,commits,createdAt,deletions,\
        files,headRefName,headRefOid,headRepository,headRepositoryOwner,id,isCrossRepository,\
        isDraft,labels,latestReviews,maintainerCanModify,mergeCommit,mergeStateStatus,\
        mergeable,mergedAt,mergedBy,milestone,number,potentialMergeCommit,projectCards,\
        projectItems,reactionGroups,reviewDecision,reviewRequests,reviews,state,\
        statusCheckRollup,title,updatedAt,url";

    /// Shell prelude for every `gh` stub: a `pr view`/`pr list` asking for a
    /// `--json` field gh 2.46.0 lacks fails exactly the way real gh does
    /// (`Unknown JSON field: "baseRefOid"`, exit 1).
    fn gh_json_field_guard() -> String {
        format!(
            r#"case "$1 $2" in
  "pr view"|"pr list")
    prev=
    for arg in "$@"; do
      if [ "$prev" = --json ]; then
        old_ifs=$IFS
        IFS=,
        for field in $arg; do
          case ",{GH_2_46_PR_JSON_FIELDS}," in
            *",$field,"*) ;;
            *) printf 'Unknown JSON field: "%s"\n' "$field" >&2; exit 1 ;;
          esac
        done
        IFS=$old_ifs
      fi
      prev=$arg
    done
    ;;
esac
"#
        )
    }

    struct EnvGuard {
        shell: Option<OsString>,
        home: Option<OsString>,
        shelbi_home: Option<OsString>,
    }

    impl EnvGuard {
        fn install(home: &Path) -> Self {
            let guard = Self {
                shell: std::env::var_os("SHELL"),
                home: std::env::var_os("HOME"),
                shelbi_home: std::env::var_os("SHELBI_HOME"),
            };
            std::fs::create_dir_all(home.join("shelbi-home")).unwrap();
            std::env::set_var("SHELL", "/bin/sh");
            std::env::set_var("HOME", home);
            std::env::set_var("SHELBI_HOME", home.join("shelbi-home"));
            guard
        }
    }

    impl Drop for EnvGuard {
        fn drop(&mut self) {
            restore_env("SHELL", self.shell.take());
            restore_env("HOME", self.home.take());
            restore_env("SHELBI_HOME", self.shelbi_home.take());
        }
    }

    fn restore_env(key: &str, value: Option<OsString>) {
        match value {
            Some(value) => std::env::set_var(key, value),
            None => std::env::remove_var(key),
        }
    }

    fn run_git(dir: &Path, args: &[&str]) {
        let out = Command::new("git")
            .current_dir(dir)
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {} failed in {}: {}",
            args.join(" "),
            dir.display(),
            String::from_utf8_lossy(&out.stderr)
        );
    }

    fn git_stdout(dir: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .current_dir(dir)
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {} failed in {}: {}",
            args.join(" "),
            dir.display(),
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    /// Create a real bare origin and a workspace clone at the path Shelbi
    /// resolves for `ws1`. The task branch starts with one reviewed commit;
    /// callers choose whether that initial head is already on origin.
    fn setup_repo(push_task_branch: bool) -> (tempfile::TempDir, PathBuf, PathBuf) {
        let base = tempfile::tempdir().unwrap();
        let origin = base.path().join("origin.git");
        run_git(
            base.path(),
            &[
                "init",
                "-q",
                "--bare",
                "-b",
                "main",
                origin.to_str().unwrap(),
            ],
        );

        let worktree = base.path().join(".shelbi").join("wt").join("ws1");
        std::fs::create_dir_all(worktree.parent().unwrap()).unwrap();
        run_git(
            base.path(),
            &[
                "clone",
                "-q",
                origin.to_str().unwrap(),
                worktree.to_str().unwrap(),
            ],
        );
        run_git(&worktree, &["config", "user.email", "test@example.com"]);
        run_git(&worktree, &["config", "user.name", "Test"]);
        // A signing `~/.gitconfig` signs `git commit` but never `commit-tree`,
        // which keeps a squash apart from the head it squashes on that machine
        // only. Sign nothing, so every machine builds the objects CI does.
        run_git(&worktree, &["config", "commit.gpgsign", "false"]);
        // A materialized workspace git-excludes Shelbi's `.shelbi/` footprint
        // (ready marker, pushed-tip sidecar), so writing it never dirties the
        // worktree another task may be using.
        std::fs::write(worktree.join(".git").join("info").join("exclude"), ".shelbi/\n").unwrap();

        std::fs::write(worktree.join("seed.txt"), "seed\n").unwrap();
        run_git(&worktree, &["add", "seed.txt"]);
        run_git(&worktree, &["commit", "-q", "-m", "seed main"]);
        run_git(&worktree, &["push", "-q", "-u", "origin", "main"]);
        run_git(&worktree, &["checkout", "-q", "-b", TASK_BRANCH]);
        std::fs::write(worktree.join("task.txt"), "initial task work\n").unwrap();
        run_git(&worktree, &["add", "task.txt"]);
        run_git(&worktree, &["commit", "-q", "-m", "initial task work"]);
        if push_task_branch {
            run_git(&worktree, &["push", "-q", "-u", "origin", TASK_BRANCH]);
        }

        (base, origin, worktree)
    }

    fn project(work_dir: &Path) -> Project {
        let mut runners = BTreeMap::new();
        runners.insert(
            "claude".to_string(),
            AgentRunnerSpec {
                command: "claude".into(),
                flags: Vec::new(),
                prompt_injection: None,
                dialog_signatures: Vec::new(),
                integration: None,
            },
        );
        Project { session: Default::default(),
            name: PROJECT_NAME.into(),
            label: None,
            display_name: None,
            repo: work_dir.to_string_lossy().into_owned(),
            default_branch: "main".into(),
            default_workflow: None,
            config_mode: None,
            machines: vec![Machine {
                name: "hub".into(),
                kind: MachineKind::Local,
                work_dir: work_dir.to_path_buf(),
                host: None,
                tags: Vec::new(),
                forward: None,
            }],
            orchestrator: OrchestratorSpec::new("claude"),
            agent_runners: runners,
            editor: None,
            github_url: None,
            workspaces: vec![WorkspaceSpec {
                name: "ws1".into(),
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
            // The stub `gh` stands in for GitHub; the origin is a path.
            git: GitConfig {
                host: Some(shelbi_core::GitHost::Github),
                ..GitConfig::default()
            },
            review: shelbi_core::ReviewConfig::default(),
        }
    }

    fn ci_project(work_dir: &Path, hub_checkout: &Path) -> Project {
        let mut project = project(work_dir);
        project.machines[0].work_dir = hub_checkout.to_path_buf();
        project
    }

    // --- probe-worktree leak sweep + target cap + signal cleanup ---

    /// A minimal local git repo whose `.shelbi/wt/hub` checkout is the probe
    /// anchor; probe worktrees are siblings under `.shelbi/wt/`.
    fn probe_anchor_repo() -> (tempfile::TempDir, PathBuf) {
        let base = tempfile::tempdir().unwrap();
        let wt = base.path().join(".shelbi").join("wt").join("hub");
        std::fs::create_dir_all(wt.parent().unwrap()).unwrap();
        run_git(base.path(), &["init", "-q", "-b", "main", wt.to_str().unwrap()]);
        run_git(&wt, &["config", "user.email", "t@example.com"]);
        run_git(&wt, &["config", "user.name", "Test"]);
        std::fs::write(wt.join("seed.txt"), "seed\n").unwrap();
        run_git(&wt, &["add", "seed.txt"]);
        run_git(&wt, &["commit", "-q", "-m", "seed"]);
        (base, wt)
    }

    #[test]
    fn sweep_removes_stale_probe_worktree_but_keeps_a_live_one() {
        let (_base, anchor) = probe_anchor_repo();
        let parent = anchor.parent().unwrap();
        // A worktree whose owner pid is gone — the SIGKILLed/crashed probe leak.
        let dead = parent.join(format!("{PROBE_WORKTREE_PREFIX}999999999-task-0"));
        run_git(
            &anchor,
            &["worktree", "add", "--detach", dead.to_str().unwrap(), "HEAD"],
        );
        // A worktree owned by a live pid (this process) — a concurrent probe.
        let live = parent.join(format!(
            "{PROBE_WORKTREE_PREFIX}{}-task-0",
            std::process::id()
        ));
        run_git(
            &anchor,
            &["worktree", "add", "--detach", live.to_str().unwrap(), "HEAD"],
        );
        // An unrelated sibling with the prefix but no numeric pid is left alone.
        let not_a_probe = parent.join(format!("{PROBE_WORKTREE_PREFIX}notapid"));
        std::fs::create_dir_all(&not_a_probe).unwrap();
        assert!(dead.exists() && live.exists());

        sweep_stale_probe_worktrees(&Host::Local, &anchor);

        assert!(!dead.exists(), "a stale probe worktree should be swept");
        assert!(live.exists(), "a live probe's worktree must never be swept");
        assert!(
            not_a_probe.exists(),
            "a prefixed dir without a numeric owner pid is not a sweepable probe worktree"
        );
    }

    #[test]
    fn cap_clears_target_over_cap_keeps_under_and_skips_when_in_use() {
        // `EnvGuard::install` mutates process-wide `SHELBI_HOME`, which the
        // zen-target lock path resolves under. Serialize against the other
        // env-mutating tests in this module so our lock key doesn't resolve
        // under a sibling's home (masking `InUse`) and we don't corrupt theirs.
        let _lock = crate::test_lock::acquire();
        let base = tempfile::tempdir().unwrap();
        let _env = EnvGuard::install(base.path());
        let target = base.path().join("target");

        // Over the cap (cap = 0, dir holds a 1 MiB file) → removed.
        std::fs::create_dir_all(&target).unwrap();
        std::fs::write(target.join("big"), vec![0u8; 1024 * 1024]).unwrap();
        assert_eq!(
            cap_shared_cargo_target(&Host::Local, &target, 0).unwrap(),
            CapOutcome::Removed
        );
        assert!(!target.exists(), "an over-cap target is cleared before the build");

        // Under the cap → left strictly alone.
        std::fs::create_dir_all(&target).unwrap();
        std::fs::write(target.join("small"), b"x").unwrap();
        assert_eq!(
            cap_shared_cargo_target(&Host::Local, &target, 100 * shelbi_core::GIB).unwrap(),
            CapOutcome::UnderCap
        );
        assert!(target.exists());

        // A concurrent build holds the shared lock → cleanup skips, even over cap.
        let key = shared_target_lock_key(&Host::Local, &target);
        let _build = shelbi_state::lock_zen_target_build(&key).unwrap();
        assert_eq!(
            cap_shared_cargo_target(&Host::Local, &target, 0).unwrap(),
            CapOutcome::InUse("another Zen probe is building in it".into())
        );
        assert!(target.exists(), "a target a build is using is never cleared");

        // No target yet → nothing to do.
        assert_eq!(
            cap_shared_cargo_target(&Host::Local, &base.path().join("nope"), 0).unwrap(),
            CapOutcome::Absent
        );
    }

    #[test]
    fn probe_worktree_is_registered_on_add_and_removed_on_signal_cleanup() {
        let (_base, anchor) = probe_anchor_repo();
        let head = git_stdout(&anchor, &["rev-parse", "HEAD"]).trim().to_string();
        let probe = anchor.parent().unwrap().join(format!(
            "{PROBE_WORKTREE_PREFIX}{}-sig-0",
            std::process::id()
        ));

        add_probe_worktree(&Host::Local, &anchor, &probe, &head).unwrap();
        assert!(probe.exists());
        assert!(
            probe_worktree_registered(&probe),
            "add must register the worktree so a signal can clean it"
        );

        // The SIGINT/SIGTERM path removes registered worktrees and deregisters.
        let handle = ActiveProbeWorktree {
            host: Host::Local,
            anchor: anchor.clone(),
            path: probe.clone(),
        };
        remove_probe_worktrees(std::slice::from_ref(&handle));
        assert!(!probe.exists(), "signal cleanup removes the probe worktree");
        assert!(
            !probe_worktree_registered(&probe),
            "removal deregisters so later cleanup doesn't chase it"
        );
    }

    #[test]
    fn probe_worktree_owner_pid_parses_only_a_numeric_owner() {
        assert_eq!(
            probe_worktree_owner_pid(".shelbi-probe-4321-some-task-id-0"),
            Some(4321)
        );
        assert_eq!(probe_worktree_owner_pid(".shelbi-probe-notapid-0"), None);
        assert_eq!(probe_worktree_owner_pid("unrelated-dir"), None);
        // This process's own pid always reads as alive.
        assert!(probe_owner_is_alive(std::process::id() as i32));
        assert!(!probe_owner_is_alive(999_999_999));
    }

    fn project_with_probe_check(work_dir: &Path) -> Project {
        let mut project = project(work_dir);
        project.zen.checks.local = vec![
            "test -f task.txt && test -f base-fix.txt && test ! -e replacement.txt && git rev-parse HEAD"
                .into(),
        ];
        project.zen.danger_paths = ZenDangerPaths::Override(vec!["task.txt".into()]);
        project
    }

    fn task() -> Issue {
        let now = chrono::Utc::now();
        Issue {
            id: "reviewed-head".into(),
            title: "reviewed head".into(),
            column: Column::review(),
            priority: 0,
            assigned_to: Some("ws1".into()),
            workflow: None,
            branch: Some(TASK_BRANCH.into()),
            pr: None,
            depends_on: Vec::new(),
            prefers_machine: None,
            zen: None,
            launch: None,
            created_at: now,
            updated_at: now,
            params: BTreeMap::new(),
        }
    }

    #[test]
    fn open_board_reads_the_daemon_index_not_the_backend() {
        // The Zen scan sweeps (CI poll, merge-reconcile, dry-run tick, the
        // eligibility board) read the open board from the daemon-owned
        // `board-index.json` (§5) via `open_board`, never a per-tick `gh` sweep.
        // A `github` project with a seeded index and no `gh` reachable still
        // resolves — the sentinel id exists on no backend, so returning it
        // proves the file was the source.
        let _lock = crate::test_lock::acquire();
        let home = tempfile::tempdir().unwrap();
        let _env = EnvGuard::install(home.path());

        let mut proj = project(std::path::Path::new("/tmp/zen-open"));
        proj.name = "zen-open".into();
        proj.issue_tracker = shelbi_core::IssueTrackerConfig {
            backend: shelbi_core::IssueTrackerBackend::Github,
            github: Some(shelbi_core::GithubConnection {
                repo: "owner/repo".into(),
                rules: Vec::new(),
            }),
            ..Default::default()
        };

        let mut t = task();
        t.id = "sentinel-open".into();
        t.column = Column::in_progress();
        let mut idx = shelbi_state::BoardIndex::fresh(vec![shelbi_state::IssueFile {
            task: t,
            body: String::new(),
            tracker_assignees: Vec::new(),
            home: shelbi_state::IssueHome::Local,
        }]);
        idx.repo = Some(shelbi_state::github_board_repo("owner/repo"));
        shelbi_state::write_board_index("zen-open", &idx).unwrap();

        let board = open_board(&proj).unwrap();
        assert!(
            board.iter().any(|tf| tf.task.id == "sentinel-open"),
            "the open card came from the daemon index"
        );
    }

    fn pinned_identity(head_sha: &str, base_sha: &str) -> PinnedPrIdentity {
        PinnedPrIdentity {
            repository: "github.com/example/repo".into(),
            repository_id: ORIGIN_REPOSITORY_ID.into(),
            base_branch: "main".into(),
            base_sha: base_sha.into(),
            integration_sha: head_sha.into(),
            head_sha: head_sha.into(),
            published_head_sha: None,
        }
    }

    fn pr_identity(worktree: &Path, origin: &Path, head_sha: &str) -> PinnedPrIdentity {
        let base_sha = git_stdout(
            origin.parent().unwrap(),
            &[
                "--git-dir",
                origin.to_str().unwrap(),
                "rev-parse",
                "refs/heads/main",
            ],
        );
        let mut identity = pinned_identity(head_sha, &base_sha);
        let tree = git_stdout(worktree, &["rev-parse", &format!("{head_sha}^{{tree}}")]);
        let message = git_stdout(worktree, &["show", "-s", "--format=%B", head_sha]);
        identity.integration_sha = git_stdout(
            worktree,
            &["commit-tree", &tree, "-p", &base_sha, "-m", &message],
        );
        identity
    }

    fn report_identity(report: &ProbeReport) -> PinnedPrIdentity {
        PinnedPrIdentity {
            repository: report.repository.clone(),
            repository_id: report.repository_id.clone(),
            base_branch: report.base_branch.clone(),
            base_sha: report.base_sha.clone(),
            integration_sha: report
                .integration_sha
                .clone()
                .expect("clean probe has an integration commit"),
            head_sha: report.head_sha.clone(),
            published_head_sha: Some(report.published_head_sha.clone()),
        }
    }

    fn ci_identity(head_sha: &str) -> PinnedPrIdentity {
        pinned_identity(head_sha, CI_BASE_SHA)
    }

    fn local_head(worktree: &Path) -> String {
        git_stdout(worktree, &["rev-parse", "HEAD"])
    }

    fn task_branch_head(worktree: &Path) -> String {
        git_stdout(
            worktree,
            &["rev-parse", &format!("refs/heads/{TASK_BRANCH}")],
        )
    }

    fn pinned_pr_identity(worktree: &Path, head_sha: &str) -> PinnedPrIdentity {
        let base_sha = git_stdout(worktree, &["rev-parse", "main"]);
        let tree = git_stdout(worktree, &["rev-parse", &format!("{head_sha}^{{tree}}")]);
        let message = git_stdout(worktree, &["show", "-s", "--format=%B", head_sha]);
        let integration_sha = git_stdout(
            worktree,
            &["commit-tree", &tree, "-p", &base_sha, "-m", &message],
        );
        PinnedPrIdentity {
            repository: "github.com/example/repo".into(),
            repository_id: ORIGIN_REPOSITORY_ID.into(),
            base_branch: "main".into(),
            base_sha,
            integration_sha,
            head_sha: head_sha.into(),
            published_head_sha: None,
        }
    }

    fn remote_head(origin: &Path) -> String {
        git_stdout(
            origin.parent().unwrap(),
            &[
                "--git-dir",
                origin.to_str().unwrap(),
                "rev-parse",
                &format!("refs/heads/{TASK_BRANCH}"),
            ],
        )
    }

    fn remote_branch_exists(worktree: &Path) -> bool {
        !git_stdout(worktree, &["ls-remote", "--heads", "origin", TASK_BRANCH]).is_empty()
    }

    fn gh_calls(log: &Path) -> String {
        std::fs::read_to_string(log).unwrap_or_default()
    }

    /// Install a stateful `gh` stub in a login-shell PATH. `pr list` exposes
    /// `initial_pr`, `pr create` creates #42, and `pr view` normally reports
    /// the real bare-origin branch tip. `head_override` simulates GitHub still
    /// reporting an obsolete PR head after a push.
    fn install_gh_stub(
        stub_home: &Path,
        origin: &Path,
        initial_pr: Option<u64>,
        head_override: Option<&str>,
    ) -> PathBuf {
        let bin = stub_home.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let number_file = stub_home.join("pr-number");
        let override_file = stub_home.join("head-override");
        let base_override = stub_home.join("base-override");
        let base_oid_override = stub_home.join("base-oid-override");
        let repository_id_override = stub_home.join("repository-id-override");
        let repository_name_override = stub_home.join("repository-name-override");
        let repository_url_override = stub_home.join("repository-url-override");
        let log_file = stub_home.join("gh.log");
        if let Some(number) = initial_pr {
            std::fs::write(&number_file, format!("{number}\n")).unwrap();
        }
        if let Some(oid) = head_override {
            std::fs::write(&override_file, format!("{oid}\n")).unwrap();
        }

        let q = shelbi_agent::shell_escape;
        let script = format!(
            r#"#!/bin/sh
{json_guard}
case "$1 $2" in
  "api graphql")
    op=unknown
    number=
    for arg in "$@"; do
      case "$arg" in
        query=*ShelbiPrIdentity*) op=pr-identity ;;
        number=*) number=${{arg#number=}} ;;
      esac
    done
    printf 'api graphql --hostname %s op=%s number=%s\n' "$4" "$op" "$number" >> {log}
    ;;
  *) printf '%s\n' "$*" >> {log} ;;
esac
case "$1 $2" in
  "repo view")
    if [ -f {repository_url_override} ]; then
      repository_url=$(cat {repository_url_override})
    else
      repository_url={origin_repository_url}
    fi
    printf '%s\n' {origin_repository_id} {origin_repository_name} "$repository_url"
    ;;
  "pr list")
    if [ -f {number} ]; then cat {number}; fi
    ;;
  "api graphql")
    if [ "$op" != pr-identity ]; then
      printf 'unexpected gh graphql operation: %s\n' "$op" >&2
      exit 64
    fi
    if [ -f {head_override} ]; then
      cat {head_override}
    else
      git --git-dir={origin} rev-parse {remote_ref}
    fi
    printf '%s\n' {task_branch}
    if [ -f {base_override} ]; then cat {base_override}; else printf '%s\n' main; fi
    if [ -f {base_oid_override} ]; then
      cat {base_oid_override}
    else
      git --git-dir={origin} rev-parse refs/heads/main
    fi
    if [ -f {repository_id_override} ]; then
      cat {repository_id_override}
    else
      printf '%s\n' {origin_repository_id}
    fi
    if [ -f {repository_name_override} ]; then
      cat {repository_name_override}
    else
      printf '%s\n' {origin_repository_name}
    fi
    ;;
  "pr create")
    printf '%s\n' 42 > {number}
    printf '%s\n' https://github.com/example/repo/pull/42
    ;;
  *)
    printf 'unexpected gh invocation: %s\n' "$*" >&2
    exit 64
    ;;
esac
"#,
            json_guard = gh_json_field_guard(),
            log = q(&log_file.to_string_lossy()),
            number = q(&number_file.to_string_lossy()),
            head_override = q(&override_file.to_string_lossy()),
            base_override = q(&base_override.to_string_lossy()),
            base_oid_override = q(&base_oid_override.to_string_lossy()),
            repository_id_override = q(&repository_id_override.to_string_lossy()),
            repository_name_override = q(&repository_name_override.to_string_lossy()),
            repository_url_override = q(&repository_url_override.to_string_lossy()),
            origin = q(&origin.to_string_lossy()),
            remote_ref = q(&format!("refs/heads/{TASK_BRANCH}")),
            task_branch = q(TASK_BRANCH),
            origin_repository_id = q(ORIGIN_REPOSITORY_ID),
            origin_repository_name = q(ORIGIN_REPOSITORY_NAME),
            origin_repository_url = q("https://github.com/example/repo"),
        );
        let gh = bin.join("gh");
        shelbi_state::test_support::write_executable(&gh, script);
        std::fs::write(
            stub_home.join(".profile"),
            format!("export PATH=\"{}:$PATH\"\n", crate::test_lock::sh_path(&bin)),
        )
        .unwrap();
        log_file
    }

    /// Install a `gh` stub that models GitHub's eventually-consistent PR view
    /// after a fresh `pr create`: `pr list` reports no existing PR (so the flow
    /// creates one, numbered 42), and the first `lag_reads` `pr view` calls
    /// report `stale_head` before the view converges to the branch's real tip.
    /// Everything else mirrors [`install_gh_stub`].
    fn install_gh_stub_lagging_created_pr(
        stub_home: &Path,
        origin: &Path,
        stale_head: &str,
        lag_reads: u32,
    ) -> PathBuf {
        let bin = stub_home.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let log_file = stub_home.join("gh.log");
        let view_reads = stub_home.join("pr-view-reads");
        let q = shelbi_agent::shell_escape;
        let script = format!(
            r#"#!/bin/sh
{json_guard}
case "$1 $2" in
  "api graphql")
    case "$*" in
      *ShelbiPrIdentity*) ;;
      *) printf 'unexpected gh graphql invocation: %s\n' "$*" >&2; exit 64 ;;
    esac
    for arg in "$@"; do
      case "$arg" in number=*) number=${{arg#number=}} ;; esac
    done
    printf 'api graphql --hostname %s op=pr-identity number=%s\n' "$4" "$number" >> {log}
    ;;
  *) printf '%s\n' "$*" >> {log} ;;
esac
case "$1 $2" in
  "repo view")
    printf '%s\n' {origin_repository_id} {origin_repository_name} {origin_repository_url}
    ;;
  "pr list")
    ;;
  "pr create")
    printf '%s\n' https://github.com/example/repo/pull/42
    ;;
  "api graphql")
    reads=0
    if [ -f {view_reads} ]; then reads=$(cat {view_reads}); fi
    reads=$((reads + 1))
    printf '%s\n' "$reads" > {view_reads}
    if [ "$reads" -le {lag_reads} ]; then
      printf '%s\n' {stale_head}
    else
      git --git-dir={origin} rev-parse {remote_ref}
    fi
    printf '%s\n' {task_branch}
    printf '%s\n' main
    git --git-dir={origin} rev-parse refs/heads/main
    printf '%s\n' {origin_repository_id}
    printf '%s\n' {origin_repository_name}
    ;;
  *)
    printf 'unexpected gh invocation: %s\n' "$*" >&2
    exit 64
    ;;
esac
"#,
            json_guard = gh_json_field_guard(),
            log = q(&log_file.to_string_lossy()),
            view_reads = q(&view_reads.to_string_lossy()),
            lag_reads = lag_reads,
            stale_head = q(stale_head),
            origin = q(&origin.to_string_lossy()),
            remote_ref = q(&format!("refs/heads/{TASK_BRANCH}")),
            task_branch = q(TASK_BRANCH),
            origin_repository_id = q(ORIGIN_REPOSITORY_ID),
            origin_repository_name = q(ORIGIN_REPOSITORY_NAME),
            origin_repository_url = q("https://github.com/example/repo"),
        );
        let gh = bin.join("gh");
        shelbi_state::test_support::write_executable(&gh, script);
        std::fs::write(
            stub_home.join(".profile"),
            format!("export PATH=\"{}:$PATH\"\n", crate::test_lock::sh_path(&bin)),
        )
        .unwrap();
        log_file
    }

    /// Install a stateful GitHub stub for the public pinned-merge workflow.
    /// The pending snapshot starts OPEN, an enqueue mutation advances it to a
    /// queue entry pinned to `reviewed_head`, and callers can mark that queued
    /// request MERGED before retrying. A direct merge advances straight from
    /// OPEN to MERGED.
    fn install_pr_merge_stub(
        stub_home: &Path,
        expected: &PinnedPrIdentity,
        merge_queue_available: bool,
    ) -> (PathBuf, PathBuf) {
        let reviewed_head = expected.integration_sha.as_str();
        let reviewed_base = expected.base_sha.as_str();
        let bin = stub_home.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let log_file = stub_home.join("gh.log");
        let pr_base = stub_home.join("pr-base");
        std::fs::write(&pr_base, "main\n").unwrap();
        // The title the PR was opened with: the candidate's, as `setup_repo` has it.
        let pr_title = stub_home.join("pr-title");
        std::fs::write(&pr_title, "initial task work\n").unwrap();
        let rules = stub_home.join("rules.json");
        let protected = stub_home.join("protected");
        std::fs::write(&rules, "[]\n").unwrap();
        let queued_marker = stub_home.join("queued");
        let merged_marker = stub_home.join("merged");
        let open_snapshot = stub_home.join("open.json");
        let queued_snapshot = stub_home.join("queued.json");
        let merged_snapshot = stub_home.join("merged.json");
        let enqueue_response = stub_home.join("enqueue.json");
        let merge_response = stub_home.join("merge.json");
        let merge_commit = stub_home.join("merge-commit");
        std::fs::write(&merge_commit, "pr-merge-commit\n").unwrap();

        let pending_snapshot = |state: &str, queue_head: Option<&str>, merge_oid: Option<&str>| {
            serde_json::json!({
                "data": { "repository": {
                    "id": ORIGIN_REPOSITORY_ID,
                    "pullRequest": {
                        "id": "PR_node",
                        "state": state,
                        "headRefOid": reviewed_head,
                        "baseRefName": "main",
                        "baseRefOid": reviewed_base,
                        "headRepository": { "id": ORIGIN_REPOSITORY_ID },
                        "mergeCommit": merge_oid.map(|oid| serde_json::json!({ "oid": oid })),
                        "autoMergeRequest": null,
                        "mergeQueue": merge_queue_available.then(|| serde_json::json!({
                            "id": "MQ_node",
                        })),
                        "mergeQueueEntry": queue_head.map(|oid| serde_json::json!({
                            "id": "MQE_node",
                            "headCommit": { "oid": oid },
                        })),
                    },
                }},
            })
        };
        for (path, value) in [
            (&open_snapshot, pending_snapshot("OPEN", None, None)),
            (
                &queued_snapshot,
                pending_snapshot("OPEN", Some(reviewed_head), None),
            ),
            (
                &merged_snapshot,
                pending_snapshot("MERGED", None, Some("merge-commit")),
            ),
            (
                &enqueue_response,
                serde_json::json!({
                    "data": { "enqueuePullRequest": { "mergeQueueEntry": {
                        "id": "MQE_node",
                        "headCommit": { "oid": reviewed_head },
                    }}},
                }),
            ),
            (
                &merge_response,
                serde_json::json!({
                    "data": { "mergePullRequest": { "pullRequest": {
                        "id": "PR_node",
                        "state": "MERGED",
                        "headRefOid": reviewed_head,
                        "baseRefName": "main",
                        "baseRefOid": reviewed_base,
                        "headRepository": { "id": ORIGIN_REPOSITORY_ID },
                        "mergeCommit": { "oid": "merge-commit" },
                    }}},
                }),
            ),
        ] {
            std::fs::write(path, serde_json::to_vec(&value).unwrap()).unwrap();
        }

        let q = shelbi_agent::shell_escape;
        let script = format!(
            r#"#!/bin/sh
{json_guard}
case "$1 $2" in
  "repo view")
    printf '%s\n' "$*" >> {log}
    printf '%s\n' {origin_repository_id} {origin_repository_name} {origin_repository_url}
    ;;
  "pr view")
    printf '%s\n' "$*" >> {log}
    case "$*" in
      *mergeCommit*)
        cat {merge_commit}
        ;;
      *"--json title"*)
        cat {pr_title}
        ;;
      *headRefName*)
        printf '%s\n' {task_branch}
        ;;
      *)
        printf 'unexpected gh pr view invocation: %s\n' "$*" >&2
        exit 64
        ;;
    esac
    ;;
  "pr merge")
    printf '%s\n' "$*" >> {log}
    : > {merged_marker}
    ;;
  "api graphql")
    operation=unknown
    fields=
    for arg in "$@"; do
      case "$arg" in
        query=*ShelbiPendingMerge*) operation=pending ;;
        query=*ShelbiEnqueuePinnedMerge*)
          case "$arg" in
            *enqueuePullRequest*expectedHeadOid*) operation=enqueue ;;
            *) operation=invalid-enqueue ;;
          esac
          ;;
        query=*ShelbiMergePinnedPullRequest*)
          case "$arg" in
            *mergePullRequest*expectedHeadOid*mergeMethod*) operation=merge ;;
            *) operation=invalid-merge ;;
          esac
          ;;
        query=*ShelbiCancelPendingMerge*) operation=cancel ;;
        query=*ShelbiPrIdentity*) operation=pr-identity ;;
        *enablePullRequestAutoMerge*) operation=enable-auto ;;
        id=*|head=*|method=*) fields="$fields $arg" ;;
        number=*) number_field=" $arg" ;;
      esac
    done
    if [ "$operation" = pr-identity ]; then fields="$number_field"; fi
    printf 'api graphql op=%s%s\n' "$operation" "$fields" >> {log}
    case "$operation" in
      pr-identity)
        printf '%s\n' {reviewed_head} {task_branch} "$(cat {pr_base})" {reviewed_base} {origin_repository_id} {origin_repository_name}
        ;;
      pending)
        if [ -f {merged_marker} ]; then
          cat {merged_snapshot}
        elif [ -f {queued_marker} ]; then
          cat {queued_snapshot}
        else
          cat {open_snapshot}
        fi
        printf '\n'
        ;;
      enqueue)
        : > {queued_marker}
        cat {enqueue_response}
        printf '\n'
        ;;
      merge)
        : > {merged_marker}
        cat {merge_response}
        printf '\n'
        ;;
      *)
        printf 'unexpected gh graphql operation: %s\n' "$operation" >&2
        exit 64
        ;;
    esac
    ;;
  "api --hostname")
    printf '%s\n' "$*" >> {log}
    case "$*" in
      *rules/branches/*) cat {rules} ;;
      */protection*)
        if [ -f {protected} ]; then printf '{{}}\n'; else printf 'gh: Not Found (HTTP 404)\n' >&2; exit 1; fi
        ;;
      *) printf 'unexpected gh api invocation: %s\n' "$*" >&2; exit 64 ;;
    esac
    ;;
  *)
    printf '%s\n' "$*" >> {log}
    printf 'unexpected gh invocation: %s\n' "$*" >&2
    exit 64
    ;;
esac
"#,
            json_guard = gh_json_field_guard(),
            log = q(&log_file.to_string_lossy()),
            pr_base = q(&pr_base.to_string_lossy()),
            pr_title = q(&pr_title.to_string_lossy()),
            rules = q(&rules.to_string_lossy()),
            protected = q(&protected.to_string_lossy()),
            queued_marker = q(&queued_marker.to_string_lossy()),
            merged_marker = q(&merged_marker.to_string_lossy()),
            open_snapshot = q(&open_snapshot.to_string_lossy()),
            queued_snapshot = q(&queued_snapshot.to_string_lossy()),
            merged_snapshot = q(&merged_snapshot.to_string_lossy()),
            enqueue_response = q(&enqueue_response.to_string_lossy()),
            merge_response = q(&merge_response.to_string_lossy()),
            merge_commit = q(&merge_commit.to_string_lossy()),
            reviewed_head = q(reviewed_head),
            reviewed_base = q(reviewed_base),
            task_branch = q(TASK_BRANCH),
            origin_repository_id = q(ORIGIN_REPOSITORY_ID),
            origin_repository_name = q(ORIGIN_REPOSITORY_NAME),
            origin_repository_url = q("https://github.com/example/repo"),
        );
        let gh = bin.join("gh");
        shelbi_state::test_support::write_executable(&gh, script);
        std::fs::write(
            stub_home.join(".profile"),
            format!("export PATH=\"{}:$PATH\"\n", crate::test_lock::sh_path(&bin)),
        )
        .unwrap();
        (log_file, pr_base)
    }

    fn override_gh_pr_base(stub_home: &Path, base: &str) {
        std::fs::write(stub_home.join("base-override"), format!("{base}\n")).unwrap();
    }

    fn override_gh_pr_base_oid(stub_home: &Path, base_oid: &str) {
        std::fs::write(
            stub_home.join("base-oid-override"),
            format!("{base_oid}\n"),
        )
        .unwrap();
    }

    fn override_gh_pr_repository(stub_home: &Path, id: &str, name: &str) {
        std::fs::write(stub_home.join("repository-id-override"), format!("{id}\n")).unwrap();
        std::fs::write(
            stub_home.join("repository-name-override"),
            format!("{name}\n"),
        )
        .unwrap();
    }

    fn override_gh_repository_url(stub_home: &Path, url: &str) {
        std::fs::write(
            stub_home.join("repository-url-override"),
            format!("{url}\n"),
        )
        .unwrap();
    }

    /// Install a `gh` stub for CI provenance tests. The first PR-head read
    /// returns `first_head` through `stable_head_reads`; every later read
    /// returns `later_head`. Optional pending and no-required-check states let
    /// regressions exercise both watch modes without sleeping.
    fn install_ci_watch_stub(
        stub_home: &Path,
        first_head: &str,
        later_head: &str,
        stable_head_reads: usize,
        pending_once: bool,
        no_required_checks: bool,
    ) -> PathBuf {
        let bin = stub_home.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let head_reads = stub_home.join("head-reads");
        let pending = stub_home.join("pending-once");
        let empty_rollup = stub_home.join("empty-rollup");
        let paginated_rollup = stub_home.join("paginated-rollup");
        let log_file = stub_home.join("gh.log");
        let first_pass = stub_home.join("first-pass.json");
        let first_pending = stub_home.join("first-pending.json");
        let first_empty = stub_home.join("first-empty.json");
        let later_pass = stub_home.join("later-pass.json");
        let later_pending = stub_home.join("later-pending.json");
        let later_empty = stub_home.join("later-empty.json");
        let paginated_snapshot = stub_home.join("paginated.json");
        if pending_once {
            std::fs::write(&pending, "pending\n").unwrap();
        }

        let snapshot = |head: &str, pending: bool, empty: bool| {
            let rollup = if empty {
                serde_json::Value::Null
            } else {
                let (status, conclusion) = if pending {
                    ("IN_PROGRESS", serde_json::Value::Null)
                } else {
                    ("COMPLETED", serde_json::json!("SUCCESS"))
                };
                serde_json::json!({
                    "contexts": {
                        "totalCount": 1,
                        "pageInfo": { "hasNextPage": false },
                        "nodes": [{
                            "__typename": "CheckRun",
                            "name": "build",
                            "status": status,
                            "conclusion": conclusion,
                            "detailsUrl": "https://example/build",
                            "isRequired": !no_required_checks,
                        }],
                    },
                })
            };
            serde_json::json!({
                "data": { "repository": {
                    "id": ORIGIN_REPOSITORY_ID,
                    "pullRequest": {
                    "state": "OPEN",
                    "baseRefName": "main",
                    "baseRefOid": CI_BASE_SHA,
                    "headRefOid": head,
                        "headRepository": { "id": ORIGIN_REPOSITORY_ID },
                        "mergeStateStatus": if pending { "BLOCKED" } else { "CLEAN" },
                        "commits": { "nodes": [{ "commit": {
                            "oid": head,
                            "statusCheckRollup": rollup,
                        }}]},
                    },
                }},
            })
        };
        for (path, head, is_pending, is_empty) in [
            (&first_pass, first_head, false, false),
            (&first_pending, first_head, true, false),
            (&first_empty, first_head, false, true),
            (&later_pass, later_head, false, false),
            (&later_pending, later_head, true, false),
            (&later_empty, later_head, false, true),
        ] {
            std::fs::write(path, serde_json::to_vec(&snapshot(head, is_pending, is_empty)).unwrap())
                .unwrap();
        }
        let mut paginated = snapshot(first_head, false, false);
        *paginated
            .pointer_mut("/data/repository/pullRequest/commits/nodes/0/commit/statusCheckRollup/contexts/totalCount")
            .unwrap() = serde_json::json!(101);
        *paginated
            .pointer_mut("/data/repository/pullRequest/commits/nodes/0/commit/statusCheckRollup/contexts/pageInfo/hasNextPage")
            .unwrap() = serde_json::json!(true);
        std::fs::write(
            &paginated_snapshot,
            serde_json::to_vec(&paginated).unwrap(),
        )
        .unwrap();

        let q = shelbi_agent::shell_escape;
        let script = format!(
            r#"#!/bin/sh
case "$1 $2" in
  "api graphql") printf 'api graphql --hostname %s\n' "$4" >> {log} ;;
  *) printf '%s\n' "$*" >> {log} ;;
esac
case "$1 $2" in
  "repo view")
    printf '%s\n' {origin_repository_id} {origin_repository_name} {origin_repository_url}
    ;;
  "api graphql")
    reads=0
    if [ -f {head_reads} ]; then reads=$(cat {head_reads}); fi
    reads=$((reads + 1))
    printf '%s\n' "$reads" > {head_reads}
    if [ "$reads" -le {stable_head_reads} ]; then
      pass={first_pass}
      pending_snapshot={first_pending}
      empty={first_empty}
    else
      pass={later_pass}
      pending_snapshot={later_pending}
      empty={later_empty}
    fi
    if [ -f {paginated_rollup} ]; then
      cat {paginated_snapshot}
      printf '\n'
    elif [ -f {empty_rollup} ]; then
      cat "$empty"
      printf '\n'
    elif [ -f {pending} ]; then
      rm {pending}
      cat "$pending_snapshot"
      printf '\n'
    else
      cat "$pass"
      printf '\n'
    fi
    ;;
  *)
    printf 'unexpected gh invocation: %s\n' "$*" >&2
    exit 64
    ;;
esac
"#,
            log = q(&log_file.to_string_lossy()),
            head_reads = q(&head_reads.to_string_lossy()),
            pending = q(&pending.to_string_lossy()),
            empty_rollup = q(&empty_rollup.to_string_lossy()),
            paginated_rollup = q(&paginated_rollup.to_string_lossy()),
            paginated_snapshot = q(&paginated_snapshot.to_string_lossy()),
            first_pass = q(&first_pass.to_string_lossy()),
            first_pending = q(&first_pending.to_string_lossy()),
            first_empty = q(&first_empty.to_string_lossy()),
            later_pass = q(&later_pass.to_string_lossy()),
            later_pending = q(&later_pending.to_string_lossy()),
            later_empty = q(&later_empty.to_string_lossy()),
            stable_head_reads = stable_head_reads,
            origin_repository_id = q(ORIGIN_REPOSITORY_ID),
            origin_repository_name = q(ORIGIN_REPOSITORY_NAME),
            origin_repository_url = q("https://github.com/example/repo"),
        );
        let gh = bin.join("gh");
        shelbi_state::test_support::write_executable(&gh, script);
        std::fs::write(
            stub_home.join(".profile"),
            format!("export PATH=\"{}:$PATH\"\n", crate::test_lock::sh_path(&bin)),
        )
        .unwrap();
        log_file
    }

    fn set_ci_watch_empty_rollup(stub_home: &Path) {
        std::fs::write(stub_home.join("empty-rollup"), "empty\n").unwrap();
    }

    fn set_ci_watch_paginated_rollup(stub_home: &Path) {
        std::fs::write(stub_home.join("paginated-rollup"), "paginated\n").unwrap();
    }

    /// A same-name, same-URL optional pass must not substitute for a pending
    /// required context in the atomic reviewed-head snapshot.
    fn install_ci_watch_aba_stub(stub_home: &Path, reviewed_head: &str) -> PathBuf {
        let bin = stub_home.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let log_file = stub_home.join("gh.log");
        let snapshot_file = stub_home.join("snapshot.json");
        let snapshot = serde_json::json!({
            "data": { "repository": {
                "id": ORIGIN_REPOSITORY_ID,
                "pullRequest": {
                    "state": "OPEN",
                    "baseRefName": "main",
                    "baseRefOid": CI_BASE_SHA,
                    "headRefOid": reviewed_head,
                    "headRepository": { "id": ORIGIN_REPOSITORY_ID },
                    "mergeStateStatus": "BLOCKED",
                    "commits": { "nodes": [{ "commit": {
                        "oid": reviewed_head,
                        "statusCheckRollup": { "contexts": {
                            "totalCount": 2,
                            "pageInfo": { "hasNextPage": false },
                            "nodes": [
                                {
                                    "__typename": "CheckRun",
                                    "name": "build",
                                    "status": "IN_PROGRESS",
                                    "conclusion": null,
                                    "detailsUrl": "https://example/build",
                                    "isRequired": true,
                                },
                                {
                                    "__typename": "CheckRun",
                                    "name": "build",
                                    "status": "COMPLETED",
                                    "conclusion": "SUCCESS",
                                    "detailsUrl": "https://example/build",
                                    "isRequired": false,
                                },
                            ],
                        }},
                    }}]},
                },
            }},
        });
        std::fs::write(&snapshot_file, serde_json::to_vec(&snapshot).unwrap()).unwrap();
        let q = shelbi_agent::shell_escape;
        let script = format!(
            r#"#!/bin/sh
case "$1 $2" in
  "api graphql") printf 'api graphql --hostname %s\n' "$4" >> {log} ;;
  *) printf '%s\n' "$*" >> {log} ;;
esac
case "$1 $2" in
  "repo view")
    printf '%s\n' {origin_repository_id} {origin_repository_name} {origin_repository_url}
    ;;
  "api graphql")
    cat {snapshot}
    printf '\n'
    ;;
  *)
    printf 'unexpected gh invocation: %s\n' "$*" >&2
    exit 64
    ;;
esac
"#,
            log = q(&log_file.to_string_lossy()),
            snapshot = q(&snapshot_file.to_string_lossy()),
            origin_repository_id = q(ORIGIN_REPOSITORY_ID),
            origin_repository_name = q(ORIGIN_REPOSITORY_NAME),
            origin_repository_url = q("https://github.com/example/repo"),
        );
        let gh = bin.join("gh");
        shelbi_state::test_support::write_executable(&gh, script);
        std::fs::write(
            stub_home.join(".profile"),
            format!("export PATH=\"{}:$PATH\"\n", crate::test_lock::sh_path(&bin)),
        )
        .unwrap();
        log_file
    }

    fn advance_local_head(worktree: &Path) -> String {
        std::fs::write(worktree.join("reviewed.txt"), "reviewed local head\n").unwrap();
        run_git(worktree, &["add", "reviewed.txt"]);
        run_git(worktree, &["commit", "-q", "-m", "reviewed local head"]);
        task_branch_head(worktree)
    }

    /// Model the real lifecycle after handoff: the poller detaches the
    /// finished worktree, then a later dispatch reattaches that same slot to a
    /// different task. The old task branch ref survives in the repository.
    fn reattach_workspace_to_replacement_task(worktree: &Path) -> String {
        let detached = crate::workspace::detach_workspace_worktree(&Host::Local, worktree);
        assert!(
            matches!(detached, crate::workspace::DetachOutcome::Detached { .. }),
            "handoff detachment failed: {detached:?}"
        );
        run_git(
            worktree,
            &["checkout", "-q", "-b", REPLACEMENT_BRANCH, "main"],
        );
        std::fs::write(worktree.join("replacement.txt"), "replacement task\n").unwrap();
        run_git(worktree, &["add", "replacement.txt"]);
        run_git(worktree, &["commit", "-q", "-m", "replacement task work"]);
        local_head(worktree)
    }

    fn advance_origin_main_with_base_fix(base: &Path, origin: &Path) {
        let bump = base.join("advance-main-for-probe");
        run_git(
            base,
            &[
                "clone",
                "-q",
                origin.to_str().unwrap(),
                bump.to_str().unwrap(),
            ],
        );
        run_git(&bump, &["config", "user.email", "test@example.com"]);
        run_git(&bump, &["config", "user.name", "Test"]);
        std::fs::write(bump.join("base-fix.txt"), "new default content\n").unwrap();
        run_git(&bump, &["add", "base-fix.txt"]);
        run_git(&bump, &["commit", "-q", "-m", "advance main"]);
        run_git(&bump, &["push", "-q", "origin", "main"]);
    }

    /// Advance origin/main past the task branch's base *and* land the task
    /// branch's own content under a different squash SHA. The task commit adds
    /// `task.txt` with `initial task work\n` (see `setup_repo`); re-adding a
    /// new `task.txt` with identical bytes produces a patch-id-equivalent
    /// commit, modelling a GitHub squash-merge. A follow-up commit pushes the
    /// branch further behind so the stale-base signature is unambiguous.
    fn squash_merge_task_content_into_origin_main(base: &Path, origin: &Path) {
        let bump = base.join("advance-main-already-merged");
        run_git(
            base,
            &["clone", "-q", origin.to_str().unwrap(), bump.to_str().unwrap()],
        );
        run_git(&bump, &["config", "user.email", "test@example.com"]);
        run_git(&bump, &["config", "user.name", "Test"]);
        std::fs::write(bump.join("task.txt"), "initial task work\n").unwrap();
        run_git(&bump, &["add", "task.txt"]);
        run_git(&bump, &["commit", "-q", "-m", "squash-merge task content (#123)"]);
        std::fs::write(bump.join("later.txt"), "later unrelated work\n").unwrap();
        run_git(&bump, &["add", "later.txt"]);
        run_git(&bump, &["commit", "-q", "-m", "later unrelated work"]);
        run_git(&bump, &["push", "-q", "origin", "main"]);
    }

    /// Push an unrelated commit onto the remote task branch, modelling a
    /// genuine concurrent push by an actor outside the Zen flow (a commit the
    /// probe never saw). Returns the new remote tip. Used to prove pr-create
    /// still fails closed on an unknown remote head even when the probe rebased
    /// and recorded a valid pre-rebase (`published_head_sha`) tip.
    fn push_unrelated_remote_task_head(base: &Path, origin: &Path) -> String {
        let bump = base.join("concurrent-task-push");
        run_git(
            base,
            &["clone", "-q", origin.to_str().unwrap(), bump.to_str().unwrap()],
        );
        run_git(&bump, &["config", "user.email", "test@example.com"]);
        run_git(&bump, &["config", "user.name", "Test"]);
        run_git(&bump, &["checkout", "-q", TASK_BRANCH]);
        std::fs::write(bump.join("stranger.txt"), "concurrent unrelated push\n").unwrap();
        run_git(&bump, &["add", "stranger.txt"]);
        run_git(&bump, &["commit", "-q", "-m", "concurrent unrelated push"]);
        run_git(&bump, &["push", "-q", "--force", "origin", TASK_BRANCH]);
        git_stdout(&bump, &["rev-parse", "HEAD"])
    }

    /// Rewrite the reviewed task tip so the local and remote branches become
    /// siblings. A normal push must reject this rather than overwrite the
    /// stale remote PR branch.
    fn rewrite_local_task_head(worktree: &Path) -> String {
        std::fs::write(worktree.join("task.txt"), "rewritten reviewed work\n").unwrap();
        run_git(worktree, &["add", "task.txt"]);
        run_git(worktree, &["commit", "-q", "--amend", "--no-edit"]);
        task_branch_head(worktree)
    }

    /// Which record is left to vouch for the integration commit `pr-create`
    /// pushed when the bounced task hands off again.
    #[derive(Clone, Copy, Debug)]
    enum BounceProvenance {
        /// Everything `pr-create` writes: the sidecar and the `events.log` line.
        AsRecorded,
        /// Only `events.log` (the task bounced to another workspace, or the
        /// sidecar is gone).
        EventsLogOnly,
        /// Only the Zen flow record (a commit published before `pr-create`
        /// recorded its push).
        FlowRecordOnly,
        /// Everything `pr-create` writes, plus a flow record that went green:
        /// the whole pinned flow ran on the first version of the branch before
        /// the review bounced it (`app-icon`, PR #14).
        GreenFlow,
    }

    /// What `pr-create` publishes for a reviewed head that sits right on the
    /// base: the head itself is already a squash of itself onto the base.
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Integration {
        /// A commit of its own (the usual case: a later commit time, another
        /// identity, or a base that moved), so the fix can't fast-forward it.
        Distinct,
        /// Byte-identical to the reviewed head: same tree, parent, message,
        /// identity and second. The probe can build exactly this when it runs
        /// in the second the worker committed, and the fix then fast-forwards.
        SameAsHead,
    }

    /// The fixture's squash of `head_sha` onto origin's `main`, committed an
    /// hour after the head. The head sits right on `main` with the same tree,
    /// parent, message and identity, so a squash made in the same second (a
    /// fast Linux runner, or pinned `GIT_COMMITTER_DATE`/`GIT_AUTHOR_DATE`) is
    /// the head itself (unsigned, as on CI), and the fix would fast-forward
    /// instead of exercising the force path.
    fn distinct_integration(worktree: &Path, head_sha: &str, base_sha: &str) -> String {
        let tree = git_stdout(worktree, &["rev-parse", &format!("{head_sha}^{{tree}}")]);
        let message = git_stdout(worktree, &["show", "-s", "--format=%B", head_sha]);
        let committed: i64 = git_stdout(worktree, &["show", "-s", "--format=%ct", head_sha])
            .parse()
            .unwrap();
        let later = format!("{} +0000", committed + 3600);
        let out = Command::new("git")
            .current_dir(worktree)
            .env("GIT_AUTHOR_DATE", &later)
            .env("GIT_COMMITTER_DATE", &later)
            .args(["commit-tree", &tree, "-p", base_sha, "-m", &message])
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        let integration = String::from_utf8_lossy(&out.stdout).trim().to_string();
        assert_ne!(integration, head_sha, "the integration commit must be its own commit");
        integration
    }

    /// Probe → pr-create → bounce → worker commit → handoff, through the real
    /// `pr_create_impl` and the real poller handoff tick (the
    /// `wiki-to-docs-rename` / `doc-editor-tables` incidents). With
    /// [`Integration::Distinct`], `pr-create` leaves origin on a squash of the
    /// reviewed head onto the base that isn't the head, so the worker's fix on
    /// that head is never a fast-forward of it. With `foreign` a commit nobody
    /// recorded lands on top of the integration commit before the handoff.
    /// Returns (task column after the handoff, origin tip, local fix tip,
    /// foreign tip, `events.log`, whether a Zen flow record outlived the
    /// handoff).
    fn bounce_after_pr_create(
        provenance: BounceProvenance,
        integration: Integration,
        foreign: bool,
    ) -> (Column, String, String, Option<String>, String, bool) {
        let (base, origin, worktree) = setup_repo(true);
        let reviewed_head = task_branch_head(&worktree);
        // The first handoff detached the finished worktree.
        run_git(&worktree, &["checkout", "-q", "--detach"]);

        let stub = tempfile::tempdir().unwrap();
        install_gh_stub(stub.path(), &origin, None, None);
        let mut identity = pr_identity(&worktree, &origin, &reviewed_head);
        identity.integration_sha = match integration {
            Integration::Distinct => {
                distinct_integration(&worktree, &reviewed_head, &identity.base_sha)
            }
            Integration::SameAsHead => reviewed_head.clone(),
        };
        let _env = EnvGuard::install(stub.path());
        let project = project(base.path());
        pr_create_impl(
            &project,
            PROJECT_NAME,
            &task(),
            "body",
            &identity,
            fast_head_retry(),
        )
        .unwrap();
        assert_eq!(remote_head(&origin), identity.integration_sha);

        let log_path = shelbi_state::events_log_path().unwrap();
        let sidecar = crate::workspace::pushed_tip_marker_in(&worktree);
        let save_flow = |phase| {
            shelbi_state::zen_flow::save(
                PROJECT_NAME,
                &shelbi_state::zen_flow::ZenFlowRecord {
                    task_id: task().id,
                    repository: identity.repository.clone(),
                    repository_id: identity.repository_id.clone(),
                    base_branch: identity.base_branch.clone(),
                    base_sha: identity.base_sha.clone(),
                    integration_sha: Some(identity.integration_sha.clone()),
                    integration_tree: None,
                    head_sha: identity.head_sha.clone(),
                    published_head_sha: identity.head_sha.clone(),
                    phase,
                },
            )
            .unwrap();
        };
        match provenance {
            BounceProvenance::AsRecorded => {}
            BounceProvenance::EventsLogOnly => std::fs::remove_file(&sidecar).unwrap(),
            BounceProvenance::FlowRecordOnly => {
                std::fs::remove_file(&sidecar).unwrap();
                std::fs::write(&log_path, "").unwrap();
                save_flow(shelbi_state::zen_flow::ZenFlowPhase::Published { pr: 42 });
            }
            BounceProvenance::GreenFlow => {
                save_flow(shelbi_state::zen_flow::ZenFlowPhase::CiGreen { pr: 42 });
            }
        }

        // The review bounces the task; the worker fixes it on its branch.
        // Seeded through the project's store, the seam production uses.
        let bounced = task();
        let store = shelbi_state::issue_store_for_project(&project).unwrap();
        let mut spec = shelbi_state::NewIssue::new(
            bounced.id.clone(),
            bounced.title.clone(),
            Column::in_progress(),
            "body",
        );
        spec.branch = bounced.branch.clone();
        store.add(spec).unwrap();
        store
            .set_fields(
                &bounced.id,
                shelbi_state::IssueFields {
                    assigned_to: Some(bounced.assigned_to.clone()),
                    ..Default::default()
                },
            )
            .unwrap();
        run_git(&worktree, &["checkout", "-q", TASK_BRANCH]);
        std::fs::write(worktree.join("fix.txt"), "review fix\n").unwrap();
        run_git(&worktree, &["add", "fix.txt"]);
        run_git(&worktree, &["commit", "-q", "-m", "review fix"]);
        let fix = task_branch_head(&worktree);
        let foreign_tip = foreign.then(|| push_unrelated_remote_task_head(base.path(), &origin));

        let marker =
            crate::workspace::workspace_ready_marker(&project.machines[0], &project.workspaces[0]);
        std::fs::create_dir_all(marker.parent().unwrap()).unwrap();
        std::fs::write(&marker, format!("{}\n", bounced.id)).unwrap();
        crate::poller::maybe_apply_ready_handoff(
            &project,
            &project.workspaces[0],
            &project.machines[0],
            &Host::Local,
            &crate::session_backend::SessionTarget::slot("s", "w"),
        );

        let column = store.get(&bounced.id).unwrap().unwrap().task.column;
        let log = std::fs::read_to_string(&log_path).unwrap_or_default();
        let flow_left = shelbi_state::zen_flow::load(PROJECT_NAME, &bounced.id)
            .unwrap()
            .is_some();
        (column, remote_head(&origin), fix, foreign_tip, log, flow_left)
    }

    fn assert_bounce_hands_off(provenance: BounceProvenance) {
        let _lock = crate::test_lock::acquire();
        let (column, origin_tip, fix, _, log, flow_left) =
            bounce_after_pr_create(provenance, Integration::Distinct, false);
        assert_eq!(column, Column::review(), "{provenance:?}: the fix must hand off; log: {log}");
        assert_eq!(origin_tip, fix, "{provenance:?}: origin must carry the worker's fix");
        assert!(
            log.lines()
                .any(|l| l.contains(" push task=reviewed-head ") && l.contains(" status=force-pushed ")),
            "{provenance:?}: the fix replaces the integration commit with a leased force; log: {log}"
        );
        assert!(!log.contains(" status=blocked "), "{provenance:?}: nothing may block; log: {log}");
        assert!(
            !log.contains(" kind=clarification "),
            "{provenance:?}: no push-blocked question; log: {log}"
        );
        assert!(
            !flow_left,
            "{provenance:?}: the new handoff ends the earlier version's Zen flow"
        );
    }

    #[test]
    fn bounce_after_pr_create_pushes_the_fix_over_the_recorded_integration() {
        assert_bounce_hands_off(BounceProvenance::AsRecorded);
    }

    #[test]
    fn bounce_after_pr_create_trusts_the_events_log_without_a_sidecar() {
        assert_bounce_hands_off(BounceProvenance::EventsLogOnly);
    }

    #[test]
    fn bounce_after_pr_create_trusts_the_published_flow_record() {
        assert_bounce_hands_off(BounceProvenance::FlowRecordOnly);
    }

    #[test]
    fn bounce_after_green_ci_drops_the_stale_pin_at_the_next_handoff() {
        // `app-icon`: the pinned flow went green on the first version, the
        // review bounced it, and the fix moved the PR's head. A pin left in
        // place made the human's Accept refuse a head the hub's CI poller had
        // already reported green ("head moved after CI went green").
        assert_bounce_hands_off(BounceProvenance::GreenFlow);
    }

    #[test]
    fn bounce_after_pr_create_fast_forwards_when_the_integration_is_the_head() {
        let _lock = crate::test_lock::acquire();
        let (column, origin_tip, fix, _, log, _) =
            bounce_after_pr_create(BounceProvenance::AsRecorded, Integration::SameAsHead, false);
        assert_eq!(column, Column::review(), "the fix must hand off; log: {log}");
        assert_eq!(origin_tip, fix, "origin must carry the worker's fix");
        assert!(
            log.lines()
                .any(|l| l.contains(" push task=reviewed-head ") && l.contains(" status=pushed ")),
            "the fix fast-forwards the integration commit it descends from; log: {log}"
        );
        assert!(!log.contains(" status=force-pushed "), "nothing to force over; log: {log}");
        assert!(!log.contains(" status=blocked "), "nothing may block; log: {log}");
    }

    #[test]
    fn pr_create_records_its_integration_push() {
        let _lock = crate::test_lock::acquire();
        let (base, origin, worktree) = setup_repo(true);
        let reviewed_head = task_branch_head(&worktree);
        let stub = tempfile::tempdir().unwrap();
        install_gh_stub(stub.path(), &origin, None, None);
        let identity = pr_identity(&worktree, &origin, &reviewed_head);
        let _env = EnvGuard::install(stub.path());
        pr_create_impl(
            &project(base.path()),
            PROJECT_NAME,
            &task(),
            "body",
            &identity,
            fast_head_retry(),
        )
        .unwrap();

        let sidecar =
            std::fs::read_to_string(crate::workspace::pushed_tip_marker_in(&worktree)).unwrap();
        assert_eq!(sidecar.trim(), format!("{TASK_BRANCH} {}", identity.integration_sha));
        let short = shelbi_state::last_pushed_tip_from_events(TASK_BRANCH)
            .unwrap()
            .expect("events.log records the push");
        assert!(identity.integration_sha.starts_with(&short), "{short}");
    }

    #[test]
    fn bounce_after_pr_create_still_refuses_a_foreign_commit() {
        let _lock = crate::test_lock::acquire();
        let (column, origin_tip, fix, foreign, log, _) =
            bounce_after_pr_create(BounceProvenance::AsRecorded, Integration::Distinct, true);
        let foreign = foreign.unwrap();
        assert_eq!(column, Column::in_progress(), "a foreign commit must block the handoff");
        assert_eq!(origin_tip, foreign, "the foreign commit must survive");
        assert_ne!(origin_tip, fix);
        assert!(
            log.lines().any(|l| l.contains(" status=blocked ")
                && l.contains(&format!("origin_tip_{}_not_pushed_by_shelbi", &foreign[..7]))),
            "log: {log}"
        );
    }

    /// The stubs model gh 2.46.0, which has no `baseRefOid` on `pr view`:
    /// asking for it must fail the way real gh does, so the existing-PR
    /// tests below cannot pass on a field older gh rejects.
    #[test]
    fn gh_stub_rejects_pr_view_json_fields_old_gh_lacks() {
        let (_base, origin, _worktree) = setup_repo(true);
        let stub = tempfile::tempdir().unwrap();
        install_gh_stub(stub.path(), &origin, Some(379), None);
        let gh = stub.path().join("bin").join("gh");

        let rejected = Command::new(&gh)
            .args([
                "pr",
                "view",
                "379",
                "--json",
                "headRefOid,headRefName,baseRefName,baseRefOid,headRepository",
            ])
            .output()
            .unwrap();
        assert_eq!(rejected.status.code(), Some(1));
        assert_eq!(
            String::from_utf8_lossy(&rejected.stderr),
            "Unknown JSON field: \"baseRefOid\"\n"
        );

        let listed = Command::new(&gh)
            .args(["pr", "list", "--json", "number", "--jq", ".[].number"])
            .output()
            .unwrap();
        assert!(listed.status.success(), "{listed:?}");
        assert_eq!(String::from_utf8_lossy(&listed.stdout), "379\n");
    }

    /// An already-open PR (e.g. one a workflow's `open_pr` action opened at
    /// handoff) is reused: its identity, base commit included, is read in a
    /// form gh 2.46.0 supports, and pr-create reports its number.
    #[test]
    fn stale_open_pr_is_updated_and_verified_before_reuse() {
        let _lock = crate::test_lock::acquire();
        let (base, origin, worktree) = setup_repo(true);
        let stale_head = remote_head(&origin);
        let reviewed_head = advance_local_head(&worktree);
        assert_ne!(stale_head, reviewed_head);

        let stub = tempfile::tempdir().unwrap();
        let log = install_gh_stub(stub.path(), &origin, Some(379), None);
        let identity = pr_identity(&worktree, &origin, &reviewed_head);
        let result = {
            let _env = EnvGuard::install(stub.path());
            pr_create_at_head(
                &project(base.path()),
                PROJECT_NAME,
                &task(),
                "body",
                &identity,
            )
        };

        assert_eq!(result.unwrap(), 379);
        assert_eq!(
            remote_head(&origin),
            identity.integration_sha,
            "PR #379's remote branch must advance to the exact reviewed task ref before reuse"
        );
        let calls = gh_calls(&log);
        assert!(calls.contains("pr list"), "{calls}");
        assert!(
            calls.contains("api graphql --hostname github.com op=pr-identity number=379"),
            "{calls}"
        );
        assert!(!calls.contains("pr create"), "{calls}");
    }

    #[test]
    fn reattached_workspace_reuses_old_tasks_exact_reviewed_branch() {
        let _lock = crate::test_lock::acquire();
        let (base, origin, worktree) = setup_repo(true);
        let reviewed_head = advance_local_head(&worktree);
        // Handoff detaches the finished checkout, then a replacement task is
        // dispatched before either the probe or PR creation runs.
        let replacement_head = reattach_workspace_to_replacement_task(&worktree);
        let project = project(base.path());
        let stub = tempfile::tempdir().unwrap();
        let log = install_gh_stub(stub.path(), &origin, Some(379), None);
        let (report, result) = {
            let _env = EnvGuard::install(stub.path());
            let report = probe(&project, &task(), &format!("refs/heads/{TASK_BRANCH}")).unwrap();
            let identity = report_identity(&report);
            let result = pr_create_at_head(&project, PROJECT_NAME, &task(), "body", &identity);
            (report, result)
        };
        assert_eq!(report.head_sha, reviewed_head);
        assert_ne!(replacement_head, reviewed_head);
        assert_eq!(task_branch_head(&worktree), reviewed_head);

        assert_eq!(result.unwrap(), 379);
        assert_eq!(
            remote_head(&origin),
            report.integration_sha.as_deref().unwrap()
        );
        assert_eq!(task_branch_head(&worktree), reviewed_head);
        assert_eq!(local_head(&worktree), replacement_head);
        assert_eq!(
            git_stdout(&worktree, &["rev-parse", "--abbrev-ref", "HEAD"]),
            REPLACEMENT_BRANCH,
            "PR creation must not disturb the task now occupying the workspace"
        );
        let calls = gh_calls(&log);
        assert!(
            calls.contains(&format!("pr list --repo github.com/example/repo --head {TASK_BRANCH}")),
            "{calls}"
        );
        assert!(
            calls.contains("api graphql --hostname github.com op=pr-identity number=379"),
            "{calls}"
        );
        assert!(!calls.contains("pr create"), "{calls}");
    }

    #[test]
    fn recycled_workspace_probe_rebases_old_task_and_pins_new_pr_to_reported_head() {
        let _lock = crate::test_lock::acquire();
        let (base, origin, worktree) = setup_repo(false);
        let old_task_head = task_branch_head(&worktree);
        run_git(
            &worktree,
            &["update-ref", "refs/heads/review-sibling", &old_task_head],
        );
        run_git(&worktree, &["config", "rebase.updateRefs", "true"]);
        let replacement_head = reattach_workspace_to_replacement_task(&worktree);

        // Model a replacement worker with staged, unstaged, and untracked
        // state. The old task's probe must leave every byte and index entry
        // alone even though the task still names this workspace assignment.
        std::fs::write(worktree.join("replacement.txt"), "staged replacement\n").unwrap();
        run_git(&worktree, &["add", "replacement.txt"]);
        std::fs::write(worktree.join("replacement.txt"), "unstaged replacement\n").unwrap();
        std::fs::write(worktree.join("replacement-untracked.txt"), "untracked\n").unwrap();
        let replacement_branch_before =
            git_stdout(&worktree, &["rev-parse", "--abbrev-ref", "HEAD"]);
        let replacement_status_before = git_stdout(
            &worktree,
            &["status", "--porcelain=v1", "--untracked-files=all"],
        );
        let replacement_index_before = git_stdout(&worktree, &["diff", "--cached", "--binary"]);
        let replacement_diff_before = git_stdout(&worktree, &["diff", "--binary"]);
        let replacement_file_before = std::fs::read(worktree.join("replacement.txt")).unwrap();
        let replacement_untracked_before =
            std::fs::read(worktree.join("replacement-untracked.txt")).unwrap();
        assert!(!worktree.join("task.txt").exists());

        let stale_tracking_main = git_stdout(&worktree, &["rev-parse", "origin/main"]);
        advance_origin_main_with_base_fix(base.path(), &origin);
        // A user's fetch refspec need not update origin/main. The probe must
        // use the exact commit fetched into FETCH_HEAD, not a stale tracking
        // ref left behind by the clone.
        run_git(&worktree, &["config", "--unset-all", "remote.origin.fetch"]);
        run_git(
            &worktree,
            &[
                "config",
                "--add",
                "remote.origin.fetch",
                "+refs/heads/unrelated:refs/remotes/origin/unrelated",
            ],
        );
        let project = project_with_probe_check(base.path());
        let stub = tempfile::tempdir().unwrap();
        let log = install_gh_stub(stub.path(), &origin, None, None);
        let (report, pr) = {
            let _env = EnvGuard::install(stub.path());
            let report = probe_in_workflow(
                &project,
                None,
                &task(),
                TASK_BRANCH,
                RebasePolicy::RebaseOntoDefault,
            )
            .unwrap();
            let identity = report_identity(&report);
            let pr =
                pr_create_at_head(&project, PROJECT_NAME, &task(), "body", &identity).unwrap();
            (report, pr)
        };

        assert_eq!(pr, 42);
        assert_ne!(report.head_sha, old_task_head, "the stale task must rebase");
        assert_eq!(report.head_sha, task_branch_head(&worktree));
        assert_eq!(
            report.integration_sha.as_deref().unwrap(),
            remote_head(&origin)
        );
        assert_eq!(
            git_stdout(&worktree, &["rev-parse", "origin/main"]),
            stale_tracking_main,
            "the regression requires origin/main to remain stale"
        );
        assert_eq!(
            git_stdout(&worktree, &["rev-parse", "refs/heads/review-sibling"]),
            old_task_head,
            "--no-update-refs must override user config until Shelbi CAS-updates the task ref"
        );
        assert!(!report.rebase_conflict.conflicts);
        assert!(!report.merge_conflict.conflicts);
        assert_eq!(
            report.diff_size,
            DiffSize {
                files: 1,
                lines_added: 1,
                lines_removed: 0,
            }
        );
        // Divergence is measured from the *published* pre-rebase head (cut from
        // the old base), so it still sees the one genuine commit ahead and the
        // one commit the base advanced by — and correctly reports it as not
        // already merged.
        assert_eq!(
            report.branch_divergence,
            BranchDivergence {
                ahead: 1,
                behind: 1,
                ahead_already_in_base: 0,
                already_merged: false,
            }
        );
        assert_eq!(report.danger_paths.matched, vec!["task.txt"]);
        assert_eq!(report.local_checks.len(), 1);
        assert_eq!(report.local_checks[0].exit_code, 0);
        assert_eq!(
            report.local_checks[0].output_tail,
            report.integration_sha.as_deref().unwrap()
        );

        assert_eq!(local_head(&worktree), replacement_head);
        assert_eq!(
            git_stdout(&worktree, &["rev-parse", "--abbrev-ref", "HEAD"]),
            replacement_branch_before
        );
        assert_eq!(
            git_stdout(
                &worktree,
                &["status", "--porcelain=v1", "--untracked-files=all"]
            ),
            replacement_status_before
        );
        assert_eq!(
            git_stdout(&worktree, &["diff", "--cached", "--binary"]),
            replacement_index_before
        );
        assert_eq!(
            git_stdout(&worktree, &["diff", "--binary"]),
            replacement_diff_before
        );
        assert_eq!(
            std::fs::read(worktree.join("replacement.txt")).unwrap(),
            replacement_file_before
        );
        assert_eq!(
            std::fs::read(worktree.join("replacement-untracked.txt")).unwrap(),
            replacement_untracked_before
        );
        assert!(!worktree.join("task.txt").exists());
        assert!(!worktree.join("base-fix.txt").exists());

        let worktree_list = git_stdout(&worktree, &["worktree", "list", "--porcelain"]);
        assert_eq!(
            worktree_list
                .lines()
                .filter(|line| line.starts_with("worktree "))
                .count(),
            1,
            "the isolated probe worktree must be removed:\n{worktree_list}"
        );
        let calls = gh_calls(&log);
        assert!(
            calls.contains("pr create --repo github.com/example/repo --head"),
            "{calls}"
        );
        assert!(
            calls.contains("api graphql --hostname github.com op=pr-identity number=42"),
            "{calls}"
        );
    }

    #[test]
    fn probe_flags_a_branch_whose_content_is_already_merged_into_a_moved_base() {
        let _lock = crate::test_lock::acquire();
        let (base, origin, worktree) = setup_repo(false);
        let published_head = task_branch_head(&worktree);
        // Handoff detaches the finished checkout; the task branch ref must not
        // stay checked out or the probe refuses to advance it.
        run_git(&worktree, &["checkout", "-q", "--detach"]);
        // main moves past the branch's base and lands the branch's own content
        // under a fresh squash SHA — the exact stale-base / already-merged case.
        squash_merge_task_content_into_origin_main(base.path(), &origin);

        let project = project(base.path());
        let stub = tempfile::tempdir().unwrap();
        let _log = install_gh_stub(stub.path(), &origin, None, None);
        let report = {
            let _env = EnvGuard::install(stub.path());
            probe_in_workflow(
                &project,
                None,
                &task(),
                TASK_BRANCH,
                RebasePolicy::RebaseOntoDefault,
            )
            .unwrap()
        };

        // Rebasing onto the moved base drops the redundant (already-applied)
        // commit, collapsing the isolated checkout onto the base. The old probe
        // stopped here and reported a clean, empty, conflict-free change.
        assert_eq!(report.head_sha, report.base_sha);
        assert_eq!(report.diff_size, DiffSize::default());
        assert!(!report.merge_conflict.conflicts);
        assert!(!report.rebase_conflict.conflicts);

        // Divergence is measured from the *published* head (still carrying the
        // commit), so it exposes the redundancy the empty diff hid: one commit
        // ahead, that same commit already present in the base by patch-id, and
        // two commits behind the moved base.
        assert_eq!(report.published_head_sha, published_head);
        assert!(
            report.branch_divergence.already_merged,
            "expected already_merged, got {:?}",
            report.branch_divergence
        );
        assert_eq!(report.branch_divergence.ahead, 1);
        assert_eq!(report.branch_divergence.ahead_already_in_base, 1);
        assert_eq!(report.branch_divergence.behind, 2);

        // The stale/redundant signal is actionable: the dry-run gate blocks the
        // merge with an `already-merged` reason instead of waving the tiny diff
        // through.
        let decision = evaluate_probe("t", &report);
        assert_eq!(decision.action, DryRunAction::BlockMerge);
        assert_eq!(decision.detail, "already-merged");
    }

    /// Model a task built on another machine: origin gets its commit from a
    /// separate clone, and `worktree`'s repository never sees it. Returns the
    /// published tip.
    fn publish_branch_built_elsewhere(base: &Path, origin: &Path) -> String {
        let devbox = base.join("devbox");
        run_git(
            base,
            &["clone", "-q", origin.to_str().unwrap(), devbox.to_str().unwrap()],
        );
        run_git(&devbox, &["config", "user.email", "test@example.com"]);
        run_git(&devbox, &["config", "user.name", "Test"]);
        run_git(&devbox, &["checkout", "-q", "-b", TASK_BRANCH]);
        std::fs::write(devbox.join("devbox.txt"), "built on the devbox\n").unwrap();
        run_git(&devbox, &["add", "devbox.txt"]);
        run_git(&devbox, &["commit", "-q", "-m", "devbox work"]);
        run_git(&devbox, &["push", "-q", "origin", &format!("HEAD:refs/heads/{TASK_BRANCH}")]);
        git_stdout(&devbox, &["rev-parse", "HEAD"])
    }

    /// Point the local task ref at `target`, the way dispatch's cut leaves it
    /// on a hub whose slot never built the branch.
    fn point_local_task_ref_at(worktree: &Path, target: &str) {
        run_git(worktree, &["checkout", "-q", "--detach", target]);
        run_git(worktree, &["branch", "-f", TASK_BRANCH, target]);
    }

    fn live_probe_error(base: &Path, origin: &Path) -> String {
        let stub = tempfile::tempdir().unwrap();
        let _log = install_gh_stub(stub.path(), origin, None, None);
        let _env = EnvGuard::install(stub.path());
        let result = probe_in_workflow(
            &project(base),
            None,
            &task(),
            TASK_BRANCH,
            RebasePolicy::RebaseOntoDefault,
        );
        let error = result.expect_err("the probe must not report a clean result").to_string();
        assert_eq!(
            shelbi_state::zen_flow::load(PROJECT_NAME, &task().id).unwrap(),
            None,
            "a refused probe must not start a flow"
        );
        error
    }

    #[test]
    fn reassigned_probe_refuses_a_ref_cut_before_the_branch_was_built_elsewhere() {
        let _lock = crate::test_lock::acquire();
        let (base, origin, worktree) = setup_repo(false);
        let cut_point = git_stdout(&worktree, &["rev-parse", "origin/main"]);
        point_local_task_ref_at(&worktree, &cut_point);
        let tip = publish_branch_built_elsewhere(base.path(), &origin);
        // main moves on, so the rebase takes the stale ref all the way to the
        // new base: the state that reported `head_sha == base_sha`.
        advance_origin_main_with_base_fix(base.path(), &origin);

        let error = live_probe_error(base.path(), &origin);

        assert!(error.contains(&tip), "must name the published tip: {error}");
        assert!(error.contains(TASK_BRANCH), "{error}");
        assert!(error.contains(&format!("git fetch origin +refs/heads/{TASK_BRANCH}")), "{error}");
        assert_eq!(
            git_stdout(&worktree, &["rev-parse", &format!("refs/heads/{TASK_BRANCH}")]),
            cut_point,
            "a refused probe must not advance the local ref"
        );
        assert_eq!(remote_head(&origin), tip, "a refused probe must not touch origin");
    }

    #[test]
    fn reprobe_refuses_a_ref_an_earlier_bad_probe_left_at_the_base() {
        let _lock = crate::test_lock::acquire();
        let (base, origin, worktree) = setup_repo(false);
        let tip = publish_branch_built_elsewhere(base.path(), &origin);
        advance_origin_main_with_base_fix(base.path(), &origin);
        // The bad probe advanced the ref to the new base, which is no ancestor
        // of a tip built on the older one.
        run_git(&worktree, &["fetch", "-q", "origin", "main"]);
        point_local_task_ref_at(&worktree, "FETCH_HEAD");

        let error = live_probe_error(base.path(), &origin);

        assert!(error.contains(&tip), "must name the published tip: {error}");
        assert!(error.contains("adds nothing"), "{error}");
    }

    #[test]
    fn probe_refuses_a_ref_behind_rework_published_from_elsewhere() {
        let _lock = crate::test_lock::acquire();
        // Built here, bounced, reworked on another machine, then reassigned
        // back. The ref carries work, but the integration would drop the rest.
        let (base, origin, worktree) = setup_repo(true);
        run_git(&worktree, &["checkout", "-q", "--detach"]);
        let tip = push_unrelated_remote_task_head(base.path(), &origin);

        let error = live_probe_error(base.path(), &origin);

        assert!(error.contains(&tip), "must name the published tip: {error}");
        assert!(error.contains("behind the published tip"), "{error}");
    }

    #[test]
    fn pr_create_refuses_an_empty_integration_over_a_head_with_changes() {
        let _lock = crate::test_lock::acquire();
        let (base, origin, worktree) = setup_repo(false);
        let main = git_stdout(&worktree, &["rev-parse", "origin/main"]);
        point_local_task_ref_at(&worktree, &main);
        let tip = publish_branch_built_elsewhere(base.path(), &origin);

        // The exact pin the incident's probe handed over: the head is the base,
        // and the published tip is whitelisted as the flow's own prior state.
        let integration = create_squash_integration_commit(&Host::Local, &worktree, &main, &main, "squash", &task())
            .unwrap();
        let mut identity = pinned_identity(&main, &main);
        identity.integration_sha = integration.clone();
        identity.published_head_sha = Some(tip.clone());

        let stub = tempfile::tempdir().unwrap();
        let log = install_gh_stub(stub.path(), &origin, Some(379), None);
        let result = {
            let _env = EnvGuard::install(stub.path());
            pr_create_at_head(&project(base.path()), PROJECT_NAME, &task(), "body", &identity)
        };

        let error = result.expect_err("an empty integration must not replace the head").to_string();
        assert!(error.contains(&integration), "{error}");
        assert!(error.contains(&tip), "{error}");
        assert_eq!(remote_head(&origin), tip, "the PR's head must not move");
        let calls = gh_calls(&log);
        assert!(!calls.contains("pr create"), "{calls}");
        assert!(!calls.contains("pr list"), "the refusal must come before any PR work: {calls}");
    }

    #[test]
    fn current_open_pr_is_verified_and_reused_at_the_probed_head() {
        let _lock = crate::test_lock::acquire();
        let (base, origin, worktree) = setup_repo(true);
        // Finished workspaces are normally detached at handoff. The branch
        // ref and HEAD still name the same commit, so reuse must work without
        // requiring an attached checkout.
        run_git(&worktree, &["checkout", "-q", "--detach"]);
        let reviewed_head = task_branch_head(&worktree);

        let stub = tempfile::tempdir().unwrap();
        let log = install_gh_stub(stub.path(), &origin, Some(21), None);
        let identity = pr_identity(&worktree, &origin, &reviewed_head);
        let result = {
            let _env = EnvGuard::install(stub.path());
            pr_create_at_head(
                &project(base.path()),
                PROJECT_NAME,
                &task(),
                "body",
                &identity,
            )
        };

        assert_eq!(result.unwrap(), 21);
        assert_eq!(remote_head(&origin), identity.integration_sha);
        let calls = gh_calls(&log);
        assert!(
            calls.contains("api graphql --hostname github.com op=pr-identity number=21"),
            "{calls}"
        );
        assert!(!calls.contains("pr create"), "{calls}");
    }

    /// The PR and the commit Zen would push both take the work's name, not that
    /// of the empty commit the branch ends in.
    #[test]
    fn new_pr_and_its_integration_commit_are_named_after_the_work() {
        let _lock = crate::test_lock::acquire();
        let (base, origin, worktree) = setup_repo(false);
        run_git(&worktree, &["commit", "-q", "--allow-empty", "-m", "Run CI again"]);
        let head = task_branch_head(&worktree);
        let mut identity = pr_identity(&worktree, &origin, &head);
        identity.integration_sha = create_squash_integration_commit(
            &Host::Local, &worktree, &identity.base_sha, &head, "squash", &task(),
        )
        .unwrap();

        let stub = tempfile::tempdir().unwrap();
        let log = install_gh_stub(stub.path(), &origin, None, None);
        let result = {
            let _env = EnvGuard::install(stub.path());
            pr_create_at_head(&project(base.path()), PROJECT_NAME, &task(), "body", &identity)
        };

        assert_eq!(result.unwrap(), 42);
        assert_eq!(
            git_stdout(&worktree, &["show", "-s", "--format=%B", &identity.integration_sha]),
            "initial task work"
        );
        let calls = gh_calls(&log);
        assert!(calls.contains("--title initial task work --body"), "{calls}");
    }

    #[test]
    fn new_pr_uses_reviewed_branch_when_workspace_has_been_reattached() {
        let _lock = crate::test_lock::acquire();
        let (base, origin, worktree) = setup_repo(false);
        let reviewed_head = task_branch_head(&worktree);
        let replacement_head = reattach_workspace_to_replacement_task(&worktree);

        let stub = tempfile::tempdir().unwrap();
        let log = install_gh_stub(stub.path(), &origin, None, None);
        let identity = pr_identity(&worktree, &origin, &reviewed_head);
        let result = {
            let _env = EnvGuard::install(stub.path());
            pr_create_at_head(
                &project(base.path()),
                PROJECT_NAME,
                &task(),
                "body",
                &identity,
            )
        };

        assert_eq!(result.unwrap(), 42);
        assert_eq!(remote_head(&origin), identity.integration_sha);
        assert_eq!(local_head(&worktree), replacement_head);
        let calls = gh_calls(&log);
        assert!(
            calls.contains("pr create --repo github.com/example/repo --head"),
            "{calls}"
        );
        assert!(calls.contains("--title initial task work"), "{calls}");
        assert!(!calls.contains("--title replacement task work"), "{calls}");
        assert!(
            calls.contains("api graphql --hostname github.com op=pr-identity number=42"),
            "{calls}"
        );
    }

    #[test]
    fn task_branch_moving_after_probe_is_rejected_before_push() {
        let _lock = crate::test_lock::acquire();
        let (base, origin, worktree) = setup_repo(false);
        let probed_head = task_branch_head(&worktree);
        let moved_head = advance_local_head(&worktree);

        let stub = tempfile::tempdir().unwrap();
        let log = install_gh_stub(stub.path(), &origin, Some(379), None);
        let identity = pr_identity(&worktree, &origin, &probed_head);
        let result = {
            let _env = EnvGuard::install(stub.path());
            pr_create_at_head(
                &project(base.path()),
                PROJECT_NAME,
                &task(),
                "body",
                &identity,
            )
        };

        let err = result.unwrap_err().to_string();
        assert!(err.contains("moved since it was probed"), "{err}");
        assert!(err.contains(&probed_head), "{err}");
        assert!(err.contains(&moved_head), "{err}");
        assert!(!remote_branch_exists(&worktree));
        assert!(gh_calls(&log).is_empty());
    }

    #[test]
    fn rewritten_task_branch_is_rejected_without_reusing_stale_pr() {
        let _lock = crate::test_lock::acquire();
        let (base, origin, worktree) = setup_repo(true);
        let stale_remote_head = remote_head(&origin);
        let reviewed_head = rewrite_local_task_head(&worktree);
        assert_ne!(stale_remote_head, reviewed_head);

        let stub = tempfile::tempdir().unwrap();
        let log = install_gh_stub(stub.path(), &origin, Some(379), None);
        let identity = pr_identity(&worktree, &origin, &reviewed_head);
        let result = {
            let _env = EnvGuard::install(stub.path());
            pr_create_at_head(
                &project(base.path()),
                PROJECT_NAME,
                &task(),
                "body",
                &identity,
            )
        };

        let err = result.unwrap_err();
        assert!(
            !err.is_transient(),
            "a genuine concurrent update is a hard mismatch, not retry-safe: {err}"
        );
        let err = err.to_string();
        assert!(err.contains(TASK_BRANCH), "{err}");
        assert!(err.contains(&reviewed_head), "{err}");
        assert!(err.contains("concurrent update"), "{err}");
        assert_eq!(remote_head(&origin), stale_remote_head);
        assert_eq!(task_branch_head(&worktree), reviewed_head);
        let calls = gh_calls(&log);
        assert!(calls.contains("repo view"), "{calls}");
        assert!(!calls.contains("pr list"), "{calls}");
        assert!(!calls.contains("pr view"), "{calls}");
        assert!(!calls.contains("pr create"), "{calls}");
    }

    /// A fast head-verify schedule for tests: exhaust the retries with no
    /// wall-clock sleep so the eventually-consistent / permanently-stale paths
    /// resolve immediately.
    fn fast_head_retry() -> PrHeadVerifyRetry {
        PrHeadVerifyRetry {
            attempts: 8,
            backoff: Duration::from_millis(0),
        }
    }

    #[test]
    fn permanently_lagging_pr_head_after_own_push_is_classified_transient() {
        // The push landed (remote branch == the pushed integration commit) but
        // GitHub's PR API keeps reporting the pre-push head. Because the
        // authoritative remote ref already matches the pushed commit, this is a
        // retry-safe verification lag, not a hard "do not merge" mismatch.
        let _lock = crate::test_lock::acquire();
        let (base, origin, worktree) = setup_repo(true);
        let stale_head = remote_head(&origin);
        let reviewed_head = advance_local_head(&worktree);

        let stub = tempfile::tempdir().unwrap();
        install_gh_stub(stub.path(), &origin, Some(379), Some(&stale_head));
        let identity = pr_identity(&worktree, &origin, &reviewed_head);
        let result = {
            let _env = EnvGuard::install(stub.path());
            pr_create_impl(
                &project(base.path()),
                PROJECT_NAME,
                &task(),
                "body",
                &identity,
                fast_head_retry(),
            )
        };

        let err = result.unwrap_err();
        assert!(
            err.is_transient(),
            "a lagging PR view over a correct branch must be retry-safe, got: {err}"
        );
        let msg = err.to_string();
        assert!(msg.contains("PR #379"), "{msg}");
        assert!(msg.contains(&stale_head), "{msg}");
        assert!(msg.contains(&identity.integration_sha), "{msg}");
        assert!(msg.contains("has not caught up"), "{msg}");
        assert_eq!(
            remote_head(&origin),
            identity.integration_sha,
            "the safe push still lands; only the PR view lags"
        );
    }

    #[test]
    fn eventually_consistent_pr_head_succeeds_after_its_own_push() {
        // Regression for the live failure: pr-create pushed the reviewed
        // integration commit and opened the PR, then GitHub's PR API briefly
        // reported the previous head before converging. With retry/backoff the
        // publish must succeed instead of false-failing on its own push.
        let _lock = crate::test_lock::acquire();
        let (base, origin, worktree) = setup_repo(false);
        let reviewed_head = task_branch_head(&worktree);

        let stub = tempfile::tempdir().unwrap();
        // A plausible obsolete head the PR view returns on the first read only.
        let stale_head = "a".repeat(40);
        let log =
            install_gh_stub_lagging_created_pr(stub.path(), &origin, &stale_head, 1);
        let identity = pr_identity(&worktree, &origin, &reviewed_head);
        let result = {
            let _env = EnvGuard::install(stub.path());
            pr_create_impl(
                &project(base.path()),
                PROJECT_NAME,
                &task(),
                "body",
                &identity,
                fast_head_retry(),
            )
        };

        assert_eq!(result.unwrap(), 42);
        assert_eq!(
            remote_head(&origin),
            identity.integration_sha,
            "the reviewed integration commit must be published to the branch"
        );
        let calls = gh_calls(&log);
        assert!(calls.contains("pr create"), "{calls}");
        // The lagging first read forced at least a second PR identity read.
        assert!(
            calls.matches("op=pr-identity number=42").count() >= 2,
            "expected a retried PR identity read, got: {calls}"
        );
    }

    #[test]
    fn pushed_branch_rebased_onto_moved_base_publishes_over_pre_rebase_remote_tip() {
        // Regression for the second live failure: the base moved after the
        // task branch was cut and pushed. `zen probe` rebases the branch onto
        // the moved base, producing a never-pushed local `head_sha` while the
        // remote tip still holds the pre-rebase commit. pr-create must publish
        // over that pre-rebase tip (its own prior state) rather than refusing
        // it as a concurrent update.
        let _lock = crate::test_lock::acquire();
        let (base, origin, worktree) = setup_repo(true);
        let published_head = remote_head(&origin);
        assert_eq!(task_branch_head(&worktree), published_head);
        // Handoff detaches the finished worktree; the probe then advances the
        // task ref in an isolated checkout. Model that so the rebase can move
        // the durable ref.
        run_git(&worktree, &["checkout", "-q", "--detach"]);

        // The default branch advances after the branch was pushed.
        advance_origin_main_with_base_fix(base.path(), &origin);

        let project = project(base.path());
        let stub = tempfile::tempdir().unwrap();
        let log = install_gh_stub(stub.path(), &origin, None, None);
        let (report, result) = {
            let _env = EnvGuard::install(stub.path());
            let report = probe_in_workflow(
                &project,
                None,
                &task(),
                TASK_BRANCH,
                RebasePolicy::RebaseOntoDefault,
            )
            .unwrap();
            let identity = report_identity(&report);
            let result = pr_create_impl(
                &project,
                PROJECT_NAME,
                &task(),
                "body",
                &identity,
                fast_head_retry(),
            );
            (report, result)
        };

        // The probe rebased: the reviewed head is a new, unpublished commit
        // while the pre-rebase commit is what the remote still points at.
        assert_ne!(
            report.head_sha, published_head,
            "the branch must rebase onto the moved base"
        );
        assert_eq!(
            report.published_head_sha, published_head,
            "the report must carry the still-published pre-rebase head"
        );

        assert_eq!(result.unwrap(), 42);
        assert_eq!(
            remote_head(&origin),
            report.integration_sha.as_deref().unwrap(),
            "pr-create must replace the pre-rebase remote tip with the reviewed \
             integration commit"
        );
        assert!(gh_calls(&log).contains("pr create"), "should open a fresh PR");
    }

    #[test]
    fn rebased_probe_still_refuses_a_remote_tip_the_probe_never_saw() {
        // The complement of the accept case: the probe rebased the branch behind
        // a moved base (so it recorded a valid pre-rebase `published_head_sha`),
        // but *after* the probe an actor outside the flow force-pushed an
        // unrelated commit to the remote task branch. That tip is none of the
        // reviewed head, the published integration, or the pre-rebase tip, so
        // pr-create must fail closed — and the refusal must name the actual
        // pre-rebase tip, never `(none)`.
        let _lock = crate::test_lock::acquire();
        let (base, origin, worktree) = setup_repo(true);
        let published_head = remote_head(&origin);
        assert_eq!(task_branch_head(&worktree), published_head);
        run_git(&worktree, &["checkout", "-q", "--detach"]);

        advance_origin_main_with_base_fix(base.path(), &origin);

        let project = project(base.path());
        let stub = tempfile::tempdir().unwrap();
        let log = install_gh_stub(stub.path(), &origin, None, None);
        let (report, unknown_head, result) = {
            let _env = EnvGuard::install(stub.path());
            let report = probe_in_workflow(
                &project,
                None,
                &task(),
                TASK_BRANCH,
                RebasePolicy::RebaseOntoDefault,
            )
            .unwrap();
            // A genuine concurrent push lands on the remote task branch *after*
            // the probe read it, moving the tip to a commit no probe recorded.
            let unknown_head = push_unrelated_remote_task_head(base.path(), &origin);
            let identity = report_identity(&report);
            let result = pr_create_impl(
                &project,
                PROJECT_NAME,
                &task(),
                "body",
                &identity,
                fast_head_retry(),
            );
            (report, unknown_head, result)
        };

        // The probe rebased and pinned the pre-rebase remote tip.
        assert_ne!(report.head_sha, published_head, "the branch must rebase");
        assert_eq!(report.published_head_sha, published_head);
        assert_ne!(unknown_head, published_head);
        assert_ne!(unknown_head, report.head_sha);
        assert_ne!(unknown_head, report.integration_sha.as_deref().unwrap());

        let err = result.unwrap_err();
        assert!(
            !err.is_transient(),
            "an unknown remote tip is a hard mismatch, not retry-safe: {err}"
        );
        let msg = err.to_string();
        assert!(msg.contains("concurrent update"), "{msg}");
        assert!(msg.contains(&unknown_head), "should name the offending tip: {msg}");
        // Regression assertion: the refusal names the real pre-rebase tip, not
        // `(none)`, because the probe recorded it as `published_head_sha`.
        assert!(
            msg.contains(&published_head),
            "the refusal must name the actual pre-rebase tip: {msg}"
        );
        assert!(
            !msg.contains("pre-rebase tip (none)"),
            "the pre-rebase tip must not be reported as `(none)`: {msg}"
        );
        // Nothing was published over the concurrent update.
        assert_eq!(remote_head(&origin), unknown_head);
        assert!(!gh_calls(&log).contains("pr create"), "must not open a PR: {}", gh_calls(&log));
    }

    #[test]
    fn reprobed_branch_keeps_the_still_published_remote_tip_across_probes() {
        // Regression for the dead-end this task fixes. The first probe rebases
        // the branch onto a moved base, advancing the durable *local* ref to a
        // never-pushed commit while the remote tip stays at the pre-rebase
        // head. A *second* probe then runs (main moved again, or the
        // orchestrator simply re-probed). Its `initial_head` is now the first
        // probe's rebased local ref — a commit the remote never saw — so
        // recording that as the published head would leave `pr-create` unable
        // to reconcile the genuine remote tip with any pin, looping on
        // "re-run probe". The published head must instead track the live remote
        // tip, which never moved.
        let _lock = crate::test_lock::acquire();
        let (base, origin, worktree) = setup_repo(true);
        let published_head = remote_head(&origin);
        assert_eq!(task_branch_head(&worktree), published_head);
        // Handoff detaches the finished worktree so the probe may advance the
        // durable ref in its own isolated checkout.
        run_git(&worktree, &["checkout", "-q", "--detach"]);

        // The base advances once after the branch was pushed. Only the first
        // probe rebases; the second finds the branch already on the base.
        advance_origin_main_with_base_fix(base.path(), &origin);

        let project = project(base.path());
        let stub = tempfile::tempdir().unwrap();
        let log = install_gh_stub(stub.path(), &origin, None, None);
        let (first, second, result) = {
            let _env = EnvGuard::install(stub.path());
            let first = probe_in_workflow(
                &project,
                None,
                &task(),
                TASK_BRANCH,
                RebasePolicy::RebaseOntoDefault,
            )
            .unwrap();
            // Re-probe with no further base movement: this is where the old
            // code lost the remote tip, because `initial_head` is now `first`'s
            // rebased (never-pushed) local ref.
            let second = probe_in_workflow(
                &project,
                None,
                &task(),
                TASK_BRANCH,
                RebasePolicy::RebaseOntoDefault,
            )
            .unwrap();
            let identity = report_identity(&second);
            let result = pr_create_impl(
                &project,
                PROJECT_NAME,
                &task(),
                "body",
                &identity,
                fast_head_retry(),
            );
            (first, second, result)
        };

        // The first probe rebased away from the published tip; the second found
        // the branch already rebased and did not move it further.
        assert_ne!(first.head_sha, published_head, "the first probe must rebase");
        assert_eq!(
            second.head_sha, first.head_sha,
            "the re-probe must not move the already-rebased head"
        );
        // Both probes report the *same* still-published remote tip — the second
        // must not substitute its diverged local `initial_head`.
        assert_eq!(first.published_head_sha, published_head);
        assert_eq!(
            second.published_head_sha, published_head,
            "the re-probe must carry the live remote tip, not the local ref it inherited"
        );

        // With the honest pin, pr-create publishes over the pre-rebase remote
        // tip instead of dead-ending on the concurrent-update guard.
        assert_eq!(result.unwrap(), 42);
        assert_eq!(
            remote_head(&origin),
            second.integration_sha.as_deref().unwrap(),
            "pr-create must replace the still-published remote tip with the reviewed \
             integration commit"
        );
        assert!(gh_calls(&log).contains("pr create"), "should open a fresh PR");
    }

    #[test]
    fn open_pr_targeting_wrong_base_is_rejected() {
        let _lock = crate::test_lock::acquire();
        let (base, origin, worktree) = setup_repo(true);
        let reviewed_head = task_branch_head(&worktree);
        let stub = tempfile::tempdir().unwrap();
        let log = install_gh_stub(stub.path(), &origin, Some(379), None);
        override_gh_pr_base(stub.path(), "release");
        let identity = pr_identity(&worktree, &origin, &reviewed_head);

        let result = {
            let _env = EnvGuard::install(stub.path());
            pr_create_at_head(
                &project(base.path()),
                PROJECT_NAME,
                &task(),
                "body",
                &identity,
            )
        };

        let err = result.unwrap_err().to_string();
        assert!(err.contains("PR #379"), "{err}");
        assert!(err.contains("targets base `release`"), "{err}");
        assert!(err.contains("requires `main`"), "{err}");
        assert!(err.contains("wrong base"), "{err}");
        assert!(!gh_calls(&log).contains("pr create"));
        assert_eq!(remote_head(&origin), identity.integration_sha);
    }

    #[test]
    fn open_pr_whose_base_moved_after_probe_is_rejected() {
        let _lock = crate::test_lock::acquire();
        let (base, origin, worktree) = setup_repo(true);
        let reviewed_head = task_branch_head(&worktree);
        let stub = tempfile::tempdir().unwrap();
        let log = install_gh_stub(stub.path(), &origin, Some(379), None);
        let moved_base = "dddddddddddddddddddddddddddddddddddddddd";
        override_gh_pr_base_oid(stub.path(), moved_base);
        let identity = pr_identity(&worktree, &origin, &reviewed_head);

        let result = {
            let _env = EnvGuard::install(stub.path());
            pr_create_at_head(
                &project(base.path()),
                PROJECT_NAME,
                &task(),
                "body",
                &identity,
            )
        };

        let err = result.unwrap_err().to_string();
        assert!(err.contains("PR #379"), "{err}");
        assert!(err.contains("base `main`"), "{err}");
        assert!(err.contains(&identity.base_sha), "{err}");
        assert!(err.contains(moved_base), "{err}");
        assert!(err.contains("after its base moved"), "{err}");
        assert!(!gh_calls(&log).contains("pr create"));
        assert_eq!(remote_head(&origin), identity.integration_sha);
    }

    fn origin_main_sha(origin: &Path) -> String {
        git_stdout(
            origin.parent().unwrap(),
            &[
                "--git-dir",
                origin.to_str().unwrap(),
                "rev-parse",
                "refs/heads/main",
            ],
        )
    }

    #[test]
    fn auto_opened_pr_whose_base_moved_once_is_resynchronized_by_the_push() {
        // The common busy-board case: the handoff push auto-opened a PR while
        // `main` was at the pre-move tip, then a sibling merged and moved `main`
        // before the Zen flow ran. The probe rebases the branch onto the new
        // base, but the open PR still records the base the handoff push saw —
        // and that base only advances once the branch is pushed again, which is
        // exactly what `pr-create` does. The recorded base is the flow's own
        // prior state (the commit the still-published pre-rebase head was built
        // on), so `pr-create` must reuse the PR off its own push rather than
        // demanding a manual push + re-probe.
        let _lock = crate::test_lock::acquire();
        let (base, origin, worktree) = setup_repo(true);
        let published_head = remote_head(&origin);
        assert_eq!(task_branch_head(&worktree), published_head);
        // The base the handoff PR was opened against — the merge base the probe
        // will record for the published head once `main` moves ahead of it.
        let handoff_base = origin_main_sha(&origin);
        // Handoff detaches the finished worktree so the probe advances the
        // durable ref in its own isolated checkout.
        run_git(&worktree, &["checkout", "-q", "--detach"]);

        // A sibling merges: the default branch advances past the handoff base.
        advance_origin_main_with_base_fix(base.path(), &origin);

        let project = project(base.path());
        let stub = tempfile::tempdir().unwrap();
        // A PR is already open for this branch (the handoff push opened it), so
        // `pr-create` reuses rather than creating. Its recorded base lags at the
        // handoff base.
        let log = install_gh_stub(stub.path(), &origin, Some(1250), None);
        override_gh_pr_base_oid(stub.path(), &handoff_base);
        let (report, result) = {
            let _env = EnvGuard::install(stub.path());
            let report = probe_in_workflow(
                &project,
                None,
                &task(),
                TASK_BRANCH,
                RebasePolicy::RebaseOntoDefault,
            )
            .unwrap();
            let identity = report_identity(&report);
            let result = pr_create_impl(
                &project,
                PROJECT_NAME,
                &task(),
                "body",
                &identity,
                fast_head_retry(),
            );
            (report, result)
        };

        // Sanity: the probe rebased onto the moved base and recorded the handoff
        // base as the merge base for the still-published pre-rebase head.
        assert_ne!(report.head_sha, published_head, "the probe must rebase");
        assert_eq!(report.published_head_sha, published_head);
        assert_ne!(report.base_sha, handoff_base, "the base must have moved");

        // No manual push, no dead-end: the reused PR is accepted and its number
        // returned once the push resynchronizes it.
        assert_eq!(result.unwrap(), 1250);
        assert!(
            !gh_calls(&log).contains("pr create"),
            "the existing PR must be reused, not recreated: {}",
            gh_calls(&log)
        );
        assert_eq!(
            remote_head(&origin),
            report.integration_sha.as_deref().unwrap(),
            "pr-create's own push must advance the remote tip to the reviewed \
             integration commit"
        );
    }

    /// The sibling-merged-after-handoff sequence, up to the probe: the handoff
    /// push auto-opened PR #1250 at the old tip and base, a sibling then moved
    /// `main`, and the probe rebased the branch onto it. Returns the probe's
    /// report, the pre-rebase tip the remote still holds, and the identity
    /// `pr-create` is handed *without* `--match-published-head-commit`.
    struct SiblingMergedAfterHandoff {
        base: tempfile::TempDir,
        origin: PathBuf,
        stub: tempfile::TempDir,
        log: PathBuf,
        report: ProbeReport,
        published_head: String,
        identity: PinnedPrIdentity,
    }

    fn sibling_merged_after_handoff() -> SiblingMergedAfterHandoff {
        let (base, origin, worktree) = setup_repo(true);
        let published_head = remote_head(&origin);
        assert_eq!(task_branch_head(&worktree), published_head);
        let handoff_base = origin_main_sha(&origin);
        run_git(&worktree, &["checkout", "-q", "--detach"]);
        advance_origin_main_with_base_fix(base.path(), &origin);

        let stub = tempfile::tempdir().unwrap();
        let log = install_gh_stub(stub.path(), &origin, Some(1250), None);
        override_gh_pr_base_oid(stub.path(), &handoff_base);
        let report = {
            let _env = EnvGuard::install(stub.path());
            probe_in_workflow(
                &project(base.path()),
                None,
                &task(),
                TASK_BRANCH,
                RebasePolicy::RebaseOntoDefault,
            )
            .unwrap()
        };
        assert_ne!(report.head_sha, published_head, "the probe must rebase");
        assert_eq!(report.published_head_sha, published_head);
        // The orchestrator drops the optional flag, as it did live.
        let identity = PinnedPrIdentity {
            published_head_sha: None,
            ..report_identity(&report)
        };
        SiblingMergedAfterHandoff {
            base,
            origin,
            stub,
            log,
            report,
            published_head,
            identity,
        }
    }

    #[test]
    fn handed_off_branch_whose_base_moved_publishes_without_the_published_head_flag() {
        // Regression for `waiting-glyph-black-dots` / `wiki-br-blank-line`: the
        // orchestrator ran pr-create without `--match-published-head-commit`,
        // so the guard had no pre-rebase tip and refused the remote tip the
        // probe itself had rebased away from ("pre-rebase tip (none)"). The
        // probe's durable record names that tip, so pr-create needs no flag.
        let _lock = crate::test_lock::acquire();
        let case = sibling_merged_after_handoff();
        let (result, record) = {
            let _env = EnvGuard::install(case.stub.path());
            let result = pr_create_at_head(
                &project(case.base.path()),
                PROJECT_NAME,
                &task(),
                "body",
                &case.identity,
            );
            let record = shelbi_state::zen_flow::load(PROJECT_NAME, &task().id)
                .unwrap()
                .unwrap();
            (result, record)
        };

        assert_eq!(result.unwrap(), 1250);
        assert!(
            !gh_calls(&case.log).contains("pr create"),
            "the auto-created PR must be reused: {}",
            gh_calls(&case.log)
        );
        assert_eq!(
            remote_head(&case.origin),
            case.report.integration_sha.as_deref().unwrap(),
            "the auto-created PR must be realigned to the integration commit"
        );
        // The flow advanced, so CI's verdict on the integration commit can
        // reach the `done` move instead of it refusing for a missing green.
        assert_eq!(
            record.phase,
            shelbi_state::zen_flow::ZenFlowPhase::Published { pr: 1250 }
        );
    }

    #[test]
    fn pr_create_publishes_a_behind_branch_whose_rebase_could_not_be_signed() {
        // The probe leaves such a branch where it was, so the tip `pr-create`
        // is handed predates the base. Only the integration commit goes out.
        let _lock = crate::test_lock::acquire();
        let (base, origin, worktree) = setup_repo(true);
        let task_head = task_branch_head(&worktree);
        let handoff_base = origin_main_sha(&origin);
        run_git(&worktree, &["checkout", "-q", "--detach"]);
        advance_origin_main_with_base_fix(base.path(), &origin);
        run_git(&worktree, &["config", "commit.gpgsign", "true"]);
        run_git(&worktree, &["config", "gpg.format", "ssh"]);
        run_git(&worktree, &["config", "user.signingkey", "/nonexistent/shelbi-test-key.pub"]);

        let stub = tempfile::tempdir().unwrap();
        install_gh_stub(stub.path(), &origin, Some(1250), None);
        override_gh_pr_base_oid(stub.path(), &handoff_base);
        let _env = EnvGuard::install(stub.path());
        let project = project(base.path());
        let policy = RebasePolicy::RebaseOntoDefault;
        let report = probe_in_workflow(&project, None, &task(), TASK_BRANCH, policy).unwrap();
        assert_eq!(report.head_sha, task_head);
        assert_ne!(report.base_sha, handoff_base, "the base must have moved");

        let identity = report_identity(&report);
        let pr = pr_create_at_head(&project, PROJECT_NAME, &task(), "body", &identity).unwrap();
        assert_eq!(pr, 1250);
        assert_eq!(remote_head(&origin), identity.integration_sha);
        assert_eq!(task_branch_head(&worktree), task_head);
        // It carries the base's newer work as well as the branch's.
        let landed = git_stdout(&worktree, &["ls-tree", "--name-only", &identity.integration_sha]);
        assert!(landed.contains("base-fix.txt") && landed.contains("task.txt"), "{landed}");
    }

    #[test]
    fn foreign_push_is_refused_without_the_published_head_flag() {
        // The recorded tip widens nothing: a push after the probe to a commit
        // the probe never saw is still a concurrent update.
        let _lock = crate::test_lock::acquire();
        let case = sibling_merged_after_handoff();
        let unknown_head = push_unrelated_remote_task_head(case.base.path(), &case.origin);
        assert_ne!(unknown_head, case.published_head);
        let result = {
            let _env = EnvGuard::install(case.stub.path());
            pr_create_impl(
                &project(case.base.path()),
                PROJECT_NAME,
                &task(),
                "body",
                &case.identity,
                fast_head_retry(),
            )
        };

        let msg = result.unwrap_err().to_string();
        assert!(msg.contains("concurrent update"), "{msg}");
        assert!(msg.contains(&unknown_head), "{msg}");
        assert!(
            msg.contains(&format!("pre-rebase tip {}", case.published_head)),
            "the refusal names the recorded pre-rebase tip: {msg}"
        );
        assert_eq!(remote_head(&case.origin), unknown_head, "nothing was pushed");
    }

    #[test]
    fn a_record_from_another_probe_pins_no_pre_rebase_tip() {
        // Only the record of the probe that pinned this identity counts. With
        // the record gone (or replaced by another probe's), there is no
        // pre-rebase tip, and the refusal says how to pin one.
        let _lock = crate::test_lock::acquire();
        let case = sibling_merged_after_handoff();
        let result = {
            let _env = EnvGuard::install(case.stub.path());
            let mut other = shelbi_state::zen_flow::load(PROJECT_NAME, &task().id)
                .unwrap()
                .unwrap();
            other.head_sha = "eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee".into();
            shelbi_state::zen_flow::save(PROJECT_NAME, &other).unwrap();
            pr_create_impl(
                &project(case.base.path()),
                PROJECT_NAME,
                &task(),
                "body",
                &case.identity,
                fast_head_retry(),
            )
        };

        let msg = result.unwrap_err().to_string();
        assert!(msg.contains("pre-rebase tip (none)"), "{msg}");
        assert!(
            msg.contains("--match-published-head-commit <published_head_sha>"),
            "the refusal names the working recovery: {msg}"
        );
        assert_eq!(remote_head(&case.origin), case.published_head);
    }

    #[test]
    fn open_pr_whose_base_is_unknown_to_the_probe_is_rejected_even_with_a_published_head() {
        // The resynchronize path only accepts a base equal to the flow's own
        // prior state. A recorded base the probe never saw — not the merge base
        // of the published head and the reviewed base — is still a concurrent
        // base move and must be refused, even when the probe recorded a
        // published head (so the acceptance path is actually reachable).
        let _lock = crate::test_lock::acquire();
        let (base, origin, worktree) = setup_repo(true);
        let published_head = remote_head(&origin);
        assert_eq!(task_branch_head(&worktree), published_head);
        run_git(&worktree, &["checkout", "-q", "--detach"]);

        advance_origin_main_with_base_fix(base.path(), &origin);

        let project = project(base.path());
        let stub = tempfile::tempdir().unwrap();
        let log = install_gh_stub(stub.path(), &origin, Some(1250), None);
        let alien_base = "dddddddddddddddddddddddddddddddddddddddd";
        override_gh_pr_base_oid(stub.path(), alien_base);
        let (report, result) = {
            let _env = EnvGuard::install(stub.path());
            let report = probe_in_workflow(
                &project,
                None,
                &task(),
                TASK_BRANCH,
                RebasePolicy::RebaseOntoDefault,
            )
            .unwrap();
            let identity = report_identity(&report);
            let result = pr_create_impl(
                &project,
                PROJECT_NAME,
                &task(),
                "body",
                &identity,
                fast_head_retry(),
            );
            (report, result)
        };

        // The probe recorded a published head, so the acceptance path is live —
        // yet the alien base is not the flow's prior state and must be rejected.
        assert_eq!(report.published_head_sha, published_head);
        let err = result.unwrap_err().to_string();
        assert!(err.contains("PR #1250"), "{err}");
        assert!(err.contains(alien_base), "{err}");
        assert!(err.contains("after its base moved"), "{err}");
        assert!(!gh_calls(&log).contains("pr create"), "{}", gh_calls(&log));
    }

    #[test]
    fn same_branch_and_sha_from_wrong_head_repository_is_rejected() {
        let _lock = crate::test_lock::acquire();
        let (base, origin, worktree) = setup_repo(true);
        let reviewed_head = task_branch_head(&worktree);
        let stub = tempfile::tempdir().unwrap();
        let log = install_gh_stub(stub.path(), &origin, Some(379), None);
        override_gh_pr_repository(stub.path(), "R_fork", ORIGIN_REPOSITORY_NAME);
        let identity = pr_identity(&worktree, &origin, &reviewed_head);

        let result = {
            let _env = EnvGuard::install(stub.path());
            pr_create_at_head(
                &project(base.path()),
                PROJECT_NAME,
                &task(),
                "body",
                &identity,
            )
        };

        let err = result.unwrap_err().to_string();
        assert!(err.contains("PR #379"), "{err}");
        assert!(err.contains("R_fork"), "{err}");
        assert!(err.contains(ORIGIN_REPOSITORY_ID), "{err}");
        assert!(err.contains("another repository"), "{err}");
        assert!(!gh_calls(&log).contains("pr create"));
        assert_eq!(remote_head(&origin), identity.integration_sha);
    }

    #[test]
    fn origin_repository_lookup_never_passes_url_credentials_to_gh() {
        let _lock = crate::test_lock::acquire();
        let (base, origin, worktree) = setup_repo(false);
        run_git(
            &worktree,
            &[
                "remote",
                "set-url",
                "origin",
                "https://oauth2:super-secret-token@github.example/example/repo.git",
            ],
        );
        let stub = tempfile::tempdir().unwrap();
        let log = install_gh_stub(stub.path(), &origin, None, None);
        override_gh_repository_url(
            stub.path(),
            "https://github.example/example/repo",
        );

        let (repository, open_pr) = {
            let _env = EnvGuard::install(stub.path());
            let repository =
                lookup_origin_repository(&Host::Local, worktree.to_str().unwrap()).unwrap();
            let open_pr = lookup_open_pr_in_repository(
                PROJECT_NAME,
                &Host::Local,
                worktree.to_str().unwrap(),
                TASK_BRANCH,
                &repository,
            )
            .unwrap();
            (repository, open_pr)
        };

        assert_eq!(repository.id, ORIGIN_REPOSITORY_ID);
        assert_eq!(repository.name_with_owner, ORIGIN_REPOSITORY_NAME);
        assert_eq!(repository.selector, "github.example/example/repo");
        assert_eq!(repository.host, "github.example");
        assert_eq!(open_pr, None);
        let calls = gh_calls(&log);
        assert!(
            calls.contains(
                "repo view github.example/example/repo --json id,nameWithOwner,url"
            ),
            "{calls}"
        );
        assert!(
            calls.contains(&format!(
                "pr list --repo github.example/example/repo --head {TASK_BRANCH}"
            )),
            "downstream gh calls must retain the enterprise host: {calls}"
        );
        assert!(!calls.contains("super-secret-token"), "{calls}");
        assert!(!calls.contains("oauth2"), "{calls}");
        assert!(!calls.contains("@github.example"), "{calls}");
        drop(base);
    }
    #[test]
    fn pr_merge_refuses_an_empty_integration() {
        let _lock = crate::test_lock::acquire();
        let (base, origin, worktree) = setup_repo(true);
        let main = git_stdout(&worktree, &["rev-parse", "origin/main"]);
        let integration =
            create_squash_integration_commit(&Host::Local, &worktree, &main, &main, "squash", &task())
                .unwrap();
        let mut expected = pinned_identity(&main, &main);
        expected.integration_sha = integration;
        let stub = tempfile::tempdir().unwrap();
        let (_log, _pr_base) = install_pr_merge_stub(stub.path(), &expected, false);

        let error = {
            let _env = EnvGuard::install(stub.path());
            pr_merge(&ci_project(base.path(), &worktree), 379, &expected)
        }
        .expect_err("an empty integration must not land")
        .to_string();

        assert!(error.contains("changes nothing"), "{error}");
        let landed = git_stdout(
            origin.parent().unwrap(),
            &["--git-dir", origin.to_str().unwrap(), "rev-parse", "refs/heads/main"],
        );
        assert_eq!(landed, main, "the base must not move");
    }

    #[test]
    fn pr_merge_leases_exact_base_ref_and_retry_recognizes_exact_tuple() {
        let _lock = crate::test_lock::acquire();
        let (base, origin, worktree) = setup_repo(true);
        let reviewed_head = task_branch_head(&worktree);
        let expected = pinned_pr_identity(&worktree, &reviewed_head);
        let stub = tempfile::tempdir().unwrap();
        let (log, _pr_base) = install_pr_merge_stub(stub.path(), &expected, false);
        let project = ci_project(base.path(), &worktree);

        let first = {
            let _env = EnvGuard::install(stub.path());
            pr_merge(&project, 379, &expected)
        };
        assert_eq!(
            first.unwrap(),
            PrMergeOutcome::Merged(Some(expected.integration_sha.clone()))
        );
        let landed = git_stdout(
            origin.parent().unwrap(),
            &["--git-dir", origin.to_str().unwrap(), "rev-parse", "refs/heads/main"],
        );
        assert_eq!(landed, expected.integration_sha);
        let calls = gh_calls(&log);
        assert!(!calls.contains("op=merge"), "{calls}");
        assert!(!calls.contains("op=enqueue"), "{calls}");

        let retry = {
            let _env = EnvGuard::install(stub.path());
            pr_merge(&project, 379, &expected)
        };
        assert_eq!(
            retry.unwrap(),
            PrMergeOutcome::Merged(Some(expected.integration_sha.clone()))
        );
    }

    #[test]
    fn forged_integration_is_rejected_when_reviewed_head_is_unavailable() {
        let _lock = crate::test_lock::acquire();
        let (_base, _origin, worktree) = setup_repo(false);
        let base_sha = git_stdout(&worktree, &["rev-parse", "main"]);
        let available_tree = git_stdout(&worktree, &["rev-parse", "HEAD^{tree}"]);
        let unavailable_head = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        let forged = git_stdout(
            &worktree,
            &[
                "commit-tree",
                &available_tree,
                "-p",
                &base_sha,
                "-m",
                "forged integration",
            ],
        );

        let error = verify_integration_commit(
            &Host::Local,
            worktree.to_str().unwrap(),
            &base_sha,
            unavailable_head,
            &forged,
        )
        .unwrap_err()
        .to_string();

        assert!(error.contains(unavailable_head), "{error}");
        assert!(error.contains("rev-parse"), "{error}");
    }

    #[test]
    fn integration_commit_uses_configured_identity_and_reviewed_message() {
        let _lock = crate::test_lock::acquire();
        let (_base, _origin, worktree) = setup_repo(false);
        let base_sha = git_stdout(&worktree, &["rev-parse", "main"]);
        let head_sha = git_stdout(&worktree, &["rev-parse", "HEAD"]);

        let integration =
            create_squash_integration_commit(&Host::Local, &worktree, &base_sha, &head_sha, "squash", &task())
                .unwrap();

        // Authored and committed by the worktree's configured identity, not a
        // synthetic bot.
        let fields = git_stdout(
            &worktree,
            &["show", "-s", "--format=%an%n%ae%n%cn%n%ce", &integration],
        );
        assert_eq!(fields, "Test\ntest@example.com\nTest\ntest@example.com");

        // The worker's real subject lands, and nothing references Shelbi.
        let subject = git_stdout(&worktree, &["show", "-s", "--format=%s", &integration]);
        assert_eq!(subject, "initial task work");
        let raw = git_stdout(&worktree, &["show", "-s", "--format=%an%n%ae%n%B", &integration]);
        assert!(!raw.contains("Shelbi"), "{raw}");
    }

    /// Longer than a Windows command line, shorter than where a message is cut.
    fn long_message() -> String {
        format!("Hold the tabs still\n\n{}", ["It's \"quoted\", $HOME and `é`."; 1500].join("\n"))
    }

    #[test]
    fn a_message_too_long_for_a_command_line_lands_whole() {
        let _lock = crate::test_lock::acquire();
        let (_base, _origin, worktree) = setup_repo(false);
        let message = long_message();
        assert!((40_000..60_000).contains(&message.len()), "{}", message.len());
        std::fs::write(worktree.join("long.txt"), "long").unwrap();
        run_git(&worktree, &["reset", "-q", "--soft", "main"]);
        run_git(&worktree, &["add", "long.txt"]);
        let file = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(file.path(), &message).unwrap();
        run_git(&worktree, &["commit", "-q", "-F", file.path().to_str().unwrap()]);
        let base_sha = git_stdout(&worktree, &["rev-parse", "main"]);
        let head_sha = git_stdout(&worktree, &["rev-parse", "HEAD"]);

        let integration = create_squash_integration_commit(
            &Host::Local, &worktree, &base_sha, &head_sha, "squash", &task(),
        )
        .unwrap();

        assert_eq!(git_stdout(&worktree, &["show", "-s", "--format=%B", &integration]), message);
    }

    /// `ssh` is a stand-in that runs what it's given here, in a shell as a real
    /// one does.
    #[cfg(unix)]
    #[test]
    fn a_commit_made_over_ssh_gets_its_whole_message() {
        let _lock = crate::test_lock::acquire();
        let (_base, _origin, worktree) = setup_repo(false);
        let stub = tempfile::tempdir().unwrap();
        shelbi_state::test_support::write_executable(
            stub.path().join("ssh"),
            "#!/bin/sh\nwhile [ \"$1\" != mac2 ]; do shift; done\nshift\n\
             [ \"$1\" = -- ] && shift\nexec sh -c \"$*\"\n",
        );
        let wt = worktree.to_string_lossy();
        let tree = git_stdout(&worktree, &["rev-parse", "HEAD^{tree}"]);
        let parent = git_stdout(&worktree, &["rev-parse", "main"]);
        let commit = |message: &str, tree: &str| {
            let _env = EnvGuard::install(stub.path());
            let path = std::env::var_os("PATH").unwrap_or_default();
            let dirs = std::iter::once(stub.path().to_path_buf()).chain(std::env::split_paths(&path));
            std::env::set_var("PATH", std::env::join_paths(dirs).unwrap());
            let made = commit_tree(&Host::Ssh { host: "mac2".into() }, &wt, tree, &parent, message);
            std::env::set_var("PATH", path);
            made
        };

        let made = commit(&long_message(), &tree).unwrap();
        assert_eq!(git_stdout(&worktree, &["show", "-s", "--format=%B", &made]), long_message());
        assert_eq!(git_stdout(&worktree, &["rev-parse", &format!("{made}^")]), parent);

        let error = commit("A title", "not-a-tree").unwrap_err().to_string();
        assert!(error.contains("not-a-tree"), "{error}");
    }

    #[test]
    fn pr_merge_queue_and_non_squash_configs_fail_closed_with_human_action() {
        let _lock = crate::test_lock::acquire();
        let (base, origin, worktree) = setup_repo(true);
        let reviewed_head = task_branch_head(&worktree);
        let expected = pinned_pr_identity(&worktree, &reviewed_head);
        let original_base = expected.base_sha.clone();

        let queue_stub = tempfile::tempdir().unwrap();
        install_pr_merge_stub(queue_stub.path(), &expected, true);
        let project = ci_project(base.path(), &worktree);
        let queue_error = {
            let _env = EnvGuard::install(queue_stub.path());
            pr_merge(&project, 379, &expected).unwrap_err().to_string()
        };
        assert!(queue_error.contains("merge queue"), "{queue_error}");
        assert!(queue_error.contains("human"), "{queue_error}");

        let strategy_stub = tempfile::tempdir().unwrap();
        install_pr_merge_stub(strategy_stub.path(), &expected, false);
        let mut rebase_project = project;
        rebase_project.git.merge_strategy = MergeStrategy::Rebase;
        let strategy_error = {
            let _env = EnvGuard::install(strategy_stub.path());
            pr_merge(&rebase_project, 379, &expected)
                .unwrap_err()
                .to_string()
        };
        assert!(strategy_error.contains("merge strategy `rebase`"), "{strategy_error}");
        assert!(strategy_error.contains("human"), "{strategy_error}");
        let base_after = git_stdout(
            origin.parent().unwrap(),
            &["--git-dir", origin.to_str().unwrap(), "rev-parse", "refs/heads/main"],
        );
        assert_eq!(base_after, original_base);
    }

    #[test]
    fn same_head_pr_retarget_at_push_boundary_cannot_land_on_wrong_base() {
        let _lock = crate::test_lock::acquire();
        let (base, origin, worktree) = setup_repo(true);
        let reviewed_head = task_branch_head(&worktree);
        let expected = pinned_pr_identity(&worktree, &reviewed_head);
        run_git(
            origin.parent().unwrap(),
            &[
                "--git-dir",
                origin.to_str().unwrap(),
                "update-ref",
                "refs/heads/release",
                &expected.base_sha,
            ],
        );
        let stub = tempfile::tempdir().unwrap();
        let (_log, pr_base) = install_pr_merge_stub(stub.path(), &expected, false);
        let hook = origin.join("hooks/pre-receive");
        shelbi_state::test_support::write_executable(
            &hook,
            format!(
                "#!/bin/sh\nprintf '%s\\n' release > {}\n",
                shelbi_agent::shell_escape(&pr_base.to_string_lossy())
            ),
        );

        let result = {
            let _env = EnvGuard::install(stub.path());
            pr_merge(&ci_project(base.path(), &worktree), 379, &expected)
        };
        assert_eq!(
            result.unwrap(),
            PrMergeOutcome::Merged(Some(expected.integration_sha.clone()))
        );
        assert_eq!(std::fs::read_to_string(pr_base).unwrap().trim(), "release");
        let remote_ref = |name: &str| {
            git_stdout(
                origin.parent().unwrap(),
                &["--git-dir", origin.to_str().unwrap(), "rev-parse", name],
            )
        };
        assert_eq!(remote_ref("refs/heads/main"), expected.integration_sha);
        assert_eq!(remote_ref("refs/heads/release"), expected.base_sha);
    }

    #[test]
    fn classic_branch_protection_fails_before_integration_with_human_path() {
        let _lock = crate::test_lock::acquire();
        let (base, origin, worktree) = setup_repo(true);
        let reviewed_head = task_branch_head(&worktree);
        let expected = pinned_pr_identity(&worktree, &reviewed_head);
        let stub = tempfile::tempdir().unwrap();
        install_pr_merge_stub(stub.path(), &expected, false);
        std::fs::write(stub.path().join("protected"), "yes\n").unwrap();
        let error = {
            let _env = EnvGuard::install(stub.path());
            pr_merge(&ci_project(base.path(), &worktree), 379, &expected)
                .unwrap_err()
                .to_string()
        };
        assert!(error.contains("No code was landed"), "{error}");
        assert!(error.contains("human"), "{error}");
        let remote_base = git_stdout(
            origin.parent().unwrap(),
            &["--git-dir", origin.to_str().unwrap(), "rev-parse", "refs/heads/main"],
        );
        assert_eq!(remote_base, expected.base_sha);
    }

    /// A 0-approval `pull_request` rule that allows squash is the repository's
    /// required workflow: Zen must land through GitHub's PR merge instead of
    /// refusing on the mere presence of a ruleset.
    #[test]
    fn satisfiable_pull_request_rule_lands_via_github_pr_merge() {
        let _lock = crate::test_lock::acquire();
        let (base, origin, worktree) = setup_repo(true);
        let reviewed_head = task_branch_head(&worktree);
        let expected = pinned_pr_identity(&worktree, &reviewed_head);
        let stub = tempfile::tempdir().unwrap();
        let (log, _pr_base) = install_pr_merge_stub(stub.path(), &expected, false);
        std::fs::write(
            stub.path().join("rules.json"),
            r#"[{"type":"deletion"},{"type":"non_fast_forward"},
                {"type":"pull_request","parameters":{
                    "required_approving_review_count":0,
                    "require_code_owner_review":false,
                    "allowed_merge_methods":["merge","squash","rebase"]}}]"#,
        )
        .unwrap();
        let outcome = {
            let _env = EnvGuard::install(stub.path());
            pr_merge(&ci_project(base.path(), &worktree), 379, &expected).unwrap()
        };
        // GitHub authored the squash commit; Zen surfaces its recorded SHA.
        assert_eq!(
            outcome,
            PrMergeOutcome::Merged(Some("pr-merge-commit".to_string()))
        );
        let calls = gh_calls(&log);
        assert!(calls.contains("pr merge 379"), "{calls}");
        assert!(calls.contains("--match-head-commit"), "{calls}");
        assert!(calls.contains(expected.integration_sha.as_str()), "{calls}");
        // The leased direct push must never run on the PR-merge path — GitHub
        // owns the landing, so the base ref is untouched by Zen.
        let remote_base = git_stdout(
            origin.parent().unwrap(),
            &["--git-dir", origin.to_str().unwrap(), "rev-parse", "refs/heads/main"],
        );
        assert_eq!(remote_base, expected.base_sha);
    }

    /// The PR was renamed on GitHub after the candidate was built. A leased push
    /// would land the old name, so GitHub squashes the same graded head under the
    /// new one. The other landing tests cover a title that is still the same.
    #[test]
    fn a_pr_renamed_on_github_lands_under_its_new_title() {
        let _lock = crate::test_lock::acquire();
        let (base, origin, worktree) = setup_repo(true);
        let expected = pinned_pr_identity(&worktree, &task_branch_head(&worktree));
        let stub = tempfile::tempdir().unwrap();
        let (log, _pr_base) = install_pr_merge_stub(stub.path(), &expected, false);
        std::fs::write(stub.path().join("pr-title"), "A title someone typed\n").unwrap();
        let outcome = {
            let _env = EnvGuard::install(stub.path());
            pr_merge(&ci_project(base.path(), &worktree), 379, &expected).unwrap()
        };
        assert_eq!(outcome, PrMergeOutcome::Merged(Some("pr-merge-commit".to_string())));
        let calls = gh_calls(&log);
        assert!(
            calls.contains(&format!(
                "--subject A title someone typed (#379) --match-head-commit {}",
                expected.integration_sha
            )),
            "{calls}"
        );
        assert!(!calls.contains("pr edit"), "{calls}");
        let remote_base = git_stdout(
            origin.parent().unwrap(),
            &["--git-dir", origin.to_str().unwrap(), "rev-parse", "refs/heads/main"],
        );
        assert_eq!(remote_base, expected.base_sha, "Zen pushed the candidate itself");
    }

    /// `deletion` / `non_fast_forward` rules alone never require a PR: Zen keeps
    /// the cryptographically pinned leased push.
    #[test]
    fn deletion_and_non_fast_forward_rules_alone_keep_leased_push() {
        let _lock = crate::test_lock::acquire();
        let (base, origin, worktree) = setup_repo(true);
        let reviewed_head = task_branch_head(&worktree);
        let expected = pinned_pr_identity(&worktree, &reviewed_head);
        let stub = tempfile::tempdir().unwrap();
        let (log, _pr_base) = install_pr_merge_stub(stub.path(), &expected, false);
        std::fs::write(
            stub.path().join("rules.json"),
            r#"[{"type":"deletion"},{"type":"non_fast_forward"}]"#,
        )
        .unwrap();
        let outcome = {
            let _env = EnvGuard::install(stub.path());
            pr_merge(&ci_project(base.path(), &worktree), 379, &expected).unwrap()
        };
        assert_eq!(
            outcome,
            PrMergeOutcome::Merged(Some(expected.integration_sha.clone()))
        );
        let calls = gh_calls(&log);
        assert!(!calls.contains("pr merge"), "{calls}");
        let landed = git_stdout(
            origin.parent().unwrap(),
            &["--git-dir", origin.to_str().unwrap(), "rev-parse", "refs/heads/main"],
        );
        assert_eq!(landed, expected.integration_sha);
    }

    /// Genuinely blocking ruleset parameters keep the refusal, and the error
    /// names the exact offending rule.
    #[test]
    fn blocking_ruleset_parameters_refuse_and_name_the_rule() {
        let _lock = crate::test_lock::acquire();
        let cases: [(&str, &str); 3] = [
            (
                r#"[{"type":"pull_request","parameters":{"required_approving_review_count":1}}]"#,
                "1 approving review",
            ),
            (
                r#"[{"type":"pull_request","parameters":{
                    "required_approving_review_count":0,
                    "allowed_merge_methods":["merge","rebase"]}}]"#,
                "does not allow the `squash`",
            ),
            (r#"[{"type":"merge_queue"}]"#, "merge queue"),
        ];
        for (rules_json, needle) in cases {
            let (base, origin, worktree) = setup_repo(true);
            let reviewed_head = task_branch_head(&worktree);
            let expected = pinned_pr_identity(&worktree, &reviewed_head);
            let stub = tempfile::tempdir().unwrap();
            install_pr_merge_stub(stub.path(), &expected, false);
            std::fs::write(stub.path().join("rules.json"), rules_json).unwrap();
            let error = {
                let _env = EnvGuard::install(stub.path());
                pr_merge(&ci_project(base.path(), &worktree), 379, &expected)
                    .unwrap_err()
                    .to_string()
            };
            assert!(error.contains(needle), "expected `{needle}` in: {error}");
            assert!(error.contains("No code was landed"), "{error}");
            let remote_base = git_stdout(
                origin.parent().unwrap(),
                &["--git-dir", origin.to_str().unwrap(), "rev-parse", "refs/heads/main"],
            );
            assert_eq!(remote_base, expected.base_sha, "case: {needle}");
        }
    }

    #[test]
    fn ci_watch_grades_required_checks_in_one_reviewed_head_snapshot() {
        let _lock = crate::test_lock::acquire();
        let (base, _origin, worktree) = setup_repo(false);
        let reviewed_head = task_branch_head(&worktree);
        let stub = tempfile::tempdir().unwrap();
        let log =
            install_ci_watch_stub(stub.path(), &reviewed_head, &reviewed_head, 1, false, false);
        let identity = ci_identity(&reviewed_head);

        let result = {
            let _env = EnvGuard::install(stub.path());
            ci_watch(
                &ci_project(base.path(), &worktree),
                379,
                &identity,
                crate::TEST_WAIT,
            )
        };

        assert_eq!(result.unwrap(), CiVerdict::Green);
        let calls = gh_calls(&log);
        let lines: Vec<_> = calls.lines().collect();
        assert!(lines[0].starts_with("repo view "), "{calls}");
        assert_eq!(
            &lines[1..],
            ["api graphql --hostname github.com"],
            "the atomic head, requiredness, and check snapshot must be the green authority"
        );
    }

    #[test]
    fn ci_watch_zero_checks_binds_clean_merge_state_to_reviewed_head() {
        let _lock = crate::test_lock::acquire();
        let (base, _origin, worktree) = setup_repo(false);
        let reviewed_head = task_branch_head(&worktree);
        let stub = tempfile::tempdir().unwrap();
        let log =
            install_ci_watch_stub(stub.path(), &reviewed_head, &reviewed_head, 3, false, true);
        set_ci_watch_empty_rollup(stub.path());
        let identity = ci_identity(&reviewed_head);

        let result = {
            let _env = EnvGuard::install(stub.path());
            ci_watch_with_poll_interval(
                &ci_project(base.path(), &worktree),
                379,
                &identity,
                crate::TEST_WAIT,
                Duration::ZERO,
                Duration::ZERO,
            )
        };

        assert_eq!(result.unwrap(), CiVerdict::Green);
        let calls = gh_calls(&log);
        assert!(
            calls.ends_with("api graphql --hostname github.com\n"),
            "the atomic clean/no-check snapshot must be the final green authority: {calls}"
        );
    }

    #[test]
    fn ci_watch_keeps_waiting_when_only_a_third_party_check_is_attached() {
        // Right after a push, before GitHub creates the head commit's `app-ci`
        // run, the only reported context can be an already-green third-party
        // status on a CLEAN (unprotected) PR. ci-watch must keep waiting, not
        // print green: with a settle grace far longer than the short deadline,
        // the all-passing-but-Actions-free snapshot never settles and the watch
        // times out instead of declaring a premature green.
        let _lock = crate::test_lock::acquire();
        let (base, _origin, worktree) = setup_repo(false);
        let reviewed_head = task_branch_head(&worktree);
        let stub = tempfile::tempdir().unwrap();
        install_ci_watch_third_party_only_stub(stub.path(), &reviewed_head, 379);
        let identity = ci_identity(&reviewed_head);

        let result = {
            let _env = EnvGuard::install(stub.path());
            ci_watch_with_poll_interval(
                &ci_project(base.path(), &worktree),
                379,
                &identity,
                Duration::from_millis(50),
                Duration::ZERO,
                Duration::from_secs(3600),
            )
        };

        assert_eq!(
            result.unwrap(),
            CiVerdict::Timeout,
            "a third-party-only snapshot inside the settle window must keep waiting, not go green"
        );
    }

    #[test]
    fn ci_watch_rejects_non_atomic_paginated_check_rollup() {
        let _lock = crate::test_lock::acquire();
        let (base, _origin, worktree) = setup_repo(false);
        let reviewed_head = task_branch_head(&worktree);
        let stub = tempfile::tempdir().unwrap();
        install_ci_watch_stub(
            stub.path(),
            &reviewed_head,
            &reviewed_head,
            1,
            false,
            false,
        );
        set_ci_watch_paginated_rollup(stub.path());
        let identity = ci_identity(&reviewed_head);

        let result = {
            let _env = EnvGuard::install(stub.path());
            ci_watch(
                &ci_project(base.path(), &worktree),
                379,
                &identity,
                crate::TEST_WAIT,
            )
        };

        let error = result.unwrap_err().to_string();
        assert!(error.contains("more than 100 status contexts"), "{error}");
        assert!(error.contains("non-atomic paginated"), "{error}");
    }

    #[test]
    fn ci_watch_rejects_pr_head_movement_between_polling_iterations() {
        let _lock = crate::test_lock::acquire();
        let (base, _origin, worktree) = setup_repo(false);
        let reviewed_head = task_branch_head(&worktree);
        let moved_head = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
        let stub = tempfile::tempdir().unwrap();
        let log = install_ci_watch_stub(stub.path(), &reviewed_head, moved_head, 1, true, false);
        let identity = ci_identity(&reviewed_head);

        let result = {
            let _env = EnvGuard::install(stub.path());
            ci_watch_with_poll_interval(
                &ci_project(base.path(), &worktree),
                379,
                &identity,
                crate::TEST_WAIT,
                Duration::ZERO,
                Duration::ZERO,
            )
        };

        let err = result.unwrap_err().to_string();
        assert!(err.contains("PR #379 moved during CI watch"), "{err}");
        assert!(err.contains(&reviewed_head), "{err}");
        assert!(err.contains(moved_head), "{err}");
        assert!(err.contains("refusing to report checks"), "{err}");
        let calls = gh_calls(&log);
        assert_eq!(
            calls.matches("api graphql --hostname github.com").count(),
            2
        );
    }

    #[test]
    fn ci_watch_fallback_rejects_head_movement_before_returning_green() {
        let _lock = crate::test_lock::acquire();
        let (base, _origin, worktree) = setup_repo(false);
        let reviewed_head = task_branch_head(&worktree);
        let moved_head = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
        let stub = tempfile::tempdir().unwrap();
        let log = install_ci_watch_stub(stub.path(), &reviewed_head, moved_head, 1, true, true);
        let identity = ci_identity(&reviewed_head);

        let result = {
            let _env = EnvGuard::install(stub.path());
            ci_watch_with_poll_interval(
                &ci_project(base.path(), &worktree),
                379,
                &identity,
                crate::TEST_WAIT,
                Duration::ZERO,
                Duration::ZERO,
            )
        };

        let err = result.unwrap_err().to_string();
        assert!(err.contains("PR #379 moved during CI watch"), "{err}");
        assert!(err.contains(&reviewed_head), "{err}");
        assert!(err.contains(moved_head), "{err}");
        let calls = gh_calls(&log);
        assert_eq!(
            calls.matches("api graphql --hostname github.com").count(),
            2,
            "each fallback poll must atomically bind checks to its head: {calls}"
        );
    }

    #[test]
    fn ci_watch_does_not_substitute_optional_duplicate_for_required_check() {
        let _lock = crate::test_lock::acquire();
        let (base, _origin, worktree) = setup_repo(false);
        let reviewed_head = task_branch_head(&worktree);
        let stub = tempfile::tempdir().unwrap();
        let log = install_ci_watch_aba_stub(stub.path(), &reviewed_head);
        let identity = ci_identity(&reviewed_head);

        let result = {
            let _env = EnvGuard::install(stub.path());
            ci_watch_with_poll_interval(
                &ci_project(base.path(), &worktree),
                379,
                &identity,
                Duration::ZERO,
                Duration::ZERO,
                Duration::ZERO,
            )
        };

        assert_eq!(result.unwrap(), CiVerdict::Timeout);
        let calls = gh_calls(&log);
        assert_eq!(
            calls.matches("api graphql --hostname github.com").count(),
            1,
            "the pending required row must outweigh the same-name optional pass: {calls}"
        );
    }

    /// A `gh` stub that, unlike [`install_ci_watch_stub`], also answers `gh pr
    /// list`, returning one open PR (`pr`) whose atomic snapshot is a single green
    /// required check bound to `head`.
    fn install_open_green_pr_stub(stub_home: &Path, head: &str, pr: u64) -> PathBuf {
        let bin = stub_home.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let log_file = stub_home.join("gh.log");
        let snapshot_file = stub_home.join("snapshot.json");
        let snapshot = serde_json::json!({
            "data": { "repository": {
                "id": ORIGIN_REPOSITORY_ID,
                "pullRequest": {
                    "state": "OPEN",
                    "baseRefName": "main",
                    "baseRefOid": CI_BASE_SHA,
                    "headRefOid": head,
                    "headRepository": { "id": ORIGIN_REPOSITORY_ID },
                    "mergeStateStatus": "CLEAN",
                    "commits": { "nodes": [{ "commit": {
                        "oid": head,
                        "statusCheckRollup": { "contexts": {
                            "totalCount": 1,
                            "pageInfo": { "hasNextPage": false },
                            "nodes": [{
                                "__typename": "CheckRun",
                                "name": "build",
                                "status": "COMPLETED",
                                "conclusion": "SUCCESS",
                                "detailsUrl": "https://example/build",
                                "isRequired": true,
                            }],
                        }},
                    }}]},
                },
            }},
        });
        std::fs::write(&snapshot_file, serde_json::to_vec(&snapshot).unwrap()).unwrap();
        let q = shelbi_agent::shell_escape;
        let script = format!(
            r#"#!/bin/sh
case "$1 $2" in
  "api graphql") printf 'api graphql --hostname %s\n' "$4" >> {log} ;;
  *) printf '%s\n' "$*" >> {log} ;;
esac
case "$1 $2" in
  "repo view")
    printf '%s\n' {origin_repository_id} {origin_repository_name} {origin_repository_url}
    ;;
  "pr list")
    printf '%s\n' {pr}
    ;;
  "api graphql")
    cat {snapshot}
    printf '\n'
    ;;
  *)
    printf 'unexpected gh invocation: %s\n' "$*" >&2
    exit 64
    ;;
esac
"#,
            log = q(&log_file.to_string_lossy()),
            snapshot = q(&snapshot_file.to_string_lossy()),
            pr = q(&pr.to_string()),
            origin_repository_id = q(ORIGIN_REPOSITORY_ID),
            origin_repository_name = q(ORIGIN_REPOSITORY_NAME),
            origin_repository_url = q("https://github.com/example/repo"),
        );
        let gh = bin.join("gh");
        shelbi_state::test_support::write_executable(&gh, script);
        std::fs::write(
            stub_home.join(".profile"),
            format!("export PATH=\"{}:$PATH\"\n", crate::test_lock::sh_path(&bin)),
        )
        .unwrap();
        log_file
    }

    /// A `gh` stub whose atomic snapshot is the premature-green
    /// shape: an unprotected PR (no required checks) whose only reported context
    /// is an already-green third-party status — no GitHub Actions run has
    /// attached to the head yet. CLEAN merge state, exactly as GitHub reports in
    /// the seconds after a force-push.
    fn install_ci_watch_third_party_only_stub(stub_home: &Path, head: &str, pr: u64) -> PathBuf {
        let bin = stub_home.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let log_file = stub_home.join("gh.log");
        let snapshot_file = stub_home.join("snapshot.json");
        let snapshot = serde_json::json!({
            "data": { "repository": {
                "id": ORIGIN_REPOSITORY_ID,
                "pullRequest": {
                    "state": "OPEN",
                    "baseRefName": "main",
                    "baseRefOid": CI_BASE_SHA,
                    "headRefOid": head,
                    "headRepository": { "id": ORIGIN_REPOSITORY_ID },
                    "mergeStateStatus": "CLEAN",
                    "commits": { "nodes": [{ "commit": {
                        "oid": head,
                        "statusCheckRollup": { "contexts": {
                            "totalCount": 1,
                            "pageInfo": { "hasNextPage": false },
                            "nodes": [{
                                "__typename": "StatusContext",
                                "context": "Vercel Preview Comments",
                                "state": "SUCCESS",
                                "targetUrl": "https://example/vercel",
                                "isRequired": false,
                            }],
                        }},
                    }}]},
                },
            }},
        });
        std::fs::write(&snapshot_file, serde_json::to_vec(&snapshot).unwrap()).unwrap();
        let q = shelbi_agent::shell_escape;
        let script = format!(
            r#"#!/bin/sh
case "$1 $2" in
  "api graphql") printf 'api graphql --hostname %s\n' "$4" >> {log} ;;
  *) printf '%s\n' "$*" >> {log} ;;
esac
case "$1 $2" in
  "repo view")
    printf '%s\n' {origin_repository_id} {origin_repository_name} {origin_repository_url}
    ;;
  "pr list")
    printf '%s\n' {pr}
    ;;
  "api graphql")
    cat {snapshot}
    printf '\n'
    ;;
  *)
    printf 'unexpected gh invocation: %s\n' "$*" >&2
    exit 64
    ;;
esac
"#,
            log = q(&log_file.to_string_lossy()),
            snapshot = q(&snapshot_file.to_string_lossy()),
            pr = q(&pr.to_string()),
            origin_repository_id = q(ORIGIN_REPOSITORY_ID),
            origin_repository_name = q(ORIGIN_REPOSITORY_NAME),
            origin_repository_url = q("https://github.com/example/repo"),
        );
        let gh = bin.join("gh");
        shelbi_state::test_support::write_executable(&gh, script);
        std::fs::write(
            stub_home.join(".profile"),
            format!("export PATH=\"{}:$PATH\"\n", crate::test_lock::sh_path(&bin)),
        )
        .unwrap();
        log_file
    }

    /// The line `gh` fails with once the hourly limit is spent.
    fn rate_limited(reset_at: i64) -> Output {
        use std::os::unix::process::ExitStatusExt;
        Output {
            status: std::process::ExitStatus::from_raw(1 << 8),
            stdout: Vec::new(),
            stderr: format!("gh: API rate limit exceeded\nx-ratelimit-reset: {reset_at}\n").into_bytes(),
        }
    }

    /// Run a `ci-watch` against a GitHub that refuses the second call it gets
    /// (the first is the repository lookup) until `reset_in` seconds from now,
    /// and shows a green PR from then on. Returns the result, what the watch
    /// said, and the request log.
    fn ci_watch_through_a_rate_limit(
        reset_in: i64,
        timeout: Duration,
    ) -> (Result<CiVerdict>, Vec<String>, String) {
        let (base, _origin, worktree) = setup_repo(false);
        let head = task_branch_head(&worktree);
        let stub = tempfile::tempdir().unwrap();
        install_ci_watch_stub(stub.path(), &head, &head, 1, false, false);
        let reset_at = chrono::Utc::now().timestamp() + reset_in;
        let green = std::fs::read(stub.path().join("first-pass.json")).unwrap();
        let mut calls = 0;
        let _gh = crate::git::fake_gh::install(move |_| {
            calls += 1;
            let refused = rate_limited(reset_at);
            let stdout = match calls {
                1 => format!("{ORIGIN_REPOSITORY_ID}\n{ORIGIN_REPOSITORY_NAME}\nhttps://github.com/example/repo\n").into_bytes(),
                2 => return refused,
                _ if chrono::Utc::now().timestamp() < reset_at => panic!("asked again before the reset"),
                _ => green.clone(),
            };
            Output { status: Default::default(), stdout, stderr: Vec::new() }
        });
        let _env = EnvGuard::install(stub.path());
        shelbi_state::set_test_park_side_effects(true);
        let said = std::cell::RefCell::new(Vec::new());
        let result = poll_ci_until_verdict(
            &ci_project(base.path(), &worktree),
            379,
            &ci_identity(&head),
            timeout,
            Duration::ZERO,
            Duration::ZERO,
            &|line| said.borrow_mut().push(line.to_string()),
        );
        shelbi_state::set_test_park_side_effects(false);
        let log = std::fs::read_to_string(stub.path().join("shelbi-home/gh-requests.log")).unwrap();
        (result, said.into_inner(), log)
    }

    #[test]
    fn ci_watch_waits_out_a_rate_limit_that_resets_before_its_deadline() {
        let _lock = crate::test_lock::acquire();
        let (result, said, log) = ci_watch_through_a_rate_limit(4, Duration::from_secs(60));
        assert_eq!(result.unwrap(), CiVerdict::Green);
        assert_eq!(said.len(), 1, "{said:?}");
        assert!(said[0].starts_with("GitHub's rate limit is spent. Waiting until "), "{said:?}");
        let outcomes: Vec<&str> = log.lines().filter_map(|l| l.split_once("caller=")).map(|(_, l)| l).collect();
        assert_eq!(outcomes, ["repo-view outcome=ok", "ci-watch outcome=err:ratelimit", "ci-watch outcome=ok"]);
    }

    #[test]
    fn ci_watch_fails_at_once_on_a_rate_limit_that_outlasts_its_deadline() {
        let _lock = crate::test_lock::acquire();
        let started = Instant::now();
        let (result, said, _) = ci_watch_through_a_rate_limit(1800, Duration::from_secs(60));
        let error = result.unwrap_err().to_string();
        assert!(error.contains("rate limit exceeded"), "{error}");
        assert!(said[0].contains("past this watch's timeout"), "{said:?}");
        assert!(started.elapsed() < Duration::from_secs(30));
    }

    /// The GitHub-merge-reconcile transition lines currently in the test
    /// `events.log`. Must be called while the `EnvGuard`'s `SHELBI_HOME` is in
    /// scope so the path resolves to the hermetic home.
    fn reconcile_event_lines() -> Vec<String> {
        let path = shelbi_state::events_log_path().unwrap();
        std::fs::read_to_string(&path)
            .unwrap_or_default()
            .lines()
            .filter(|line| line.contains("reason=poller:github-merge-reconcile"))
            .map(str::to_string)
            .collect()
    }

    /// A merged PR the injected evidence resolver can hand back. `head` is a
    /// placeholder; containment / time-guard tests set `head`, `merged_at`, and
    /// the evidence's `branch_tip` / `tip_in_pr_head` explicitly.
    fn merged_pr(pr: u64, sha: Option<&str>) -> MergedPr {
        MergedPr {
            pr,
            sha: sha.map(str::to_string),
            base: "main".into(),
            head: "mergedhead0000".into(),
            merged_at: None,
        }
    }

    #[test]
    fn github_merge_reconcile_advances_review_task_when_pr_merged_on_github() {
        let _lock = crate::test_lock::acquire();
        let home = tempfile::tempdir().unwrap();
        let project = project(home.path());

        let (column_after, events, reconciled) = {
            let _env = EnvGuard::install(home.path());
            // `task()` sits in the `review` column (Handoff) with an explicit
            // `branch:` of TASK_BRANCH and no workflow (→ default workflow,
            // whose review→done fires the merge bar via the legacy convention).
            shelbi_state::save_task(PROJECT_NAME, &task(), "").unwrap();

            let candidates = github_merge_reconcile_candidates(&project).unwrap();
            assert_eq!(
                candidates.len(),
                1,
                "the in-review task must be the single reconcile candidate"
            );
            // Inject a merged PR — no gh / GitHub touched. The branch is gone
            // (merged and deleted), so there is no un-integrated tip to protect
            // and the pass finalizes exactly as before.
            let reconciled = reconcile_candidates_with(&project, candidates, |cand| {
                assert_eq!(cand.branch, TASK_BRANCH, "lookup must key off the task branch");
                Ok(Some(MergeEvidence {
                    merged: merged_pr(236, Some("abc1234def")),
                    branch_tip: None,
                    tip_in_pr_head: true,
                }))
            })
            .unwrap();

            let column_after = shelbi_state::load_task(PROJECT_NAME, &task().id)
                .unwrap()
                .task
                .column;
            (column_after, reconcile_event_lines(), reconciled)
        };

        assert_eq!(
            column_after.as_str(),
            "done",
            "a merged-on-GitHub review task must land in done"
        );
        assert_eq!(reconciled.len(), 1, "one task must be reported reconciled");
        assert_eq!(reconciled[0].task_id, task().id);
        assert_eq!(reconciled[0].pr, 236);
        assert_eq!(reconciled[0].merge_commit.as_deref(), Some("abc1234def"));

        assert_eq!(
            events.len(),
            1,
            "exactly one reconcile transition must be emitted: {events:?}"
        );
        let line = &events[0];
        assert!(line.contains("review -> done"), "wrong move: {line}");
        assert!(
            line.contains("reason=poller:github-merge-reconcile"),
            "missing distinct reason: {line}"
        );
        assert!(line.contains("to_category=done"), "wrong to_category: {line}");
        assert!(line.contains(" pr=236 "), "missing pr token: {line}");
        assert!(line.contains("sha=abc1234def"), "missing sha token: {line}");
    }

    #[test]
    fn github_merge_reconcile_leaves_open_or_unmerged_pr_in_review() {
        let _lock = crate::test_lock::acquire();
        let home = tempfile::tempdir().unwrap();
        let project = project(home.path());

        let (column_after, events, reconciled) = {
            let _env = EnvGuard::install(home.path());
            shelbi_state::save_task(PROJECT_NAME, &task(), "").unwrap();
            let candidates = github_merge_reconcile_candidates(&project).unwrap();
            // No merged PR (open / closed-unmerged / none) → the resolver yields None.
            let reconciled =
                reconcile_candidates_with(&project, candidates, |_cand| Ok(None)).unwrap();
            let column_after = shelbi_state::load_task(PROJECT_NAME, &task().id)
                .unwrap()
                .task
                .column;
            (column_after, reconcile_event_lines(), reconciled)
        };

        assert!(reconciled.is_empty(), "nothing should be reconciled");
        assert_eq!(
            column_after,
            Column::review(),
            "a task with no merged PR must stay in review"
        );
        assert!(
            events.is_empty(),
            "no reconcile transition may be emitted: {events:?}"
        );
    }

    #[test]
    fn github_merge_reconcile_is_a_noop_when_no_review_task() {
        let _lock = crate::test_lock::acquire();
        let (base, _origin, worktree) = setup_repo(false);
        let stub = tempfile::tempdir().unwrap();
        // A fully-capable stub: if the pass ever shells out, its log is
        // non-empty. The empty-log assertion proves the no-candidate early
        // return runs *before* any gh work (locate_hub_workdir / repo lookup).
        let log = install_open_green_pr_stub(stub.path(), &task_branch_head(&worktree), 236);
        let project = ci_project(base.path(), &worktree);

        let (reconciled, gh) = {
            let _env = EnvGuard::install(stub.path());
            // A task NOT in a handoff status → no reconcile candidate.
            let mut not_in_review = task();
            not_in_review.column = Column::in_progress();
            shelbi_state::save_task(PROJECT_NAME, &not_in_review, "").unwrap();

            let reconciled = github_merge_reconcile(&project).unwrap();
            (reconciled, gh_calls(&log))
        };

        assert!(reconciled.is_empty(), "nothing to reconcile: {reconciled:?}");
        assert!(
            gh.is_empty(),
            "the no-candidate early return must precede any gh call: {gh}"
        );
    }

    #[test]
    fn github_merge_reconcile_leaves_reused_branch_with_stale_pr_in_review() {
        // The motivating bug: an issue reopened and re-dispatched on the SAME
        // branch. The branch's old, already-merged PR is still on GitHub, but
        // the branch now points at a fresh tip the old PR head does not contain
        // — the new work was never merged. The card must stay in review rather
        // than be moved to done against the stale PR.
        let _lock = crate::test_lock::acquire();
        let home = tempfile::tempdir().unwrap();
        let project = project(home.path());

        let (column_after, events, reconciled) = {
            let _env = EnvGuard::install(home.path());
            shelbi_state::save_task(PROJECT_NAME, &task(), "").unwrap();
            let candidates = github_merge_reconcile_candidates(&project).unwrap();
            // Old merged PR head != the branch's current (fresh, un-merged) tip,
            // and that tip is NOT contained in the old head.
            let reconciled = reconcile_candidates_with(&project, candidates, |_cand| {
                Ok(Some(MergeEvidence {
                    merged: merged_pr(1515, Some("f670320acafe")),
                    branch_tip: Some("28baf5b2new0".into()),
                    tip_in_pr_head: false,
                }))
            })
            .unwrap();
            let column_after = shelbi_state::load_task(PROJECT_NAME, &task().id)
                .unwrap()
                .task
                .column;
            (column_after, reconcile_event_lines(), reconciled)
        };

        assert!(
            reconciled.is_empty(),
            "a stale PR on a reused branch must not reconcile: {reconciled:?}"
        );
        assert_eq!(
            column_after,
            Column::review(),
            "the re-dispatched task must stay in review"
        );
        assert!(
            events.is_empty(),
            "no reconcile transition may be emitted for a stale PR: {events:?}"
        );
    }

    #[test]
    fn github_merge_reconcile_leaves_pr_merged_before_handoff_in_review() {
        // Even when the branch tip IS contained in the merged PR head (a reused
        // branch not yet re-committed, say), a PR that merged BEFORE the task's
        // latest handoff into review belongs to a previous cycle and must not
        // finalize the new one — the time guard, independent of containment.
        let _lock = crate::test_lock::acquire();
        let home = tempfile::tempdir().unwrap();
        let project = project(home.path());
        let now = chrono::Utc::now();

        let (column_after, events, reconciled) = {
            let _env = EnvGuard::install(home.path());
            // Hand the task off "now"; the PR merged a day earlier.
            let mut t = task();
            t.updated_at = now;
            shelbi_state::save_task(PROJECT_NAME, &t, "").unwrap();
            let candidates = github_merge_reconcile_candidates(&project).unwrap();

            let reconciled = reconcile_candidates_with(&project, candidates, |_cand| {
                let mut merged = merged_pr(1515, Some("f670320acafe"));
                merged.head = "oldtip000000".into();
                merged.merged_at = Some(now - chrono::Duration::days(1));
                Ok(Some(MergeEvidence {
                    merged,
                    // Present and contained — only the time guard can block it.
                    branch_tip: Some("oldtip000000".into()),
                    tip_in_pr_head: true,
                }))
            })
            .unwrap();
            let column_after = shelbi_state::load_task(PROJECT_NAME, &task().id)
                .unwrap()
                .task
                .column;
            (column_after, reconcile_event_lines(), reconciled)
        };

        assert!(
            reconciled.is_empty(),
            "a PR merged before the handoff must not reconcile: {reconciled:?}"
        );
        assert_eq!(
            column_after,
            Column::review(),
            "a task whose merged PR predates the handoff must stay in review"
        );
        assert!(
            events.is_empty(),
            "no reconcile transition may be emitted: {events:?}"
        );
    }

    #[test]
    fn github_merge_reconcile_advances_when_present_tip_is_in_a_fresh_merge() {
        // The out-of-band merge the pass exists for, with the branch NOT
        // deleted: the current tip equals the merged PR head and the merge is
        // newer than the handoff. Both stale-PR guards pass → finalize. Guards
        // the time guard against over-blocking the legitimate finalize.
        let _lock = crate::test_lock::acquire();
        let home = tempfile::tempdir().unwrap();
        let project = project(home.path());
        let now = chrono::Utc::now();

        let (column_after, reconciled) = {
            let _env = EnvGuard::install(home.path());
            let mut t = task();
            t.updated_at = now;
            shelbi_state::save_task(PROJECT_NAME, &t, "").unwrap();
            let candidates = github_merge_reconcile_candidates(&project).unwrap();

            let reconciled = reconcile_candidates_with(&project, candidates, |_cand| {
                let mut merged = merged_pr(236, Some("abc1234def0"));
                merged.head = "livehead0000".into();
                merged.merged_at = Some(now + chrono::Duration::hours(1));
                Ok(Some(MergeEvidence {
                    merged,
                    branch_tip: Some("livehead0000".into()),
                    tip_in_pr_head: true,
                }))
            })
            .unwrap();
            let column_after = shelbi_state::load_task(PROJECT_NAME, &task().id)
                .unwrap()
                .task
                .column;
            (column_after, reconciled)
        };

        assert_eq!(
            column_after.as_str(),
            "done",
            "a fresh out-of-band merge containing the current tip must finalize"
        );
        assert_eq!(reconciled.len(), 1, "one task must be reported reconciled");
        assert_eq!(reconciled[0].pr, 236);
    }

    fn umbrella_workflow() -> Workflow {
        // A human-review-only umbrella: same statuses as the shipped task
        // workflow, but the review→done edge fires NO merge — a human does the
        // umbrella integration, so Shelbi must not auto-advance it.
        let mut wf = shelbi_core::task_workflow();
        wf.name = "app-feature".into();
        if let Some(ts) = wf.transitions.as_mut() {
            for t in ts.iter_mut() {
                if t.from == "review" && t.to == "done" {
                    t.actions.clear();
                }
            }
        }
        wf
    }

    #[test]
    fn auto_reconcile_target_gates_on_the_forward_merge_edge() {
        // Shipped task workflow: review→done fires [PushBranch, Merge] → reconcilable.
        let task_wf = shelbi_core::task_workflow();
        assert_eq!(
            auto_reconcile_target(&task_wf, "review"),
            Some(("done".into(), Column::from_status_id("done"))),
            "an auto-merge review track must be reconcilable"
        );
        // Legacy default workflow (no transitions block): the handoff-category
        // convention makes it reconcilable too — the motivating incident's shape.
        assert!(
            auto_reconcile_target(&shelbi_core::default_workflow(), "review").is_some(),
            "a legacy default-workflow review must be reconcilable"
        );
        // Human-review-only umbrella: no merge on review→done → excluded.
        assert_eq!(
            auto_reconcile_target(&umbrella_workflow(), "review"),
            None,
            "a human-review-only umbrella task must never be auto-reconciled"
        );
    }

    /// The whole pinned flow against a real bare origin: the real probe,
    /// `pr-create`, `ci-watch`, and the gated merge a `done` move runs. Only
    /// GitHub is stubbed, and it reads the PR's head and base from the origin,
    /// so moving a commit there moves the PR the way a real push would.
    mod landing {
        use super::*;
        use shelbi_state::zen_flow::{self, ZenFlowPhase};
        use shelbi_state::ZenModeState;

        use crate::transition::{run_gated_merge, GatedMerge};

        const PR: u64 = 379;

        struct Flow {
            _lock: crate::test_lock::Alone,
            _env: EnvGuard,
            stub: tempfile::TempDir,
            log: PathBuf,
            base: tempfile::TempDir,
            origin: PathBuf,
            worktree: PathBuf,
            project: Project,
            probes: std::cell::Cell<u32>,
        }

        fn install_stub(stub_home: &Path, origin: &Path) -> PathBuf {
            let bin = stub_home.join("bin");
            std::fs::create_dir_all(&bin).unwrap();
            let log = stub_home.join("gh.log");
            let q = shelbi_agent::shell_escape;
            let script = format!(
                r#"#!/bin/sh
{json_guard}
printf '%s\n' "$*" >> {log}
head=$(git --git-dir={origin} rev-parse refs/heads/{branch})
base=$(git --git-dir={origin} rev-parse refs/heads/main)
case "$1 $2" in
  "repo view")
    printf '%s\n' {repo_id} {repo_name} https://github.com/example/repo
    ;;
  "pr list")
    case "$*" in
      *"--state open"*) [ -f {closed} ] || echo {pr} ;;
    esac
    ;;
  "pr view")
    case "$*" in
      *mergeCommit*) echo "MERGED feedfacecafebeef" ;;
      *"--json title"*) echo "initial task work" ;;
      *changedFiles*) if [ -f {empty_diff} ]; then echo 0; else echo 1; fi ;;
      *baseRefName*) echo main ;;
    esac
    ;;
  "pr merge") ;;
  "api graphql")
    case "$*" in
      *ShelbiPrIdentity*)
        printf '%s\n' "$head" {branch} main "$base" {repo_id} {repo_name}
        ;;
      *ShelbiCiSnapshot*)
        conclusion=SUCCESS
        [ -f {failing} ] && conclusion=FAILURE
        printf '{{"data":{{"repository":{{"id":"%s","pullRequest":{{"state":"OPEN","baseRefName":"main","baseRefOid":"%s","headRefOid":"%s","headRepository":{{"id":"%s"}},"mergeStateStatus":"CLEAN","commits":{{"nodes":[{{"commit":{{"oid":"%s","statusCheckRollup":{{"contexts":{{"totalCount":1,"pageInfo":{{"hasNextPage":false}},"nodes":[{{"__typename":"CheckRun","name":"build","status":"COMPLETED","conclusion":"%s","detailsUrl":"https://example/build","isRequired":true}}]}}}}}}}}]}}}}}}}}}}\n' \
          {repo_id} "$base" "$head" {repo_id} "$head" "$conclusion"
        ;;
      *) echo "unexpected gh graphql: $*" >&2; exit 64 ;;
    esac
    ;;
  *) echo "unexpected gh: $*" >&2; exit 64 ;;
esac
"#,
                json_guard = gh_json_field_guard(),
                log = q(&log.to_string_lossy()),
                origin = q(&origin.to_string_lossy()),
                branch = q(TASK_BRANCH),
                repo_id = q(ORIGIN_REPOSITORY_ID),
                repo_name = q(ORIGIN_REPOSITORY_NAME),
                closed = q(&stub_home.join("pr-closed").to_string_lossy()),
                failing = q(&stub_home.join("ci-failing").to_string_lossy()),
                empty_diff = q(&stub_home.join("pr-empty-diff").to_string_lossy()),
                pr = PR,
            );
            let gh = bin.join("gh");
            shelbi_state::test_support::write_executable(&gh, script);
            std::fs::write(
                stub_home.join(".profile"),
                format!("export PATH=\"{}:$PATH\"\n", crate::test_lock::sh_path(&bin)),
            )
            .unwrap();
            log
        }

        impl Flow {
            /// A task in review with Zen on. `stale_base` lands a commit on
            /// main first, so the probe has to rebase and the local task ref
            /// ends up apart from anything on origin.
            fn new(stale_base: bool) -> Flow {
                let lock = crate::test_lock::acquire();
                let (base, origin, worktree) = setup_repo(true);
                // Handoff released the branch; the slot no longer holds it.
                run_git(&worktree, &["checkout", "-q", "--detach"]);
                if stale_base {
                    advance_origin_main_with_base_fix(base.path(), &origin);
                }
                // The hub checkout `ci-watch` and `merge` run from.
                run_git(base.path(), &["init", "-q", "-b", "main"]);
                run_git(base.path(), &["remote", "add", "origin", origin.to_str().unwrap()]);

                let stub = tempfile::tempdir().unwrap();
                let log = install_stub(stub.path(), &origin);
                let env = EnvGuard::install(stub.path());
                let mut project = project(base.path());
                project.zen.checks.local = vec!["true".into()];
                let flow = Flow {
                    _lock: lock,
                    _env: env,
                    stub,
                    log,
                    base,
                    origin,
                    worktree,
                    project,
                    probes: std::cell::Cell::new(0),
                };
                flow.set_zen(ZenModeState::On);
                flow
            }

            fn set_zen(&self, zen_mode: ZenModeState) {
                let mut state = shelbi_state::read_state(PROJECT_NAME).unwrap();
                state.zen_mode = zen_mode;
                shelbi_state::write_state(PROJECT_NAME, &state).unwrap();
            }

            /// Probe the branch as it stands. Every probe commits under a name
            /// of its own, so its integration commit has an id of its own. Git
            /// keeps time in whole seconds, and two probes of one branch within
            /// a second would otherwise build the same commit.
            fn probe(&self) -> PinnedPrIdentity {
                self.probes.set(self.probes.get() + 1);
                let name = format!("Test, probe {}", self.probes.get());
                run_git(&self.worktree, &["config", "user.name", &name]);
                let report = probe_in_workflow(
                    &self.project,
                    None,
                    &task(),
                    TASK_BRANCH,
                    RebasePolicy::RebaseOntoDefault,
                )
                .unwrap();
                report_identity(&report)
            }

            fn publish(&self, identity: &PinnedPrIdentity) {
                let pr =
                    pr_create_at_head(&self.project, PROJECT_NAME, &task(), "body", identity).unwrap();
                assert_eq!(pr, PR);
            }

            fn watch(&self, identity: &PinnedPrIdentity) -> CiVerdict {
                ci_watch_with_poll_interval(
                    &self.project,
                    PR,
                    identity,
                    Duration::from_secs(30),
                    Duration::from_millis(1),
                    Duration::ZERO,
                )
                .unwrap()
            }

            /// Everything the orchestrator does before it moves the card.
            fn run_to_green(&self) -> PinnedPrIdentity {
                let identity = self.probe();
                self.publish(&identity);
                assert_eq!(self.watch(&identity), CiVerdict::Green);
                identity
            }

            /// What moving the card to `done` runs.
            fn move_to_done(&self, actions: &str) -> Result<Option<GatedMerge>> {
                let workflow = Workflow::from_yaml_str(&format!(
                    r#"
name: default
statuses:
  - {{ id: review, name: Review, category: handoff, owner: user, agent: orchestrator }}
  - {{ id: done,   name: Done,   category: done,    owner: user }}
transitions:
  - {{ from: review, to: done, actions: [{actions}] }}
"#
                ))
                .unwrap();
                run_gated_merge(
                    &self.project,
                    PROJECT_NAME,
                    &task(),
                    "body",
                    &workflow,
                    "review",
                    "done",
                    "cli",
                )
            }

            fn phase(&self) -> Option<ZenFlowPhase> {
                zen_flow::load(PROJECT_NAME, &task().id)
                    .unwrap()
                    .map(|record| record.phase)
            }

            fn merge_calls(&self) -> Vec<String> {
                gh_calls(&self.log)
                    .lines()
                    .filter(|line| line.starts_with("pr merge"))
                    .map(str::to_string)
                    .collect()
            }

            /// Push a commit onto `branch` on the origin, from outside the flow.
            fn push_to_origin(&self, branch: &str) {
                let clone = self.base.path().join("outside-push");
                let _ = std::fs::remove_dir_all(&clone);
                run_git(
                    self.base.path(),
                    &["clone", "-q", self.origin.to_str().unwrap(), clone.to_str().unwrap()],
                );
                run_git(&clone, &["config", "user.email", "test@example.com"]);
                run_git(&clone, &["config", "user.name", "Test"]);
                run_git(&clone, &["checkout", "-q", branch]);
                std::fs::write(clone.join("outside.txt"), "not graded\n").unwrap();
                run_git(&clone, &["add", "outside.txt"]);
                run_git(&clone, &["commit", "-q", "-m", "outside push"]);
                run_git(&clone, &["push", "-q", "origin", branch]);
            }

            fn origin_main(&self) -> String {
                git_stdout(
                    self.origin.parent().unwrap(),
                    &["--git-dir", self.origin.to_str().unwrap(), "rev-parse", "refs/heads/main"],
                )
            }

            /// The move refused for `expected` and nothing reached the base.
            fn assert_refused(&self, actions: &str, expected: &str) {
                let main_before = self.origin_main();
                let error = self
                    .move_to_done(actions)
                    .expect_err("the done move must refuse")
                    .to_string();
                assert!(error.contains("refusing to land"), "{error}");
                assert!(error.contains(expected), "{error}");
                assert!(self.merge_calls().is_empty(), "{:?}", self.merge_calls());
                assert_eq!(self.origin_main(), main_before, "nothing may reach the base");
            }
        }

        #[test]
        fn a_green_flow_lands_pinned_to_the_graded_commit_with_no_extra_flags() {
            let flow = Flow::new(false);
            let identity = flow.probe();

            let record = zen_flow::load(PROJECT_NAME, &task().id).unwrap().unwrap();
            assert_eq!(record.phase, ZenFlowPhase::Probed);
            assert_eq!(record.integration_sha.as_deref(), Some(identity.integration_sha.as_str()));
            assert_eq!(record.base_sha, identity.base_sha);
            assert_eq!(record.head_sha, identity.head_sha);

            flow.publish(&identity);
            assert_eq!(flow.phase(), Some(ZenFlowPhase::Published { pr: PR }));
            assert_eq!(flow.watch(&identity), CiVerdict::Green);
            assert_eq!(flow.phase(), Some(ZenFlowPhase::CiGreen { pr: PR }));

            flow.move_to_done("merge").unwrap().expect("the edge merges");

            let calls = flow.merge_calls();
            assert_eq!(calls.len(), 1, "{calls:?}");
            assert!(
                calls[0].contains(&format!("--match-head-commit {}", identity.integration_sha)),
                "{calls:?}"
            );
            assert!(calls[0].contains("--repo github.com/example/repo"), "{calls:?}");
            assert_eq!(flow.phase(), None, "landing ends the flow");
        }

        #[test]
        fn a_green_flow_with_an_empty_pr_diff_is_refused_by_the_done_move() {
            let flow = Flow::new(false);
            flow.run_to_green();
            std::fs::write(flow.stub.path().join("pr-empty-diff"), "").unwrap();

            let error = flow
                .move_to_done("merge")
                .expect_err("green CI doesn't make an empty PR mergeable")
                .to_string();

            assert!(error.contains("empty diff"), "{error}");
            assert!(flow.merge_calls().is_empty(), "nothing may merge");
            assert_eq!(
                flow.phase(),
                Some(ZenFlowPhase::CiGreen { pr: PR }),
                "a refusal must leave the flow in place"
            );
        }

        #[test]
        fn a_rebased_flow_lands_through_a_workflow_that_pushes_before_merging() {
            // `[push_branch, merge]` is the edge the Zen prompt describes. After
            // a rebasing probe the local ref is the rebased head and origin holds
            // its squash. They diverge by design, and the push must not fail the
            // move or replace the commit CI graded.
            let flow = Flow::new(true);
            let identity = flow.run_to_green();
            assert_ne!(identity.head_sha, identity.published_head_sha.clone().unwrap());

            flow.move_to_done("push_branch, merge").unwrap().expect("the edge merges");

            assert_eq!(remote_head(&flow.origin), identity.integration_sha);
            let calls = flow.merge_calls();
            assert_eq!(calls.len(), 1, "{calls:?}");
            assert!(calls[0].contains(&identity.integration_sha), "{calls:?}");
        }

        #[test]
        fn a_pr_head_moved_after_green_ci_refuses_the_done_move() {
            let flow = Flow::new(false);
            let identity = flow.run_to_green();

            flow.push_to_origin(TASK_BRANCH);
            assert_ne!(remote_head(&flow.origin), identity.integration_sha);

            flow.assert_refused("merge", "head moved after CI went green");
            assert_eq!(
                flow.phase(),
                Some(ZenFlowPhase::CiGreen { pr: PR }),
                "a refusal keeps the record, so the next try refuses too"
            );
            flow.assert_refused("merge", "head moved after CI went green");
        }

        #[test]
        fn a_reworked_branch_lands_once_its_new_handoff_drops_the_old_pin() {
            // The review bounced a green flow and the worker's fix moved the
            // head. Until the fix hands off, the old pin still refuses.
            let flow = Flow::new(false);
            let graded = flow.run_to_green();
            flow.push_to_origin(TASK_BRANCH);
            flow.assert_refused("merge", "head moved after CI went green");

            // The handoff of the fix ends the earlier version's flow, so the
            // Accept that follows merges like any landing Zen hasn't probed.
            crate::zen_flow::forget_superseded(PROJECT_NAME, &task().id);
            flow.move_to_done("merge").unwrap().expect("the edge merges");

            let calls = flow.merge_calls();
            assert_eq!(calls.len(), 1, "{calls:?}");
            assert!(!calls[0].contains(&graded.integration_sha), "{calls:?}");
        }

        #[test]
        fn a_base_moved_after_green_ci_refuses_the_done_move() {
            let flow = Flow::new(false);
            flow.run_to_green();

            flow.push_to_origin("main");

            flow.assert_refused("merge", "base `main` moved after CI went green");
        }

        #[test]
        fn a_move_before_ci_went_green_is_refused() {
            let flow = Flow::new(false);
            let identity = flow.probe();
            flow.assert_refused("merge", "CI hasn't reported green");

            flow.publish(&identity);
            flow.assert_refused("merge", "CI hasn't reported green");
        }

        #[test]
        fn red_ci_takes_back_an_earlier_green() {
            let flow = Flow::new(false);
            let identity = flow.run_to_green();

            std::fs::write(flow.stub.path().join("ci-failing"), "").unwrap();
            assert!(matches!(flow.watch(&identity), CiVerdict::Red { .. }));

            assert_eq!(flow.phase(), Some(ZenFlowPhase::Published { pr: PR }));
            flow.assert_refused("merge", "CI hasn't reported green");
        }

        #[test]
        fn a_new_probe_takes_back_an_earlier_green() {
            let flow = Flow::new(false);
            let graded = flow.run_to_green();

            let repinned = flow.probe();
            assert_ne!(repinned.integration_sha, graded.integration_sha);

            assert_eq!(flow.phase(), Some(ZenFlowPhase::Probed));
            flow.assert_refused("merge", "CI hasn't reported green");
        }

        #[test]
        fn a_watch_holding_an_older_probes_identity_advances_nothing() {
            let flow = Flow::new(false);
            let older = flow.probe();
            flow.publish(&older);
            let newer = flow.probe();
            assert_ne!(older.integration_sha, newer.integration_sha);

            // The PR still holds the older commit, so CI can grade it green.
            assert_eq!(flow.watch(&older), CiVerdict::Green);

            assert_eq!(flow.phase(), Some(ZenFlowPhase::Probed));
            flow.assert_refused("merge", "CI hasn't reported green");
        }

        #[test]
        fn a_flow_whose_pr_is_gone_does_not_fall_through_to_a_hub_side_merge() {
            let flow = Flow::new(false);
            flow.run_to_green();

            std::fs::write(flow.stub.path().join("pr-closed"), "").unwrap();

            flow.assert_refused("merge", "no longer open");
        }

        #[test]
        fn zen_off_hands_the_merge_back_to_the_human() {
            let flow = Flow::new(false);
            let identity = flow.probe();
            flow.publish(&identity);
            flow.set_zen(ZenModeState::Off);

            flow.move_to_done("merge").unwrap().expect("the edge merges");

            let calls = flow.merge_calls();
            assert_eq!(calls.len(), 1, "{calls:?}");
            assert!(!calls[0].contains("--match-head-commit"), "{calls:?}");
        }

        #[test]
        fn paused_zen_still_pins_a_flow_already_on_the_track() {
            let flow = Flow::new(false);
            let identity = flow.run_to_green();
            flow.set_zen(ZenModeState::Paused);

            flow.move_to_done("merge").unwrap().expect("the edge merges");

            assert!(
                flow.merge_calls()[0].contains(&identity.integration_sha),
                "{:?}",
                flow.merge_calls()
            );
        }

        #[test]
        fn a_task_zen_never_probed_merges_as_it_always_did() {
            let flow = Flow::new(false);

            flow.move_to_done("merge").unwrap().expect("the edge merges");

            let calls = flow.merge_calls();
            assert_eq!(calls.len(), 1, "{calls:?}");
            assert!(!calls[0].contains("--match-head-commit"), "{calls:?}");
        }

        #[test]
        fn the_read_only_preview_probe_leaves_the_flow_alone() {
            let flow = Flow::new(false);
            let preview = || probe(&flow.project, &task(), TASK_BRANCH).unwrap();

            preview();
            assert_eq!(flow.phase(), None, "a preview starts no flow");

            flow.run_to_green();
            preview();
            assert_eq!(flow.phase(), Some(ZenFlowPhase::CiGreen { pr: PR }));
        }
    }
}

// ===========================================================================
// Probe primitives — local checks, conflict, diff size, danger paths
// ===========================================================================

// ---------------------------------------------------------------------------
// Public types

/// Result of one configured shell command, captured verbatim with no
/// pass/fail interpretation. The prompt decides whether a non-zero exit
/// blocks the merge.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct LocalCheck {
    /// The command line as configured in `zen.checks.local` (or its
    /// per-task override). We pass it to `sh -c` verbatim; quoting and
    /// shell metacharacters are the project author's responsibility.
    pub command: String,
    /// Process exit code. `-1` when the runner couldn't return one (e.g.
    /// the process was signalled or `sh` itself failed to launch).
    pub exit_code: i32,
    /// Wall-clock duration in milliseconds.
    pub duration_ms: u64,
    /// Last ~40 lines of combined stdout+stderr. Bounded so probe reports
    /// stay small enough to round-trip through the orchestrator prompt.
    pub output_tail: String,
}

/// Result of a no-touch test merge of `branch` into the project's default
/// branch. Reports whether conflicts would occur and which files are
/// involved; the merge is always aborted (the worktree is read-only from
/// the caller's perspective).
#[derive(Debug, Clone, Default, Serialize, PartialEq, Eq)]
pub struct ConflictProbe {
    pub conflicts: bool,
    pub files: Vec<String>,
}

/// `git diff --shortstat` decomposed into machine-readable fields.
#[derive(Debug, Clone, Default, Serialize, PartialEq, Eq)]
pub struct DiffSize {
    pub files: usize,
    pub lines_added: usize,
    pub lines_removed: usize,
}

/// The probed branch head's commit-graph relationship to the resolved base.
///
/// `diff_size` alone can't distinguish a normal small change from a stale or
/// already-merged branch: a branch whose one commit was already squash-merged
/// into the base under a different SHA still shows a small, clean three-dot
/// diff against its (old) merge base. These counts, computed from the
/// *published branch head* against the current base, expose that case.
#[derive(Debug, Clone, Default, Serialize, PartialEq, Eq)]
pub struct BranchDivergence {
    /// Commits the branch head carries that the base lacks
    /// (`git rev-list --count base..head`). Zero means the branch tip is an
    /// ancestor of the base — nothing new to land.
    pub ahead: usize,
    /// Commits the base carries that the branch head lacks — how far the base
    /// has moved on since the branch was cut (`git rev-list --count
    /// head..base`).
    pub behind: usize,
    /// Of the `ahead` commits, how many are already present in the base by
    /// `git patch-id` equivalence (`git cherry base head` lines prefixed `-`).
    /// A squash-merge lands identical content under a fresh SHA, so these
    /// commits are byte-for-byte redundant even though their OIDs differ.
    pub ahead_already_in_base: usize,
    /// Every commit the branch carries is already present in the base by
    /// patch-id: merging adds nothing (and, against a base that has moved on,
    /// can revert already-landed work). True only when `ahead > 0` and
    /// `ahead_already_in_base == ahead`. This is the stale-base / redundant
    /// signature — set even when `diff_size` looks like a small clean change,
    /// so a caller can distinguish it from a normal mergeable diff.
    pub already_merged: bool,
}

/// Subset of the branch's changed files that match one of the project's
/// configured danger globs (built-ins plus extends / override per
/// [`shelbi_core::danger_paths_for_project`]).
#[derive(Debug, Clone, Default, Serialize, PartialEq, Eq)]
pub struct DangerPaths {
    pub matched: Vec<String>,
}

/// The full probe report for one branch. Each field is independent; no
/// field gates the rest.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct ProbeReport {
    /// Immutable repository identity and credential-free route frozen before
    /// the probe. Every later PR phase must carry and re-verify both values.
    pub repository_id: String,
    pub repository: String,
    /// Exact resolved task base and commit used by rebase, conflict, diff, and
    /// local checks. Workflow/dependency changes require a new probe.
    pub base_branch: String,
    pub base_sha: String,
    /// Prebuilt squash commit whose sole parent is `base_sha` and whose tree
    /// is the three-way integration of `head_sha` onto it: `base_sha` plus the
    /// branch's changes since its merge-base (exactly `head_sha`'s tree when
    /// the head already contains the base). Local checks and hosted PR CI run
    /// on this object, and landing only advances the base ref from `base_sha`
    /// to this exact OID. `null` when `merge_conflict` reports conflicts: no
    /// correct integration exists, so there is nothing to publish or land.
    pub integration_sha: Option<String>,
    /// The branch tip every fact in this report was computed against,
    /// captured *after* the optional rebase. Stays the pre-rebase tip when the
    /// rebase conflicted, or when the machine couldn't sign the rebased
    /// commits (see [`unsigned_trial_rebase`]). The orchestrator hands it
    /// back to `shelbi zen pr-create`, `ci-watch`, and `pr-merge` together with
    /// the repository and base fields above. Publication, CI, and merge all
    /// compare their snapshots with that original identity. A branch, base,
    /// workflow, origin, or PR move after the probe makes the flow refuse
    /// instead of publishing, grading, or landing unchecked content.
    pub head_sha: String,
    /// The OID the remote task branch actually points at, read from the remote
    /// at probe time (falling back to the local pre-rebase head when the branch
    /// has no remote tip yet). Equals `head_sha` when nothing moved the branch.
    /// When a clean rebase advanced `head_sha` to a never-pushed local commit,
    /// this stays the still-published remote tip. It is read from the remote —
    /// not assumed equal to the local pre-rebase ref — because a *prior* probe
    /// may already have CAS-advanced the local ref past the remote, so on a
    /// re-probe the inherited local head is itself unpublished. The
    /// orchestrator hands this to `shelbi zen pr-create` as
    /// `--match-published-head-commit` so the publish guard recognizes the
    /// remote tip as the flow's own prior state rather than a concurrent
    /// update, and so a genuine concurrent push (remote moved *since* the
    /// probe) still fails closed.
    pub published_head_sha: String,
    pub local_checks: Vec<LocalCheck>,
    pub merge_conflict: ConflictProbe,
    /// Outcome of rebasing the branch onto the exact resolved task base before
    /// the probe ran. Under [`RebasePolicy::RebaseOntoDefault`] this is the
    /// landed rebase; under `AsIs` it is a *detect-only* rebase run in a
    /// throwaway worktree (no fetch, no task-ref rewrite) so the read-only
    /// preview still surfaces a branch that a sequential rebase cannot cleanly
    /// replay — the delete/modify divergence that [`probe_merge_conflict`]'s
    /// squash-merge model silently auto-resolves. When `conflicts` is true the
    /// rebase was aborted (the durable task ref stays at its pre-rebase commit)
    /// and the local checks were skipped — `files` names the conflicting paths.
    pub rebase_conflict: ConflictProbe,
    /// What landing changes on the base: `base_sha` -> `integration_sha`, the
    /// exact commit that merges, so a branch whose integration would revert
    /// work on the base shows those reverts here. Falls back to the branch's
    /// three-dot diff against the base when there is no integration commit.
    pub diff_size: DiffSize,
    /// Ahead/behind and patch-id redundancy of the published branch head
    /// against the current base. Lets a caller flag a stale-base or
    /// already-merged branch that `diff_size` alone would report as a normal
    /// small clean change.
    pub branch_divergence: BranchDivergence,
    pub danger_paths: DangerPaths,
    /// Whether the project is on GitHub ([`shelbi_state::git_host`]). When
    /// `false` the Zen flow has no PR to open and no hosted CI to watch:
    /// the orchestrator skips `pr-create` / `ci-watch` and moves a passing
    /// issue straight to done, where the workflow's `merge` integrates it
    /// with git, locally.
    pub on_github: bool,
}

/// What `shelbi zen probe` reports for an issue whose workflow produces a
/// result ([`Workflow::produces_no_branch`]): there is no branch to rebase,
/// build or diff, so the report is the issue's latest saved result and
/// whether Zen may accept it.
///
/// `zen_may_accept` is the mechanical half of the rule in `zenmode.md`: only a
/// `succeeded` result, and never across an edge that runs commands unless the
/// workflow's `zen:` block says `accept_run: true`. When it is `true` Zen
/// still reads the result (and anything it links to) before accepting.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct ResultProbeReport {
    /// Always `"result"`. A branch report has no `kind`.
    pub kind: &'static str,
    pub issue: String,
    /// The issue's status id now.
    pub status: String,
    /// The latest saved round, 1 for the first handoff. `None` with no result.
    pub round: Option<u32>,
    pub outcome: Option<ResultOutcome>,
    /// The result's first line.
    pub summary: Option<String>,
    pub links: Vec<String>,
    /// The saved round's file on the hub; read it for the whole result.
    pub path: Option<String>,
    /// The status Zen accepts into ([`Workflow::accept_status`]).
    pub accept_to: Option<String>,
    /// The `run:` commands on the `status -> accept_to` edge, which an accept
    /// runs. Empty when the edge runs none.
    pub accept_run: Vec<String>,
    /// True iff Zen may accept the issue after reading the result.
    pub zen_may_accept: bool,
    /// Why Zen may not accept, when `zen_may_accept` is `false`.
    pub refusal: Option<ResultRefusal>,
}

/// Why [`ResultProbeReport::zen_may_accept`] is `false`.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct ResultRefusal {
    /// `no-result`, `outcome-failed`, `outcome-partial`, `run-not-allowed` or
    /// `no-done-status`.
    pub code: &'static str,
    pub detail: String,
}

/// The [`ResultProbeReport`] for `task` on `workflow`, read from the hub's
/// saved results for `project`.
pub fn probe_result(project: &str, workflow: &Workflow, task: &Issue) -> Result<ResultProbeReport> {
    let saved = shelbi_state::results::latest_result(project, &task.id)?;
    Ok(result_probe_report(workflow, task, saved.as_ref()))
}

/// [`probe_result`] without the state read: `saved` is the latest round.
pub fn result_probe_report(
    workflow: &Workflow,
    task: &Issue,
    saved: Option<&shelbi_state::results::SavedResult>,
) -> ResultProbeReport {
    let status = task.column.as_str().to_string();
    let accept_to = workflow.accept_status().map(|s| s.id.clone());
    let accept_run = accept_to
        .as_deref()
        .and_then(|to| workflow.transition(&status, to))
        .map(|t| t.run.clone())
        .unwrap_or_default();
    let runs_commands = accept_to
        .as_deref()
        .is_some_and(|to| workflow.edge_runs_commands(&status, to));
    let refuse = |code, detail: String| Some(ResultRefusal { code, detail });
    let refusal = match (saved, accept_to.as_deref()) {
        (None, _) => refuse(
            "no-result",
            "the issue has no saved result; leave it for the user".into(),
        ),
        (Some(r), _) if r.result.outcome == ResultOutcome::Failed => refuse(
            "outcome-failed",
            "the result says it failed; Zen never accepts a failed result".into(),
        ),
        (Some(r), _) if r.result.outcome == ResultOutcome::Partial => refuse(
            "outcome-partial",
            "the result says it is partial; Zen never accepts a partial result".into(),
        ),
        (Some(_), None) => refuse(
            "no-done-status",
            format!("workflow `{}` has no done status to accept into", workflow.name),
        ),
        (Some(_), Some(to)) if runs_commands && !workflow.zen_accepts_run() => refuse(
            "run-not-allowed",
            format!(
                "accepting moves `{status} -> {to}`, which runs commands; workflow `{}` \
                 doesn't set `zen: {{ accept_run: true }}`, so leave it for the user",
                workflow.name
            ),
        ),
        _ => None,
    };
    ResultProbeReport {
        kind: "result",
        issue: task.id.clone(),
        status,
        round: saved.map(|r| r.round),
        outcome: saved.map(|r| r.result.outcome),
        summary: saved.map(|r| r.result.summary().to_string()),
        links: saved.map(|r| r.result.links.clone()).unwrap_or_default(),
        path: saved.map(|r| r.path.to_string_lossy().into_owned()),
        accept_to,
        accept_run,
        zen_may_accept: refusal.is_none(),
        refusal,
    }
}

/// Whether [`probe_in_workflow`] rebases the branch onto its current resolved
/// workflow/dependency base before gathering facts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RebasePolicy {
    /// Fetch the resolved task base and rebase the named task branch onto it
    /// in an isolated worktree before probing, so every fact reflects that
    /// base as it stands *now* — not as it stood at handoff. A clean
    /// rebase advances the durable task ref only after the isolated checks
    /// and facts all describe the same new commit.
    RebaseOntoDefault,
    /// Probe an isolated checkout of the named task ref with no fetch or ref
    /// rewrite. Used by the read-only dry-run preview and the legacy
    /// [`probe`] entry point.
    AsIs,
}

// ---------------------------------------------------------------------------
// Entry point

/// Run every primitive for `task` on `branch` and return the report.
///
/// Resolves the workspace's repository (and machine) from `task.assigned_to`,
/// then checks out the named task ref in a temporary worktree. The assigned
/// workspace's current branch and files are never used as probe input. This
/// matters after handoff, when that workspace may already serve another task,
/// and for remote workspaces, where the unpushed task ref exists only on the
/// worker machine.
///
/// Legacy entry point (workflow-unaware) — calls
/// [`probe_in_workflow`] with `workflow = None`. New callers should
/// reach for the workflow-aware form so per-workflow `zen:` overrides
/// (checks, danger_paths) take effect.
pub fn probe(project: &Project, task: &Issue, branch: &str) -> Result<ProbeReport> {
    probe_in_workflow(project, None, task, branch, RebasePolicy::AsIs)
}

/// Run every primitive for `task` on `branch`, threading `workflow`
/// through the per-workflow zen resolution helpers.
///
/// When `workflow` is `Some`, that workflow's `zen.checks` and
/// `zen.danger_paths` shadow the project-level defaults (see
/// [`shelbi_core::checks_for_task_in_workflow`] and
/// [`shelbi_core::danger_paths_for_workflow`] for the exact rules).
/// `None` matches legacy [`probe`] behavior — useful for callers that
/// haven't migrated to workflow-aware lookups yet.
pub fn probe_in_workflow(
    project: &Project,
    workflow: Option<&Workflow>,
    task: &Issue,
    branch: &str,
    policy: RebasePolicy,
) -> Result<ProbeReport> {
    crate::git::require_git(project)?;
    let base_branch = resolve_probe_base(project, workflow, task)?;
    let (machine, workspace) = resolve_workspace(project, task)?;
    // Keep the assigned repository anchor stable while its Git common state
    // is used to add/remove the isolated checkout. Node dependencies are
    // installed from that checkout's reviewed lockfiles and never read from
    // this potentially reused slot. Finalizing the named ref uses the inner
    // project-wide Git worktree/ref lock below.
    let _workspace_lock = shelbi_state::lock_workspace(&project.name, &workspace.name)?;
    let host = machine.host();
    let repository_anchor = workspace_worktree(&machine, workspace);
    let repository_anchor_string = repository_anchor.to_string_lossy();
    let hosting = shelbi_state::git_host::for_project(project);
    let (repository, origin_push_target) =
        lookup_probe_repository_identity(&hosting, &host, repository_anchor_string.as_ref())?;
    let shared_cargo_target = machine.work_dir.join("target");
    let shared_node_cache = machine.work_dir.join(".shelbi/cache/zen-node");
    let branch = normalize_probe_branch(branch)?;
    let task_ref = format!("refs/heads/{branch}");

    // Fail fast if a *linked* workspace worktree (an active worker) already
    // holds the branch. `finalize_probed_task_ref` re-runs this same guard
    // under the Git-worktrees lock as the authoritative, mid-run-safe check —
    // but only at the very end, after the rebase and every local check have
    // run. On a loaded hub that is ~10 minutes of `cargo build` + `cargo test`
    // thrown away per refusal. Refusing here, before any worktree is added or
    // any check runs, turns that into a seconds-long failure with the same
    // actionable message. Advisory only (the state can change during the run,
    // which the late check still catches); when nothing or only the hub's
    // primary checkout holds the branch this is a no-op and the probe proceeds
    // exactly as before.
    ensure_no_linked_worktree_holds_branch(&host, &repository_anchor, &branch, &task_ref)?;

    let initial_head =
        probe_head_sha(&host, &repository_anchor, &format!("{task_ref}^{{commit}}"))?;

    // The report's `published_head_sha` is the OID the *remote* task branch is
    // expected to still point at when `pr-create` publishes — read it from the
    // remote, not from the durable local ref. A prior probe may already have
    // CAS-advanced the local ref past the remote (a clean rebase moves the
    // local ref but never pushes), so `initial_head` on a *re-probe* is a
    // never-published commit. Recording that as the published head is what
    // dead-ended `pr-create`: the concurrent-update guard then had no pin that
    // matched the genuine remote tip, and re-probing only re-diverged the ref.
    // Reading the live remote keeps the pin honest across re-probes so the
    // guard still distinguishes the flow's own rebase (remote unchanged since
    // the probe) from a real concurrent push (remote moved). A branch with no
    // remote tip yet (never pushed, or a local-only repo) falls back to the
    // local pre-rebase head, which is all `pr-create` can lease against anyway.
    let published_head = optional_remote_branch_sha(
        &host,
        repository_anchor_string.as_ref(),
        &origin_push_target,
        &branch,
    )?
    .unwrap_or_else(|| initial_head.clone());

    // Reap any `.shelbi-probe-*` worktree a SIGKILLed or crashed probe leaked
    // (the graceful and signal paths clean their own). A live probe's worktree
    // is left untouched, so this is safe to run while other probes are active.
    sweep_stale_probe_worktrees(&host, &repository_anchor);

    // Only the local checks build into the shared cargo target, so a probe
    // without any leaves it alone.
    let builds = !checks_for_task_in_workflow(project, workflow, task).is_empty();

    // Cap the hub checkout's shared cargo target before building into it, so a
    // week of Zen builds can't fill the hub disk. Best-effort: a cap failure
    // must not sink the probe, so it is logged, not propagated.
    if builds {
        cap_target_before_build(&host, &shared_cargo_target, project.disk.target_cap_bytes());
    }

    // Hold a *shared* lock on the target for the lifetime of this probe. Any
    // number of probes may build into the one shared target concurrently; the
    // lock only excludes the exclusive cap-cleanup above (ours already ran, and
    // a concurrent probe's will see this and skip) from clearing the target
    // between two of our checks, when no cargo holds its own lock. A lock
    // failure must not sink the probe, so it degrades to no lock held.
    let _build_lock = builds
        .then(|| {
            shelbi_state::lock_zen_target_build(&shared_target_lock_key(&host, &shared_cargo_target))
                .ok()
        })
        .flatten();

    // Handoff detaches a finished task and immediately makes its workspace
    // reusable. The assigned path may therefore be checked out on a wholly
    // different task by the time Zen probes the old review. Use it only as a
    // repository anchor: every mutable and content-sensitive operation runs
    // in a throwaway detached worktree at the exact named-ref snapshot.
    let probe_worktree = unique_probe_worktree_path(&repository_anchor, &task.id);
    add_probe_worktree(&host, &repository_anchor, &probe_worktree, &initial_head)?;

    let probe_result = scrub_isolated_probe_worktree(&host, &probe_worktree).and_then(|()| {
        probe_isolated_task_ref(
            project,
            workflow,
            task,
            &machine.name,
            &host,
            &repository_anchor,
            &shared_cargo_target,
            &shared_node_cache,
            &probe_worktree,
            &branch,
            &task_ref,
            &initial_head,
            &published_head,
            &base_branch,
            &repository,
            &origin_push_target,
            policy,
        )
        .map(|report| ProbeReport { on_github: hosting.on_github(), ..report })
    });
    let cleanup_result = remove_probe_worktree(&host, &repository_anchor, &probe_worktree);

    match (probe_result, cleanup_result) {
        (Err(probe_err), Err(cleanup_err)) => Err(Error::Other(format!(
            "{probe_err}; additionally failed to remove the isolated probe worktree: \
             {cleanup_err}"
        ))),
        (Err(probe_err), Ok(())) => Err(probe_err),
        (Ok(_), Err(cleanup_err)) => Err(cleanup_err),
        (Ok(report), Ok(())) => {
            // Only the live flow's probe starts a flow. `AsIs` is the read-only
            // preview (`zen dry-run`), which must not disturb a flow in progress.
            // Failing the probe on a failed write keeps a flow from running
            // without the record that pins its landing.
            if policy == RebasePolicy::RebaseOntoDefault {
                let integration_tree = report
                    .integration_sha
                    .as_ref()
                    .map(|sha| probe_head_sha(&host, &repository_anchor, &format!("{sha}^{{tree}}")))
                    .transpose()?;
                crate::zen_flow::record_probe(project, &task.id, &report, integration_tree)?;
            }
            Ok(report)
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn probe_isolated_task_ref(
    project: &Project,
    workflow: Option<&Workflow>,
    task: &Issue,
    machine_name: &str,
    host: &Host,
    repository_anchor: &std::path::Path,
    shared_cargo_target: &std::path::Path,
    shared_node_cache: &std::path::Path,
    probe_worktree: &std::path::Path,
    branch: &str,
    task_ref: &str,
    initial_head: &str,
    published_head: &str,
    base_branch: &str,
    repository: &RepositoryIdentity,
    origin_push_target: &str,
    policy: RebasePolicy,
) -> Result<ProbeReport> {
    // Freeze the base OID too. A concurrent fetch must not make rebase and
    // diff inspection silently describe different versions of the default
    // branch within one report.
    let base_sha = match policy {
        RebasePolicy::AsIs => probe_head_sha(
            host,
            probe_worktree,
            &format!("{base_branch}^{{commit}}"),
        )?,
        RebasePolicy::RebaseOntoDefault => {
            fetch_probe_base(host, probe_worktree, base_branch)?
        }
    };

    // The rest of the report describes the local ref, so it has to be the
    // task's real work. Dispatch cuts the ref on the hub before a worker on
    // another machine builds the branch, so in a slot that didn't build it the
    // ref can sit far behind the published tip.
    if published_head != initial_head {
        let wt = probe_worktree.to_string_lossy();
        ensure_commit_available(host, &wt, origin_push_target, published_head, "published tip")?;
    }
    refuse_ref_behind_published_tip(
        host,
        probe_worktree,
        branch,
        task,
        initial_head,
        published_head,
        &base_sha,
    )?;

    let rebase_conflict = match policy {
        // AsIs never lands a rebase, but it must still tell the truth about
        // whether one *would* conflict. `probe_merge_conflict` (below) models
        // GitHub's squash-merge, which can silently auto-resolve a delete/modify
        // divergence as a clean tree; a sequential rebase surfaces that same
        // divergence as a conflict. Detect it here — in a throwaway worktree,
        // no fetch, no task-ref rewrite — so a branch a rebase cannot cleanly
        // replay is reported as needs-rebase rather than mergeable.
        RebasePolicy::AsIs => {
            probe_rebase_would_conflict(host, repository_anchor, initial_head, &base_sha)?
        }
        RebasePolicy::RebaseOntoDefault => {
            match rebase_workspace_branch_onto_default(host, probe_worktree, &base_sha) {
                RebaseOutcome::AlreadyUpToDate { .. } | RebaseOutcome::Rebased { .. } => {
                    ConflictProbe::default()
                }
                RebaseOutcome::Conflict { files, .. } => ConflictProbe {
                    conflicts: true,
                    files,
                },
                RebaseOutcome::Skipped { reason } => unsigned_trial_rebase(
                    machine_name,
                    host,
                    repository_anchor,
                    probe_worktree,
                    branch,
                    task,
                    initial_head,
                    base_branch,
                    &base_sha,
                    &reason,
                )?,
            }
        }
    };

    // Rebase hooks can write ignored config/fixtures just as checkout hooks
    // can. Restore tracked bytes and delete every ignored/untracked path
    // before facts, dependency installation, or checks consume the probe.
    scrub_isolated_probe_worktree(host, probe_worktree)?;

    // The detached temp worktree is the sole content authority for this
    // report. A clean rebase changes only its HEAD for now; the durable named
    // ref is advanced with an expected-old compare-and-swap after every fact
    // and local check has successfully inspected this exact commit.
    let head_sha = probe_head_sha(host, probe_worktree, "HEAD^{commit}")?;
    if rebase_conflict.conflicts && head_sha != initial_head {
        return Err(Error::Other(format!(
            "the conflicted rebase for task branch `{branch}` did not restore its isolated \
             checkout from {head_sha} to the original commit {initial_head}; refusing to \
             advance or report the task branch"
        )));
    }
    let merge_conflict = probe_merge_conflict(host, probe_worktree, &head_sha, &base_sha)?;
    // Divergence is measured from `initial_head` — the *published* branch head,
    // before this probe's optional rebase — not from `head_sha`. Under
    // `RebaseOntoDefault` a redundant commit whose content is already in the
    // base is rebased *away*, so the post-rebase `head_sha` collapses onto the
    // base and would report zero divergence and an empty diff (the exact
    // stale-base miss this signal exists to catch). The pre-rebase published
    // head still carries the commit, so `git cherry` can spot it as patch-id
    // redundant against the base.
    let branch_divergence =
        probe_branch_divergence(host, probe_worktree, initial_head, &base_sha)?;
    let danger_paths = probe_danger_paths(
        project,
        workflow,
        host,
        probe_worktree,
        &head_sha,
        &base_sha,
    )?;
    // A rebase conflict leaves `head_sha` at a tip that does not contain the
    // base. On linear history the integration below is still the real
    // three-way result, but a conflicted replay of merge-commit history is no
    // evidence of what that tip really carries, so refuse it outright.
    refuse_conflicted_merge_history(
        host,
        probe_worktree,
        branch,
        &base_sha,
        &head_sha,
        &rebase_conflict,
    )?;
    // The integration commit is base plus the branch's changes, never the
    // head's tree when the head predates the base. A three-way merge that
    // conflicts has no correct tree: `merge_conflict` already reports it, and
    // the report carries no integration commit to publish or land.
    require_squash_strategy(project.merge_strategy().as_str())?;
    let integration_sha = if merge_conflict.conflicts {
        None
    } else {
        Some(create_squash_integration_commit(
            host,
            probe_worktree,
            &base_sha,
            &head_sha,
            project.merge_strategy().as_str(),
            task,
        )?)
    };
    if let Some(integration_sha) = &integration_sha {
        refuse_empty_integration_over_published_work(
            host,
            probe_worktree,
            branch,
            task,
            &head_sha,
            integration_sha,
            published_head,
            base_branch,
            &base_sha,
        )?;
    }
    let diff_size = match &integration_sha {
        Some(integration_sha) => {
            probe_diff_size(host, probe_worktree, &base_sha, integration_sha, false)?
        }
        None => probe_diff_size(host, probe_worktree, &base_sha, &head_sha, true)?,
    };
    // A rebase conflict was aborted back to the pre-probe commit. Testing
    // that stale content would be misleading, so the conflict itself blocks
    // the merge and local checks stay empty.
    let checked_head = integration_sha.as_deref().unwrap_or(&head_sha).to_string();
    checkout_probe_commit(host, probe_worktree, &checked_head)?;
    scrub_isolated_probe_worktree(host, probe_worktree)?;
    let local_checks = match &integration_sha {
        Some(integration_sha) if !rebase_conflict.conflicts => probe_local_checks(
            host,
            probe_worktree,
            shared_cargo_target,
            shared_node_cache,
            integration_sha,
            project,
            workflow,
            task,
        )?,
        _ => Vec::new(),
    };

    let final_temp_head = probe_head_sha(host, probe_worktree, "HEAD^{commit}")?;
    if final_temp_head != checked_head {
        return Err(Error::Other(format!(
            "a local Zen check moved the isolated integration checkout from {checked_head} to \
             {final_temp_head}; refusing to report results for a different commit"
        )));
    }

    finalize_probed_task_ref(
        &project.name,
        host,
        repository_anchor,
        branch,
        task_ref,
        initial_head,
        &head_sha,
    )?;

    Ok(ProbeReport {
        repository_id: repository.id.clone(),
        repository: repository.selector.clone(),
        base_branch: base_branch.to_string(),
        base_sha,
        integration_sha,
        head_sha,
        // The still-published remote tip, resolved from the remote in
        // `probe_in_workflow`. A clean rebase advanced `head_sha` past the
        // local ref in this isolated worktree, but the durable ref was
        // CAS-advanced to `head_sha` only; the remote task branch (if any)
        // still points at `published_head`. Read from the remote rather than
        // assumed equal to `initial_head` so it stays correct after a re-probe
        // whose prior rebase already moved the local ref off the remote tip.
        published_head_sha: published_head.to_string(),
        local_checks,
        merge_conflict,
        rebase_conflict,
        diff_size,
        branch_divergence,
        danger_paths,
        // Filled in by `probe_in_workflow`, which resolved the hosting.
        on_github: true,
    })
}

/// Answer for a rebase that failed because `machine_name` couldn't sign its
/// commits: replay the branch unsigned in a scratch worktree, only to learn
/// whether it conflicts.
///
/// The unsigned commits are thrown away. The probe carries on with the branch
/// as it is, whose tip predates the base, so the durable ref keeps its signed
/// commits and nothing unsigned can be pushed or merged from it. That is sound
/// only while the three-way integration of that tip is the tree the rebase
/// produces. The two can differ (a commit that already landed under another
/// SHA replays away, but can conflict in a merge), and then the probe needs
/// the real rebase and says what to fix.
#[allow(clippy::too_many_arguments)]
fn unsigned_trial_rebase(
    machine_name: &str,
    host: &Host,
    repository_anchor: &std::path::Path,
    probe_worktree: &std::path::Path,
    branch: &str,
    task: &Issue,
    initial_head: &str,
    base_branch: &str,
    base_sha: &str,
    reason: &str,
) -> Result<ConflictProbe> {
    let failed = |detail: &str| {
        Error::Other(format!(
            "could not rebase task branch `{branch}` in its isolated Zen probe on machine \
             `{machine_name}`: {reason}{detail}; refusing to report unverified probe results"
        ))
    };
    if !signs_commits(host, probe_worktree)?
        || probe_head_sha(host, probe_worktree, "HEAD^{commit}")? != initial_head
    {
        return Err(failed(""));
    }
    // Signing is the cause only if the same rebase gets further without it.
    let trial = trial_rebase(host, repository_anchor, initial_head, base_sha)
        .map_err(|e| failed(&format!(" (and without commit signing: {e})")))?;
    let rebased_tree = match trial {
        TrialRebase::Conflict(files) => {
            return Ok(ConflictProbe {
                conflicts: true,
                files,
            })
        }
        TrialRebase::Clean { tree } => tree,
    };
    if integration_tree_or_conflict(host, probe_worktree, base_sha, initial_head)?.as_ref()
        != Some(&rebased_tree)
    {
        return Err(Error::Other(format!(
            "commit signing failed on machine `{machine_name}` while rebasing task branch \
             `{branch}` onto `{base_branch}`: {reason}. This branch can't be checked without \
             that rebase, because merging it as it is gives a different result. Make the \
             signing key usable in a non-interactive `ssh` session on `{machine_name}` (an SSH \
             key has to be in the agent `SSH_AUTH_SOCK` names there; signing ignores \
             `IdentityAgent` in `~/.ssh/config`), or rebase the branch by hand on that machine. \
             Then re-run `shelbi zen probe {}`",
            task.id
        )));
    }
    tracing::warn!(
        machine = machine_name,
        task = %task.id,
        branch,
        reason,
        "commit signing failed; probed the branch without rewriting it",
    );
    Ok(ConflictProbe::default())
}

/// Whether git signs the commits it makes in `worktree`.
fn signs_commits(host: &Host, worktree: &std::path::Path) -> Result<bool> {
    let wt = worktree.to_string_lossy();
    let out = probe_run(
        host,
        ["git", "-C", &wt, "config", "--type=bool", "--get", "commit.gpgsign"],
    )
    .map_err(Error::Io)?;
    Ok(out.status.success() && String::from_utf8_lossy(&out.stdout).trim() == "true")
}

fn require_squash_strategy(strategy: &str) -> Result<()> {
    if strategy != "squash" {
        return Err(Error::Other(format!(
            "Zen exact-ref integration supports only `git.merge_strategy: squash`; `{strategy}` \
             requires a human to merge the PR because GitHub cannot atomically lease its base"
        )));
    }
    Ok(())
}

/// The tree landing `commit` on `base_sha` would give the base, or `None` when
/// the two conflict and no such tree exists.
fn integration_tree_or_conflict(
    host: &Host,
    worktree: &std::path::Path,
    base_sha: &str,
    commit: &str,
) -> Result<Option<String>> {
    match expected_integration_tree(host, worktree, base_sha, commit) {
        Ok(tree) => Ok(Some(tree)),
        Err(Error::Other(_)) => Ok(None),
        Err(e) => Err(e),
    }
}

/// Whether landing `commit` on `base_sha` would change the base. Content the
/// base already holds under another SHA doesn't count, which is how a
/// squash-merged branch stays distinct from a branch this slot never saw. A
/// conflict counts, because conflicting content can't already be there.
fn adds_to_base(
    host: &Host,
    worktree: &std::path::Path,
    base_sha: &str,
    commit: &str,
) -> Result<bool> {
    let base_tree = probe_head_sha(host, worktree, &format!("{base_sha}^{{tree}}"))?;
    let tree = integration_tree_or_conflict(host, worktree, base_sha, commit)?;
    Ok(tree.as_deref() != Some(base_tree.as_str()))
}

/// Refuse a local task ref the published tip has moved past: `pr-create` would
/// replace the tip with an integration of the older ref and lose the difference.
fn refuse_ref_behind_published_tip(
    host: &Host,
    worktree: &std::path::Path,
    branch: &str,
    task: &Issue,
    local_head: &str,
    published_head: &str,
    base_sha: &str,
) -> Result<()> {
    if local_head == published_head
        || !probe_is_ancestor(host, worktree, local_head, published_head)?
    {
        return Ok(());
    }
    let local_tree = integration_tree_or_conflict(host, worktree, base_sha, local_head)?;
    let published_tree = integration_tree_or_conflict(host, worktree, base_sha, published_head)?;
    if local_tree == published_tree {
        return Ok(());
    }
    Err(stale_task_ref_error(
        branch,
        task,
        published_head,
        &format!("the local ref is at {local_head}, behind the published tip"),
    ))
}

/// Refuse a probe whose integration commit changes nothing while the published
/// tip carries work. This also catches the ref a bad probe already advanced to
/// the base, which is no ancestor of a tip built on an older base.
#[allow(clippy::too_many_arguments)]
fn refuse_empty_integration_over_published_work(
    host: &Host,
    worktree: &std::path::Path,
    branch: &str,
    task: &Issue,
    head_sha: &str,
    integration_sha: &str,
    published_head: &str,
    base_branch: &str,
    base_sha: &str,
) -> Result<()> {
    if adds_to_base(host, worktree, base_sha, integration_sha)?
        || !adds_to_base(host, worktree, base_sha, published_head)?
    {
        return Ok(());
    }
    Err(stale_task_ref_error(
        branch,
        task,
        published_head,
        &format!(
            "the local ref (rebased to {head_sha}) adds nothing to base `{base_branch}` at \
             {base_sha}, but the published tip does"
        ),
    ))
}

fn stale_task_ref_error(branch: &str, task: &Issue, published_head: &str, detail: &str) -> Error {
    Error::Other(format!(
        "task branch `{branch}` in the repository of workspace `{assigned}` doesn't hold the \
         published work: {detail}. The published tip is {published_head}. This usually means the \
         branch was built on another machine and the card was reassigned here. Refusing to \
         report this as a clean probe, because `shelbi zen pr-create` would replace that work. \
         Run `git fetch origin +refs/heads/{branch}:refs/heads/{branch}` in that repository, \
         then re-run `shelbi zen probe {id}`",
        assigned = task.assigned_to.as_deref().unwrap_or("(unassigned)"),
        id = task.id,
    ))
}

/// Refuse to publish an integration commit with no changes over a remote task
/// branch that has some. The check sits here as well as in the probe because
/// `pr-create` is what overwrites the head, and it can be handed a pin from a
/// probe that didn't catch this.
fn refuse_empty_integration_over_pr_head(
    host: &Host,
    worktree: &std::path::Path,
    push_target: &str,
    branch: &str,
    task: &Issue,
    expected: &PinnedPrIdentity,
    remote_head: Option<&str>,
) -> Result<()> {
    let Some(remote_head) = remote_head.filter(|oid| *oid != expected.integration_sha) else {
        return Ok(());
    };
    let tree = |commit: &str| probe_head_sha(host, worktree, &format!("{commit}^{{tree}}"));
    if tree(&expected.integration_sha)? != tree(&expected.base_sha)? {
        return Ok(());
    }
    let wt = worktree.to_string_lossy();
    ensure_commit_available(host, &wt, push_target, remote_head, "remote task head")?;
    // What the PR shows: the head against where it forked from the base. No
    // shared history counts as changes, since there's nothing to show it empty.
    let fork = run_in_dir(host, &wt, &["git", "merge-base", &expected.base_sha, remote_head])?;
    let has_changes = !fork.status.success()
        || tree(String::from_utf8_lossy(&fork.stdout).trim())? != tree(remote_head)?;
    if !has_changes {
        return Ok(());
    }
    Err(Error::Other(format!(
        "refusing to publish: integration commit {} changes nothing on base `{}`, but remote \
         task branch `{branch}` is at {remote_head}, which has changes. Pushing would empty its \
         PR. Nothing was pushed. Re-run `shelbi zen probe {}`; if the work really landed another \
         way, close the PR by hand",
        expected.integration_sha, expected.base_branch, task.id
    )))
}

fn create_squash_integration_commit(
    host: &Host,
    worktree: &std::path::Path,
    base_sha: &str,
    head_sha: &str,
    strategy: &str,
    task: &Issue,
) -> Result<String> {
    require_squash_strategy(strategy)?;
    let wt = worktree.to_string_lossy();
    let tree = expected_integration_tree(host, worktree, base_sha, head_sha)?;
    // Fail closed if the ambient git identity is missing: `git commit-tree`
    // would otherwise auto-synthesize a `user@host` identity, silently
    // attributing the landed commit to a fabricated author.
    require_git_identity(host, &wt)?;
    // Land the worker's own words, so the commit that lands on the base says
    // what the change does: not a generic marker, nor whichever commit was last.
    let message =
        crate::change_title::describe_change(host, &wt, base_sha, head_sha, task).message;
    let integration_sha = commit_tree(host, &wt, &tree, base_sha, &message)?;
    verify_integration_commit(host, &wt, base_sha, head_sha, &integration_sha)?;
    verify_integration_scope(host, worktree, base_sha, head_sha, &integration_sha)?;
    Ok(integration_sha)
}

/// Commit `tree` on `parent` and return the commit. The message goes in on
/// standard input: a long one doesn't fit on a Windows command line (32,767
/// characters). No login shell, whose profile could read the message first.
fn commit_tree(host: &Host, wt: &str, tree: &str, parent: &str, message: &str) -> Result<String> {
    // Unlike `-m`, `-F` doesn't end the message with a newline.
    let message = format!("{}\n", message.trim_end());
    // The usual deadline, unless the caller already runs under one.
    let _deadline = shelbi_ssh::current_cancel_scope()
        .is_none()
        .then(|| shelbi_ssh::enter_cancel_scope(PROBE_OP_DEADLINE, Default::default()));
    let commit = shelbi_ssh::run_with_stdin(
        host,
        ["git", "-C", wt, "commit-tree", tree, "-p", parent, "-F", "-"],
        message.as_bytes(),
    )?;
    Ok(commit.trim().to_string())
}

/// The tree a squash integration of `head_sha` onto `base_sha` must carry:
/// the base as it stands plus the branch's own changes since its merge-base.
///
/// When the base is an ancestor of the head (the clean-rebase and up-to-date
/// cases) that is exactly the head's tree. Otherwise the head predates the
/// base, and its tree would silently revert everything that landed on the base
/// since the branch's merge-base, so the tree is the real three-way result of
/// `git merge-tree`. A conflicted three-way merge has no correct tree and
/// fails closed.
fn expected_integration_tree(
    host: &Host,
    worktree: &std::path::Path,
    base_sha: &str,
    head_sha: &str,
) -> Result<String> {
    // Resolve both ends first so a missing object fails with the commit it
    // names rather than an opaque ancestry or merge error.
    let head_tree = probe_head_sha(host, worktree, &format!("{head_sha}^{{tree}}"))?;
    probe_head_sha(host, worktree, &format!("{base_sha}^{{commit}}"))?;
    if probe_is_ancestor(host, worktree, base_sha, head_sha)? {
        return Ok(head_tree);
    }
    let wt = worktree.to_string_lossy().into_owned();
    let out = probe_run(
        host,
        [
            "git",
            "-C",
            wt.as_str(),
            "merge-tree",
            "--write-tree",
            "--name-only",
            base_sha,
            head_sha,
        ],
    )
    .map_err(Error::Io)?;
    let stdout = String::from_utf8_lossy(&out.stdout);
    let mut lines = stdout.lines();
    let tree = lines.next().unwrap_or_default().trim().to_string();
    match out.status.code() {
        Some(0) if !tree.is_empty() => Ok(tree),
        Some(1) => {
            let files: Vec<&str> = lines
                .take_while(|l| !l.trim().is_empty())
                .map(str::trim)
                .collect();
            Err(Error::Other(format!(
                "reviewed head {head_sha} does not contain base {base_sha} and its three-way \
                 merge with the base conflicts in {}; no correct integration commit exists, \
                 rebase the branch onto the base",
                if files.is_empty() {
                    "(unknown files)".to_string()
                } else {
                    files.join(", ")
                }
            )))
        }
        _ => Err(Error::Command {
            cmd: format!("git -C {wt} merge-tree --write-tree --name-only {base_sha} {head_sha}"),
            status: out.status.to_string(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        }),
    }
}

/// `git merge-base --is-ancestor ancestor descendant`, with any exit other
/// than 0 (yes) or 1 (no) surfaced as an error rather than read as "no".
fn probe_is_ancestor(
    host: &Host,
    worktree: &std::path::Path,
    ancestor: &str,
    descendant: &str,
) -> Result<bool> {
    let wt = worktree.to_string_lossy().into_owned();
    let out = probe_run(
        host,
        [
            "git",
            "-C",
            wt.as_str(),
            "merge-base",
            "--is-ancestor",
            ancestor,
            descendant,
        ],
    )
    .map_err(Error::Io)?;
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

/// Independent check that the integration commit changes nothing on the base
/// beyond what the branch itself changed: every path `base_sha ->
/// integration_sha` adds, modifies, or deletes must be a path the branch
/// touched since its merge-base with the base. A path the branch never touched
/// that the integration still drops or rewrites is a revert of work that
/// landed on the base after the branch was cut, so the probe fails closed and
/// names it.
fn verify_integration_scope(
    host: &Host,
    worktree: &std::path::Path,
    base_sha: &str,
    head_sha: &str,
    integration_sha: &str,
) -> Result<()> {
    let wt = worktree.to_string_lossy().into_owned();
    let merge_base = probe_run_capture(
        host,
        ["git", "-C", wt.as_str(), "merge-base", base_sha, head_sha],
    )?
    .trim()
    .to_string();
    let branch_paths: std::collections::HashSet<String> = probe_run_capture(
        host,
        [
            "git",
            "-C",
            wt.as_str(),
            "diff",
            "--name-only",
            "--no-renames",
            "-z",
            merge_base.as_str(),
            head_sha,
        ],
    )?
    .split('\0')
    .filter(|p| !p.is_empty())
    .map(str::to_string)
    .collect();
    let integration_changes = probe_run_capture(
        host,
        [
            "git",
            "-C",
            wt.as_str(),
            "diff",
            "--name-status",
            "--no-renames",
            "-z",
            base_sha,
            integration_sha,
        ],
    )?;
    let mut fields = integration_changes.split('\0').filter(|f| !f.is_empty());
    let mut dropped = Vec::new();
    let mut rewritten = Vec::new();
    while let (Some(status), Some(path)) = (fields.next(), fields.next()) {
        if branch_paths.contains(path) {
            continue;
        }
        if status.starts_with('D') {
            dropped.push(path.to_string());
        } else {
            rewritten.push(path.to_string());
        }
    }
    if dropped.is_empty() && rewritten.is_empty() {
        return Ok(());
    }
    let mut parts = Vec::new();
    if !dropped.is_empty() {
        parts.push(format!("drops {}", dropped.join(", ")));
    }
    if !rewritten.is_empty() {
        parts.push(format!("rewrites {}", rewritten.join(", ")));
    }
    Err(Error::Other(format!(
        "integration commit {integration_sha} {} present at base {base_sha} that branch head \
         {head_sha} never touched (merge-base {merge_base}); that would revert work already on \
         the base, refusing to report a landable integration",
        parts.join(" and ")
    )))
}

/// A rebase that conflicts on a branch whose history carries merge commits is
/// not a trustworthy signal either way: `git rebase` linearizes the merge and
/// replays both sides, so a stale integration or side branch folded into the
/// tip can conflict spuriously, or hide what the tip's tree really contains.
/// Fail closed rather than build an integration commit from that history.
fn refuse_conflicted_merge_history(
    host: &Host,
    worktree: &std::path::Path,
    branch: &str,
    base_sha: &str,
    head_sha: &str,
    rebase_conflict: &ConflictProbe,
) -> Result<()> {
    if !rebase_conflict.conflicts {
        return Ok(());
    }
    let wt = worktree.to_string_lossy().into_owned();
    let range = format!("{base_sha}..{head_sha}");
    let merges = probe_run_capture(
        host,
        [
            "git",
            "-C",
            wt.as_str(),
            "rev-list",
            "--merges",
            range.as_str(),
        ],
    )?;
    let merges: Vec<&str> = merges.split_whitespace().collect();
    if merges.is_empty() {
        return Ok(());
    }
    Err(Error::Other(format!(
        "task branch `{branch}` at {head_sha} carries merge commit(s) {} and does not rebase \
         cleanly onto base {base_sha} (conflicts in {}); refusing to build an integration \
         commit from merge history that may predate the base. Rebase or flatten the branch \
         onto the base and hand it off again",
        merges.join(", "),
        if rebase_conflict.files.is_empty() {
            "(unknown files)".to_string()
        } else {
            rebase_conflict.files.join(", ")
        }
    )))
}

/// Require an ambient `user.name`/`user.email` before creating the integration
/// commit. `git commit-tree` would otherwise fabricate a `user@host` identity;
/// we fail closed with a clear error instead of landing a synthetic author.
fn require_git_identity(host: &Host, wt: &str) -> Result<()> {
    for key in ["user.name", "user.email"] {
        let out = run_in_dir(host, wt, &["git", "config", "--get", key])?;
        let value = String::from_utf8_lossy(&out.stdout);
        if !out.status.success() || value.trim().is_empty() {
            return Err(Error::Other(format!(
                "no git `{key}` is configured for the integration commit; set the repository or \
                 host git identity so the landed commit is authored by the user"
            )));
        }
    }
    Ok(())
}

fn checkout_probe_commit(host: &Host, worktree: &std::path::Path, oid: &str) -> Result<()> {
    let wt = worktree.to_string_lossy();
    // When the candidate tree is byte-for-byte the checked-out head tree (the
    // head already contains the base), only HEAD moves. A three-way candidate
    // over a head that predates the base differs, so its files are written
    // with `read-tree -u --reset` first. Neither path runs checkout hooks a
    // second time.
    let current_tree = probe_head_sha(host, worktree, "HEAD^{tree}")?;
    let candidate_tree = probe_head_sha(host, worktree, &format!("{oid}^{{tree}}"))?;
    if current_tree != candidate_tree {
        let out = run_in_dir(host, &wt, &["git", "read-tree", "-u", "--reset", oid])?;
        if !out.status.success() {
            return Err(Error::Command {
                cmd: format!("git -C {wt} read-tree -u --reset {oid}"),
                status: out.status.to_string(),
                stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
            });
        }
    }
    let out = run_in_dir(host, &wt, &["git", "update-ref", "--no-deref", "HEAD", oid])?;
    if out.status.success() {
        Ok(())
    } else {
        Err(Error::Command {
            cmd: format!("git -C {wt} update-ref --no-deref HEAD {oid}"),
            status: out.status.to_string(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        })
    }
}

fn verify_integration_commit(
    host: &Host,
    wt: &str,
    base_sha: &str,
    head_sha: &str,
    integration_sha: &str,
) -> Result<()> {
    let parent = probe_head_sha(
        host,
        std::path::Path::new(wt),
        &format!("{integration_sha}^1^{{commit}}"),
    )?;
    let integration_tree = probe_head_sha(
        host,
        std::path::Path::new(wt),
        &format!("{integration_sha}^{{tree}}"),
    )?;
    let expected_tree =
        expected_integration_tree(host, std::path::Path::new(wt), base_sha, head_sha)?;
    let tree_matches = expected_tree == integration_tree;
    // The sole-parent==base and tree==three-way-result checks are the
    // integrity guarantee: the commit's only parent is the reviewed base and
    // its tree is the base plus the reviewed head's changes (byte-for-byte the
    // reviewed head whenever the head already contains the base). A head tree
    // that predates the base never passes. No message trailer is required.
    let parent_count = run_in_dir(
        host,
        wt,
        &["git", "rev-list", "--parents", "-n", "1", integration_sha],
    )?;
    let parent_fields = String::from_utf8_lossy(&parent_count.stdout)
        .split_whitespace()
        .count();
    if !parent_count.status.success() || parent_fields != 2 || parent != base_sha || !tree_matches {
        return Err(Error::Other(format!(
            "integration commit {integration_sha} does not have sole parent {base_sha} and \
             the three-way integration tree of reviewed head {head_sha} onto that base; \
             refusing an arbitrary leased update"
        )));
    }
    Ok(())
}

fn normalize_probe_branch(branch: &str) -> Result<String> {
    let branch = branch.strip_prefix("refs/heads/").unwrap_or(branch);
    shelbi_core::validate_branch(branch)
        .map_err(|e| Error::Other(format!("cannot probe task branch `{branch}`: {e}")))?;
    Ok(branch.to_string())
}

/// Filename prefix every isolated probe worktree carries, so the sweep can
/// recognize a leaked one and the registry/signal cleanup can match them. The
/// `std::process::id()` that follows is the local pid of the owning
/// `shelbi zen probe` process (see [`unique_probe_worktree_path`]).
const PROBE_WORKTREE_PREFIX: &str = ".shelbi-probe-";

/// An isolated probe worktree this process created and has not yet removed,
/// tracked so an interrupting SIGINT/SIGTERM can still clear it (see
/// [`cleanup_registered_probe_worktrees`]). The normal pass/fail/error paths
/// remove the worktree directly and deregister it.
#[derive(Clone)]
struct ActiveProbeWorktree {
    host: Host,
    anchor: PathBuf,
    path: PathBuf,
}

/// Probe worktrees this process currently owns. A `std::sync::Mutex` (not a
/// signal-unsafe lock) is fine: the SIGINT/SIGTERM cleanup runs on a normal
/// thread driven by `signal_hook`'s iterator, not inside an async-signal
/// handler, so it may take the lock and spawn the `git` removal subprocess.
static ACTIVE_PROBE_WORKTREES: std::sync::Mutex<Vec<ActiveProbeWorktree>> =
    std::sync::Mutex::new(Vec::new());

fn register_probe_worktree(host: &Host, anchor: &std::path::Path, path: &std::path::Path) {
    if let Ok(mut live) = ACTIVE_PROBE_WORKTREES.lock() {
        live.push(ActiveProbeWorktree {
            host: host.clone(),
            anchor: anchor.to_path_buf(),
            path: path.to_path_buf(),
        });
    }
}

fn deregister_probe_worktree(path: &std::path::Path) {
    if let Ok(mut live) = ACTIVE_PROBE_WORKTREES.lock() {
        live.retain(|w| w.path != path);
    }
}

/// Whether `path` is currently in the signal-cleanup registry. Membership of a
/// single owned path is unaffected by other tests registering their own
/// distinct paths, so this stays deterministic in the shared test binary.
#[cfg(all(test, unix))]
fn probe_worktree_registered(path: &std::path::Path) -> bool {
    ACTIVE_PROBE_WORKTREES
        .lock()
        .map(|live| live.iter().any(|w| w.path == path))
        .unwrap_or(false)
}

/// Remove every probe worktree this process still owns. Called from the
/// `shelbi zen probe` signal handler so a SIGINT/SIGTERM mid-probe does not
/// leak the detached worktree the way a bare `std::process::exit` would.
///
/// Best-effort: each removal failure is swallowed (the startup sweep of a later
/// probe is the backstop for anything a signal couldn't clean). Draining the
/// registry first means a concurrent normal-path removal can't double-remove.
pub fn cleanup_registered_probe_worktrees() {
    let drained: Vec<ActiveProbeWorktree> = match ACTIVE_PROBE_WORKTREES.lock() {
        Ok(mut live) => std::mem::take(&mut *live),
        Err(_) => return,
    };
    remove_probe_worktrees(&drained);
}

/// Remove a given set of probe worktrees, best-effort. Split from
/// [`cleanup_registered_probe_worktrees`] so a test can exercise the removal on
/// a worktree it owns without draining the process-global registry (which, in
/// the shared test binary, other concurrent probe tests are also populating).
/// In production one process runs one probe, so the drained set is exactly this
/// process's own worktrees.
fn remove_probe_worktrees(items: &[ActiveProbeWorktree]) {
    for w in items {
        let _ = remove_probe_worktree(&w.host, &w.anchor, &w.path);
    }
}

/// Parse the owning pid out of a probe-worktree directory name
/// (`.shelbi-probe-<pid>-<task>-<seq>`). Returns `None` for a name that does
/// not carry a numeric pid in that slot, so an unrelated `.shelbi-probe-*`
/// directory is never mistaken for a sweepable one.
fn probe_worktree_owner_pid(dir_name: &str) -> Option<i32> {
    let rest = dir_name.strip_prefix(PROBE_WORKTREE_PREFIX)?;
    let pid_token = rest.split('-').next()?;
    pid_token.parse::<i32>().ok()
}

/// Whether a local process with `pid` is still running. `kill(pid, 0)` sends no
/// signal; it reports liveness. `0` (alive) and `EPERM` (alive, not ours to
/// signal) both count as live; `ESRCH` means gone. The pid baked into a probe
/// worktree name is always this host's `shelbi zen probe` process — it runs on
/// the hub even when the worktree's anchor is a remote machine — so liveness is
/// a local check regardless of where the worktree lives.
fn probe_owner_is_alive(pid: i32) -> bool {
    if pid <= 0 {
        return false;
    }
    shelbi_core::platform::pid_alive(pid as u32)
}

/// Remove `.shelbi-probe-*` worktrees under `repository_anchor` whose owning
/// probe process is no longer running — the leak a SIGKILLed or crashed probe
/// leaves behind (the graceful paths and the signal handler clean up their
/// own). Called at the start of every probe so a leak is reaped by the next
/// probe at the latest.
///
/// A worktree whose pid is still alive is left strictly alone, so a concurrent
/// probe's worktree (and this process's own, once created) is never swept. Any
/// single removal failure is logged-by-return and skipped rather than aborting
/// the whole probe; a trailing `git worktree prune` clears stale admin entries.
fn sweep_stale_probe_worktrees(host: &Host, repository_anchor: &std::path::Path) {
    let Some(parent) = repository_anchor.parent() else {
        return;
    };
    let parent = parent.to_string_lossy().into_owned();
    // List the sibling directory entries on the worktree's host (works for a
    // remote anchor too). A read failure just means nothing to sweep this time.
    let listing = match probe_run_capture(
        host,
        [
            "sh",
            "-c",
            // `-a` is required: probe worktrees are dot-prefixed, which plain
            // `ls -1` hides. `.`/`..` are harmless — they don't match the
            // probe prefix below.
            &format!(
                "ls -1a {} 2>/dev/null || true",
                shell_escape_zen(&parent)
            ),
        ],
    ) {
        Ok(out) => out,
        Err(_) => return,
    };

    let mut removed_any = false;
    for name in listing.lines().map(str::trim).filter(|n| !n.is_empty()) {
        if !name.starts_with(PROBE_WORKTREE_PREFIX) {
            continue;
        }
        // Only sweep a name that carries a numeric owner pid that is gone.
        match probe_worktree_owner_pid(name) {
            Some(pid) if !probe_owner_is_alive(pid) => {}
            _ => continue,
        }
        let path = std::path::Path::new(&parent).join(name);
        if remove_probe_worktree(host, repository_anchor, &path).is_ok() {
            removed_any = true;
        }
    }

    if removed_any {
        // Clear dangling admin entries for worktrees whose directory a crash
        // removed but whose metadata git still holds.
        let anchor = repository_anchor.to_string_lossy().into_owned();
        let _ = probe_run(host, ["git", "-C", &anchor, "worktree", "prune"]);
    }
}

/// POSIX single-quote escape for embedding a path inside an `sh -c` string.
/// Local to zen's probe plumbing so the sweep's `ls` can name a path with
/// spaces; mirrors `shelbi_core::shell_escape` without importing it here.
fn shell_escape_zen(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// Outcome of a [`cap_shared_cargo_target`] pass, so callers (and tests) can
/// tell apart "cleared it", "left it (small enough)", "left it (a build holds
/// it)", and "nothing there yet".
#[derive(Debug, Clone, PartialEq, Eq)]
enum CapOutcome {
    /// The target was over the cap and nobody was using it, so it was removed.
    Removed,
    /// The target existed but was at or under the cap.
    UnderCap,
    /// Somebody is using the target, so cleanup was skipped. Says who.
    InUse(String),
    /// No target directory exists yet.
    Absent,
}

/// Lock key identifying one shared cargo target. Combines the host and the
/// absolute target path so two machines (or two distinct targets) don't share a
/// lock, while every local `shelbi zen probe` process targeting the same one
/// does. The actual lock file is a local flock under `$SHELBI_HOME/locks/`
/// (see `shelbi_state::lock_zen_target_build`), never inside the target it
/// guards — the cap-cleanup clears the target wholesale.
fn shared_target_lock_key(host: &Host, target: &std::path::Path) -> String {
    let host_label = match host {
        Host::Local => "local".to_string(),
        Host::Ssh { host } => format!("ssh:{host}"),
    };
    format!("{host_label}|{}", target.to_string_lossy())
}

/// Measured size of `target` in bytes on `host`, via `du -sk`. `None` when the
/// path is absent or the size can't be read.
fn shared_target_size_bytes(host: &Host, target: &std::path::Path) -> Option<u64> {
    let t = target.to_string_lossy().into_owned();
    let out = probe_run_capture(host, ["du", "-sk", &t]).ok()?;
    let kb: u64 = out.split_whitespace().next()?.parse().ok()?;
    Some(kb.saturating_mul(1024))
}

/// [`cap_shared_cargo_target`], with what it did in the log. Never fails: the
/// probe goes on either way.
fn cap_target_before_build(host: &Host, target: &std::path::Path, cap_bytes: u64) {
    match cap_shared_cargo_target(host, target, cap_bytes) {
        Ok(CapOutcome::Removed) => tracing::info!(
            target_dir = %target.display(),
            cap_gib = cap_bytes / shelbi_core::GIB,
            "zen: cleared shared cargo target over cap before probe build",
        ),
        Ok(CapOutcome::InUse(why)) => tracing::info!(
            target_dir = %target.display(),
            reason = %why,
            "zen: skipped the shared cargo target cleanup, the next probe tries again",
        ),
        Ok(CapOutcome::UnderCap | CapOutcome::Absent) => {}
        Err(e) => tracing::warn!(
            target_dir = %target.display(),
            error = %e,
            "zen: could not cap shared cargo target",
        ),
    }
}

/// Before a probe builds, clear the hub checkout's shared cargo `target/` if it
/// has grown past `cap_bytes` — the unbounded accumulation that fills the hub
/// disk over a week of Zen builds.
///
/// Safe under concurrency: a probe that is building holds a *shared* lock on
/// this target ([`shelbi_state::lock_zen_target_build`]), and this cleanup takes
/// the *exclusive* one without blocking. Everyone else who builds there, a
/// worker's job or a person's own `cargo`, takes no lock of ours, so
/// [`crate::build_folder::clear`] looks for them. If anyone is using the target
/// it returns [`CapOutcome::InUse`] and leaves it for a later probe to cap.
fn cap_shared_cargo_target(
    host: &Host,
    target: &std::path::Path,
    cap_bytes: u64,
) -> Result<CapOutcome> {
    let t = target.to_string_lossy().into_owned();
    // Nothing to cap if the target doesn't exist yet.
    let exists = probe_run(host, ["test", "-d", &t])
        .map(|o| o.status.success())
        .unwrap_or(false);
    if !exists {
        return Ok(CapOutcome::Absent);
    }

    let key = shared_target_lock_key(host, target);
    // Non-blocking: if any probe build holds the shared lock, skip this time.
    let Some(_cleanup_lock) = shelbi_state::try_lock_zen_target_cleanup(&key)? else {
        return Ok(CapOutcome::InUse("another Zen probe is building in it".into()));
    };

    // Beside the other Zen caches: on the target's disk, and out of `git status`.
    let holding = target.with_file_name(".shelbi").join("cache");
    if let Err(e) = crate::build_folder::delete_cleared(host, &holding) {
        tracing::warn!(error = %e, "zen: could not delete an earlier cleared cargo target");
    }

    match shared_target_size_bytes(host, target) {
        Some(size) if size > cap_bytes => {
            use crate::build_folder::Cleared;
            Ok(match crate::build_folder::clear(host, target, &holding)? {
                Cleared::Yes => CapOutcome::Removed,
                Cleared::InUse(why) => CapOutcome::InUse(why),
            })
        }
        // Under the cap, or the size couldn't be read — leave it alone either
        // way rather than risk clearing a target we can't measure.
        _ => Ok(CapOutcome::UnderCap),
    }
}

fn unique_probe_worktree_path(repository_anchor: &std::path::Path, task_id: &str) -> PathBuf {
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let seq = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    // Issue ids can approach GitHub's 255-byte ref limit. Keep the diagnostic
    // fragment short so the generated path component stays below NAME_MAX;
    // pid + process-local sequence provide uniqueness.
    let safe_id: String = task_id
        .chars()
        .take(48)
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    repository_anchor
        .parent()
        .unwrap_or(repository_anchor)
        .join(format!(
            "{PROBE_WORKTREE_PREFIX}{}-{safe_id}-{seq}",
            std::process::id()
        ))
}

fn add_probe_worktree(
    host: &Host,
    repository_anchor: &std::path::Path,
    probe_worktree: &std::path::Path,
    head_sha: &str,
) -> Result<()> {
    let anchor = repository_anchor.to_string_lossy().into_owned();
    let probe = probe_worktree.to_string_lossy().into_owned();
    let out = probe_run(
        host,
        [
            "git", "-C", &anchor, "worktree", "add", "--detach", &probe, head_sha,
        ],
    )
    .map_err(Error::Io)?;
    if !out.status.success() {
        // Checkout hooks and smudge filters can fail after git has already
        // registered and populated the worktree. Do not leave that partial
        // probe behind just because `worktree add` itself returned non-zero.
        let _ = remove_probe_worktree(host, repository_anchor, probe_worktree);
        return Err(Error::Command {
            cmd: format!("git -C {anchor} worktree add --detach {probe} {head_sha}"),
            status: out.status.to_string(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        });
    }
    // Track the live worktree so a SIGINT/SIGTERM mid-probe still clears it.
    register_probe_worktree(host, repository_anchor, probe_worktree);
    Ok(())
}

fn scrub_isolated_probe_worktree(host: &Host, probe_worktree: &std::path::Path) -> Result<()> {
    let probe = probe_worktree.to_string_lossy().into_owned();
    for args in [
        vec!["git", "-C", probe.as_str(), "reset", "--hard", "HEAD"],
        vec!["git", "-C", probe.as_str(), "clean", "-ffdx"],
    ] {
        let out = probe_run(host, &args).map_err(Error::Io)?;
        if !out.status.success() {
            return Err(Error::Command {
                cmd: args.join(" "),
                status: out.status.to_string(),
                stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
            });
        }
    }
    Ok(())
}

fn remove_probe_worktree(
    host: &Host,
    repository_anchor: &std::path::Path,
    probe_worktree: &std::path::Path,
) -> Result<()> {
    let anchor = repository_anchor.to_string_lossy().into_owned();
    let probe = probe_worktree.to_string_lossy().into_owned();
    let out = probe_run(
        host,
        [
            "git", "-C", &anchor, "worktree", "remove", "--force", &probe,
        ],
    )
    .map_err(Error::Io)?;
    // Whether git succeeded or the worktree was already gone, this process no
    // longer owns it — drop it from the signal-cleanup registry so a later
    // `cleanup_registered_probe_worktrees` doesn't chase a stale entry.
    deregister_probe_worktree(probe_worktree);
    if !out.status.success() {
        return Err(Error::Command {
            cmd: format!("git -C {anchor} worktree remove --force {probe}"),
            status: out.status.to_string(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        });
    }
    Ok(())
}

fn finalize_probed_task_ref(
    project_name: &str,
    host: &Host,
    repository_anchor: &std::path::Path,
    branch: &str,
    task_ref: &str,
    expected_head: &str,
    probed_head: &str,
) -> Result<()> {
    finalize_probed_task_ref_after_scan(
        project_name,
        host,
        repository_anchor,
        branch,
        task_ref,
        expected_head,
        probed_head,
        || {},
    )
}

#[allow(clippy::too_many_arguments)]
fn finalize_probed_task_ref_after_scan<F: FnOnce()>(
    project_name: &str,
    host: &Host,
    repository_anchor: &std::path::Path,
    branch: &str,
    task_ref: &str,
    expected_head: &str,
    probed_head: &str,
    after_scan: F,
) -> Result<()> {
    // Lock order is workspace -> Git worktrees/refs: probe_in_workflow still
    // holds the assigned workspace lock. Dispatch, resume, pane recovery, and
    // legacy spawn all take this same inner lock before attaching a named ref.
    // Keep it through final verification so scan + CAS + pin confirmation are
    // one critical section.
    let _git_worktree_lock = shelbi_state::lock_git_worktrees(project_name)?;
    let anchor = repository_anchor.to_string_lossy().into_owned();
    if expected_head != probed_head {
        // The rebase moved the branch, so the durable ref must be advanced.
        // Git refuses to move a ref that is HEAD of a live worktree, and doing
        // so would desync that worktree's HEAD from its working tree. Resolve
        // the obstruction rather than failing outright when it's safe to:
        //
        //   * The hub's *primary* checkout (the repository's main worktree) is
        //     not an active worker — it may simply be parked on this branch
        //     (a human left it there, or an aborted `shelbi merge --rebase`
        //     did — see the module note). Detaching it *in place* rewrites only
        //     HEAD's symref, leaving the working tree byte-for-byte unchanged,
        //     so the probe self-recovers instead of dead-ending on the primary
        //     checkout's state.
        //   * A *linked* workspace worktree holding the branch is a genuine
        //     collision with another worker; that still blocks, with a clear
        //     structured error naming the worktree and the remedy.
        free_task_ref_for_advance(host, repository_anchor, branch, task_ref)?;

        // Test hook for the exact reviewed race: a second named checkout is
        // started after this empty scan and must remain blocked until the CAS
        // and verification finish under the lock.
        after_scan();

        let out = probe_run(
            host,
            [
                "git",
                "-C",
                &anchor,
                "update-ref",
                task_ref,
                probed_head,
                expected_head,
            ],
        )
        .map_err(Error::Io)?;
        if !out.status.success() {
            let current =
                probe_head_sha(host, repository_anchor, &format!("{task_ref}^{{commit}}"))
                    .unwrap_or_else(|_| "<missing>".to_string());
            if current != expected_head {
                return Err(Error::Other(format!(
                    "task branch `{branch}` moved from {expected_head} to {current} while its \
                     isolated Zen probe was running; refusing to replace the concurrent update \
                     with probed commit {probed_head}"
                )));
            }
            return Err(Error::Command {
                cmd: format!("git -C {anchor} update-ref {task_ref} {probed_head} {expected_head}"),
                status: out.status.to_string(),
                stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
            });
        }
    }

    verify_task_branch_head(
        host,
        repository_anchor,
        branch,
        probed_head,
        "while its isolated Zen probe was finishing",
    )
}

fn task_ref_checkout_paths(
    host: &Host,
    repository_anchor: &std::path::Path,
    task_ref: &str,
) -> Result<Vec<String>> {
    let anchor = repository_anchor.to_string_lossy().into_owned();
    let porcelain = probe_run_capture(
        host,
        ["git", "-C", &anchor, "worktree", "list", "--porcelain"],
    )?;
    let mut paths = Vec::new();
    let mut current_path: Option<&str> = None;
    for line in porcelain.lines() {
        if let Some(path) = line.strip_prefix("worktree ") {
            current_path = Some(path);
        } else if line.strip_prefix("branch ") == Some(task_ref) {
            if let Some(path) = current_path {
                paths.push(path.to_string());
            }
        } else if line.is_empty() {
            current_path = None;
        }
    }
    Ok(paths)
}

/// The repository's main (primary) worktree — the original clone directory
/// (`machine.work_dir` in production). `git worktree list --porcelain` always
/// lists it first, ahead of every linked worktree, so the first `worktree`
/// entry identifies it. Distinguished from the `.shelbi/wt/*` linked worktrees
/// because the isolated probe may safely detach the primary in place to free a
/// task-branch ref, but must never disturb an active worker's linked worktree.
fn probe_main_worktree_path(
    host: &Host,
    repository_anchor: &std::path::Path,
) -> Result<String> {
    let anchor = repository_anchor.to_string_lossy().into_owned();
    let porcelain = probe_run_capture(
        host,
        ["git", "-C", &anchor, "worktree", "list", "--porcelain"],
    )?;
    porcelain
        .lines()
        .find_map(|line| line.strip_prefix("worktree ").map(str::to_string))
        .ok_or_else(|| {
            Error::Other(format!(
                "git -C {anchor} worktree list --porcelain reported no worktrees; \
                 cannot identify the repository's primary checkout"
            ))
        })
}

/// Fail fast if a *linked* workspace worktree already holds `task_ref`. Read
/// the current holders and the primary checkout, then defer to
/// [`refuse_if_linked_worktree_holds`] for the verdict and the message.
///
/// Returns `Ok(())` when nothing holds the branch, or when only the hub's
/// primary checkout does — those cases are handled later (the primary is
/// detached in place during finalization), so this preflight stays silent and
/// the probe proceeds unchanged. It is advisory: the authoritative check runs
/// in [`free_task_ref_for_advance`] under the Git-worktrees lock, which also
/// catches a worktree that claims the branch mid-run.
fn ensure_no_linked_worktree_holds_branch(
    host: &Host,
    repository_anchor: &std::path::Path,
    branch: &str,
    task_ref: &str,
) -> Result<()> {
    let checked_out = task_ref_checkout_paths(host, repository_anchor, task_ref)?;
    if checked_out.is_empty() {
        return Ok(());
    }
    let main_worktree = probe_main_worktree_path(host, repository_anchor)?;
    refuse_if_linked_worktree_holds(branch, &checked_out, &main_worktree)
}

/// Verdict + message for the "branch checked out elsewhere" guard, factored out
/// so the early preflight and the late advance path share one source of truth.
///
/// Git allows a branch to be checked out in at most one worktree, but treat the
/// set generally: any holder that is not the primary checkout is a linked worker
/// worktree and blocks. Returns `Ok(())` when no linked worktree holds it.
fn refuse_if_linked_worktree_holds(
    branch: &str,
    checked_out: &[String],
    main_worktree: &str,
) -> Result<()> {
    let linked: Vec<&String> = checked_out
        .iter()
        .filter(|path| path.as_str() != main_worktree)
        .collect();
    if linked.is_empty() {
        return Ok(());
    }
    Err(Error::Other(format!(
        "task branch `{branch}` is still checked out in another workspace worktree ({}); \
         refusing to advance it from an isolated Zen probe because that would disturb an \
         active worker. Detach or reassign that worktree (e.g. `git -C <worktree> switch \
         --detach`) and re-probe.",
        linked
            .iter()
            .map(|p| p.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    )))
}

/// Clear the way to advance the durable task ref when a rebase moved `branch`.
///
/// If nothing holds `branch`, this is a no-op. If the only holder is the hub's
/// primary checkout (the main worktree), detach it in place so the ref is free
/// — safe because detaching rewrites only HEAD's symref and leaves the working
/// tree untouched. If a linked workspace worktree holds it (an active worker),
/// or the primary checkout has uncommitted user work we'd rather not touch,
/// refuse with a clear, non-empty structured error that names the blocking
/// worktree and the remedy.
fn free_task_ref_for_advance(
    host: &Host,
    repository_anchor: &std::path::Path,
    branch: &str,
    task_ref: &str,
) -> Result<()> {
    let checked_out = task_ref_checkout_paths(host, repository_anchor, task_ref)?;
    if checked_out.is_empty() {
        return Ok(());
    }

    let main_worktree = probe_main_worktree_path(host, repository_anchor)?;

    // A linked (non-primary) worktree holding the branch is an active worker:
    // blocks with a structured error naming the worktree and the remedy.
    refuse_if_linked_worktree_holds(branch, &checked_out, &main_worktree)?;

    // Only the hub's primary checkout holds the branch. Detach it in place if
    // it carries no user-authored changes.
    detach_primary_checkout_for_probe(host, &main_worktree, branch)?;

    // A concurrent actor could have re-claimed the ref between the detach and
    // here; confirm it's genuinely free before the caller's compare-and-swap.
    let still = task_ref_checkout_paths(host, repository_anchor, task_ref)?;
    if !still.is_empty() {
        return Err(Error::Other(format!(
            "task branch `{branch}` was re-checked-out in {} after freeing the hub's primary \
             checkout; refusing to advance it from an isolated Zen probe. Free the branch and \
             re-probe.",
            still.join(", ")
        )));
    }
    Ok(())
}

/// Detach the hub's primary checkout (the main worktree) in place so a
/// task-branch ref it holds becomes free for the probe to advance. Refuses if
/// the checkout has user-authored changes (shelbi's own `.claude/` / `.shelbi/`
/// footprint is carved out) — detaching wouldn't lose them, but masking pending
/// user work behind a silent HEAD move is worse than a clear error.
fn detach_primary_checkout_for_probe(
    host: &Host,
    primary: &str,
    branch: &str,
) -> Result<()> {
    let dirty = probe_run_capture(
        host,
        ["git", "-C", primary, "status", "--porcelain", "-z"],
    )?;
    let user_dirty = crate::workspace::user_dirty_porcelain_lines(&dirty);
    if !user_dirty.is_empty() {
        return Err(Error::Other(format!(
            "task branch `{branch}` is checked out in the hub's primary checkout at {primary}, \
             which has uncommitted changes; refusing to detach it from an isolated Zen probe. \
             Commit, stash, or discard those changes (or run `git -C {primary} switch --detach`) \
             and re-probe."
        )));
    }

    let out = probe_run(host, ["git", "-C", primary, "checkout", "--detach"])
        .map_err(Error::Io)?;
    if !out.status.success() {
        return Err(Error::Command {
            cmd: format!("git -C {primary} checkout --detach"),
            status: out.status.to_string(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        });
    }
    Ok(())
}

/// Resolve `branch`'s tip SHA in the workspace worktree. Read-only —
/// safe under both rebase policies.
fn probe_head_sha(host: &Host, worktree: &std::path::Path, branch: &str) -> Result<String> {
    let wt = worktree.to_string_lossy().into_owned();
    let stdout = probe_run_capture(host, ["git", "-C", wt.as_str(), "rev-parse", branch])?;
    Ok(stdout.trim().to_string())
}

/// Fetch `base` from `origin` and freeze the result to an immutable OID.
///
/// `FETCH_HEAD` is repository-wide mutable state, so resolving it in a later
/// process races every other fetch in the repository. Fetch through a unique
/// temporary ref instead, resolve that ref, then remove it with an expected-old
/// compare-and-swap. A genuinely local-only repository can use its local base;
/// once an `origin` exists, failure to refresh the intended base is fatal.
fn fetch_probe_base(host: &Host, worktree: &std::path::Path, base: &str) -> Result<String> {
    fetch_probe_base_after_fetch(host, worktree, base, || {})
}

fn fetch_probe_base_after_fetch<F: FnOnce()>(
    host: &Host,
    worktree: &std::path::Path,
    base: &str,
    after_fetch: F,
) -> Result<String> {
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let wt = worktree.to_string_lossy().into_owned();
    let remotes = probe_run_capture(host, ["git", "-C", wt.as_str(), "remote"])?;
    if !remotes.lines().any(|remote| remote == "origin") {
        return probe_head_sha(host, worktree, &format!("{base}^{{commit}}"));
    }

    let seq = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let remote_ref = format!("refs/heads/{base}");
    let probe_ref = format!("refs/shelbi/probe-base/{}-{seq}", std::process::id());
    let refspec = format!("{remote_ref}:{probe_ref}");
    let fetch = probe_run(
        host,
        [
            "git",
            "-C",
            wt.as_str(),
            "fetch",
            "--no-tags",
            "origin",
            "--",
            refspec.as_str(),
        ],
    )
    .map_err(Error::Io)?;
    if !fetch.status.success() {
        let _ = probe_run(
            host,
            ["git", "-C", wt.as_str(), "update-ref", "-d", &probe_ref],
        );
        return Err(Error::Command {
            cmd: format!("git -C {wt} fetch --no-tags origin -- {refspec}"),
            status: fetch.status.to_string(),
            stderr: String::from_utf8_lossy(&fetch.stderr).into_owned(),
        });
    }

    after_fetch();
    let base_sha = probe_head_sha(host, worktree, &format!("{probe_ref}^{{commit}}"))?;
    let cleanup = probe_run(
        host,
        [
            "git",
            "-C",
            wt.as_str(),
            "update-ref",
            "-d",
            &probe_ref,
            &base_sha,
        ],
    )
    .map_err(Error::Io)?;
    if !cleanup.status.success() {
        return Err(Error::Command {
            cmd: format!("git -C {wt} update-ref -d {probe_ref} {base_sha}"),
            status: cleanup.status.to_string(),
            stderr: String::from_utf8_lossy(&cleanup.stderr).into_owned(),
        });
    }
    Ok(base_sha)
}

fn resolve_probe_base(
    project: &Project,
    workflow: Option<&Workflow>,
    task: &Issue,
) -> Result<String> {
    let fallback;
    let workflow = match workflow {
        Some(workflow) => workflow,
        None => {
            fallback = shelbi_core::default_workflow();
            &fallback
        }
    };
    // Dependency branches can be the resolved base, so probe must use the
    // same lifecycle authority as branch cutting. Tasks without dependencies
    // do not need state IO and remain easy to probe in local-only fixtures.
    let all_tasks = if task.depends_on.is_empty() {
        Vec::new()
    } else {
        // Base resolution needs a dependency's branch, and a dep can be in any
        // column (including terminal `done`), so it needs the full board — but
        // this runs per-probe, so take the cheap cached scopes rather than the
        // live `state=all` sweep.
        board_from_caches(project)?
    };
    crate::lifecycle::resolve_base_branch(project, workflow, task, &all_tasks)
}

/// Resolve the probe's origin identity together with the exact push target
/// that produced it. The push target is the credential-free remote the probe
/// reads the still-published task tip from (see [`optional_remote_branch_sha`]
/// in `probe_in_workflow`), so it must be resolved once alongside the identity
/// rather than re-derived from a mutable remote name later.
fn lookup_probe_repository_identity(
    hosting: &shelbi_state::git_host::Capabilities,
    host: &Host,
    repository_anchor: &str,
) -> Result<(RepositoryIdentity, String)> {
    // Off GitHub there is nothing for `gh` to identify: the identity is the
    // remote git names, or the repository itself when there is none.
    if !hosting.on_github() {
        return crate::git::local_repository_identity(host, repository_anchor, hosting.has_origin());
    }
    match lookup_origin_repository_with_push_target(host, repository_anchor) {
        Ok(resolved) => Ok(resolved),
        Err(github_error) => {
            // Hermetic/local-only probes have no GitHub object id. Preserve a
            // deterministic identity for their filesystem origin; network
            // repositories must resolve through GitHub or fail closed.
            let selector = lookup_origin_repository_selector(host, repository_anchor)?;
            if !std::path::Path::new(&selector).is_absolute() {
                return Err(github_error);
            }
            Ok((
                RepositoryIdentity {
                    id: format!("local:{selector}"),
                    name_with_owner: selector.clone(),
                    selector: selector.clone(),
                    host: "local".into(),
                },
                // A local filesystem origin is its own credential-free push
                // target, usable directly as an `ls-remote` remote.
                selector,
            ))
        }
    }
}

fn resolve_workspace<'a>(
    project: &'a Project,
    task: &Issue,
) -> Result<(Machine, &'a WorkspaceSpec)> {
    let workspace_name = task.assigned_to.as_deref().ok_or_else(|| {
        Error::Other(format!(
            "task `{}` has no assigned workspace — assign one before probing",
            task.id
        ))
    })?;
    let workspace = project.workspace(workspace_name).ok_or_else(|| {
        Error::Other(format!(
            "workspace `{}` (assigned to task `{}`) is not declared in project `{}`",
            workspace_name, task.id, project.name
        ))
    })?;
    let machine = project
        .machine(&workspace.machine)
        .ok_or_else(|| Error::UnknownMachine(workspace.machine.clone()))?
        .clone();
    Ok((machine, workspace))
}

// ---------------------------------------------------------------------------
// local_checks

#[allow(clippy::too_many_arguments)]
fn probe_local_checks(
    host: &Host,
    worktree: &std::path::Path,
    shared_cargo_target: &std::path::Path,
    shared_node_cache: &std::path::Path,
    expected_head: &str,
    project: &Project,
    workflow: Option<&Workflow>,
    task: &Issue,
) -> Result<Vec<LocalCheck>> {
    let commands = checks_for_task_in_workflow(project, workflow, task);
    if commands.is_empty() {
        return Ok(Vec::new());
    }

    ensure_worktree_present(host, worktree)?;
    bootstrap_isolated_node_dependencies(host, worktree, shared_node_cache, expected_head)?;

    // Best-effort log file on the hub. A failure here just means the log
    // is missing; it doesn't block the probe.
    let log_path = log_file_path(&task.id).ok();
    if let Some(p) = &log_path {
        let _ = init_log(p, &task.id, commands.len());
    }

    let mut out = Vec::with_capacity(commands.len());
    for cmd in commands {
        let mut res =
            run_one_check_with_shared_cargo_target(host, worktree, &cmd, Some(shared_cargo_target));
        let checkout_changed = verify_check_checkout(host, worktree, expected_head, &mut res)?;
        if let Some(p) = &log_path {
            let _ = append_log(p, &res);
        }
        out.push(res);
        if checkout_changed {
            // Even ignored build artifacts may now have been derived from
            // changed source. Do not let a later check observe them.
            break;
        }
    }
    Ok(out)
}

/// Keep every command in a multi-check probe pinned to the same commit. Build
/// artifacts in ignored paths may survive for later checks, but changes to
/// tracked/index content, a moved HEAD, or new non-ignored source files make
/// the check fail and stop the sequence before another command can observe
/// state derived from those changes.
fn verify_check_checkout(
    host: &Host,
    worktree: &std::path::Path,
    expected_head: &str,
    check: &mut LocalCheck,
) -> Result<bool> {
    let wt = worktree.to_string_lossy().into_owned();
    let actual_head = probe_head_sha(host, worktree, "HEAD^{commit}")?;
    let status = probe_run_capture(
        host,
        [
            "git",
            "-C",
            wt.as_str(),
            "status",
            "--porcelain=v1",
            "--untracked-files=all",
        ],
    )?;
    if actual_head == expected_head && status.trim().is_empty() {
        return Ok(false);
    }

    if check.exit_code == 0 {
        check.exit_code = 1;
    }
    let mut detail = Vec::new();
    if actual_head != expected_head {
        detail.push(format!("HEAD moved to {actual_head}"));
    }
    if !status.trim().is_empty() {
        detail.push(format!("working tree changed: {}", status.trim()));
    }
    let combined = format!(
        "{}\nshelbi: local check changed the isolated checkout ({}) - remaining local checks \
         were skipped so no result can drift from probed commit {expected_head}",
        check.output_tail.trim_end(),
        detail.join("; ")
    );
    check.output_tail = tail_lines(&combined, OUTPUT_TAIL_LINES);
    Ok(true)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum NodeManagerKind {
    Npm,
    Pnpm,
    Yarn,
    Bun,
}

impl NodeManagerKind {
    fn name(self) -> &'static str {
        match self {
            Self::Npm => "npm",
            Self::Pnpm => "pnpm",
            Self::Yarn => "yarn",
            Self::Bun => "bun",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct NodeInstaller {
    kind: NodeManagerKind,
    use_corepack: bool,
    yarn_modern: bool,
    declared_version: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct DeclaredNodeManager {
    kind: NodeManagerKind,
    raw: String,
    version: Option<String>,
}

#[derive(Debug)]
struct NodeInstallPlan {
    installer: NodeInstaller,
    package_dirs: std::collections::BTreeSet<PathBuf>,
}

/// Install ignored Node dependencies inside the detached checkout itself.
/// The installer and frozen lockfile both come from the exact reviewed tree;
/// the assigned workspace is never a dependency source because that slot may
/// already contain another task and a running agent may mutate it at any time.
/// Only package-manager download caches are shared across probes.
fn bootstrap_isolated_node_dependencies(
    host: &Host,
    probe_worktree: &std::path::Path,
    shared_node_cache: &std::path::Path,
    expected_head: &str,
) -> Result<()> {
    verify_dependency_bootstrap_checkout(
        host,
        probe_worktree,
        expected_head,
        "before dependency installation",
    )?;

    let probe = probe_worktree.to_string_lossy().into_owned();
    let tracked_metadata = probe_run_capture(
        host,
        [
            "git",
            "-C",
            probe.as_str(),
            "ls-files",
            "-z",
            "--",
            "package.json",
            ":(glob)**/package.json",
            "package-lock.json",
            ":(glob)**/package-lock.json",
            "npm-shrinkwrap.json",
            ":(glob)**/npm-shrinkwrap.json",
            "pnpm-lock.yaml",
            ":(glob)**/pnpm-lock.yaml",
            "pnpm-workspace.yaml",
            ":(glob)**/pnpm-workspace.yaml",
            ".yarnrc.yml",
            ":(glob)**/.yarnrc.yml",
            "yarn.lock",
            ":(glob)**/yarn.lock",
            "bun.lock",
            ":(glob)**/bun.lock",
            "bun.lockb",
            ":(glob)**/bun.lockb",
        ],
    )?;

    let mut package_dirs = std::collections::BTreeSet::new();
    let mut pnpm_workspace_dirs = std::collections::BTreeSet::new();
    let mut yarn_rc_dirs = std::collections::BTreeSet::new();
    let mut lock_managers: std::collections::BTreeMap<
        PathBuf,
        std::collections::BTreeSet<NodeManagerKind>,
    > = std::collections::BTreeMap::new();
    for raw in tracked_metadata.split_terminator('\0') {
        let path = std::path::Path::new(raw);
        if !path
            .components()
            .all(|part| matches!(part, Component::Normal(_)))
        {
            return Err(Error::Other(format!(
                "refusing to bootstrap installed dependencies for unsafe tracked path `{raw}`"
            )));
        }
        let file_name = path.file_name().and_then(|name| name.to_str());
        let dir = path
            .parent()
            .unwrap_or_else(|| std::path::Path::new(""))
            .to_path_buf();
        match file_name {
            Some("package.json") => {
                package_dirs.insert(dir);
            }
            Some("pnpm-workspace.yaml") => {
                pnpm_workspace_dirs.insert(dir);
            }
            Some(".yarnrc.yml") => {
                yarn_rc_dirs.insert(dir);
            }
            Some(name) => {
                let manager = node_manager_for_lockfile(name).ok_or_else(|| {
                    Error::Other(format!(
                        "refusing to bootstrap unrecognized Node lockfile `{raw}`"
                    ))
                })?;
                lock_managers.entry(dir).or_default().insert(manager);
            }
            None => {
                return Err(Error::Other(format!(
                    "refusing to bootstrap installed dependencies for unsafe tracked path `{raw}`"
                )));
            }
        }
    }

    for (lock_root, managers) in &lock_managers {
        let pnpm_workspace_root = managers.len() == 1
            && managers.contains(&NodeManagerKind::Pnpm)
            && pnpm_workspace_dirs.contains(lock_root)
            && package_dirs
                .iter()
                .any(|package_dir| package_dir != lock_root && package_dir.starts_with(lock_root));
        if !package_dirs.contains(lock_root) && !pnpm_workspace_root {
            return Err(Error::Other(format!(
                "tracked Node lockfile at `{}` has neither a package.json at the same root nor a tracked pnpm-workspace.yaml covering child packages; refusing a non-reproducible dependency bootstrap",
                display_relative_root(lock_root)
            )));
        }
    }

    let declared_managers = package_dirs
        .iter()
        .map(|package_dir| {
            let package_json = package_dir.join("package.json");
            reviewed_package_manager(host, probe_worktree, &package_json)
                .map(|manager| (package_dir.clone(), manager))
        })
        .collect::<Result<std::collections::BTreeMap<_, _>>>()?;

    let mut yarn_modern_by_root = std::collections::BTreeMap::new();
    for (lock_root, managers) in &lock_managers {
        if managers.len() == 1 && managers.contains(&NodeManagerKind::Yarn) {
            yarn_modern_by_root.insert(
                lock_root.clone(),
                reviewed_yarn_is_modern(host, probe_worktree, lock_root, &yarn_rc_dirs)?,
            );
        }
    }

    let mut packages_by_install_root =
        std::collections::BTreeMap::<PathBuf, std::collections::BTreeSet<PathBuf>>::new();
    for package_dir in &package_dirs {
        let lock_root = package_dir
            .ancestors()
            .find(|dir| lock_managers.contains_key(*dir));
        let Some(lock_root) = lock_root else {
            return Err(Error::Other(format!(
                "tracked package `{}/package.json` is not covered by a tracked npm, pnpm, Yarn, or Bun lockfile; refusing to run checks with unpinned dependencies",
                display_relative_root(package_dir)
            )));
        };
        let managers = &lock_managers[lock_root];
        if managers.len() != 1 {
            return Err(Error::Other(format!(
                "package root `{}` contains lockfiles for multiple package managers; refusing to choose dependencies ambiguously",
                display_relative_root(lock_root)
            )));
        }
        let lock_manager = *managers
            .iter()
            .next()
            .expect("one manager after length check");
        let yarn_modern = yarn_modern_by_root.get(lock_root).copied().unwrap_or(false);
        validate_declared_package_manager(
            &package_dir.join("package.json"),
            declared_managers.get(package_dir).and_then(Option::as_ref),
            lock_manager,
            yarn_modern,
        )?;
        packages_by_install_root
            .entry(lock_root.to_path_buf())
            .or_default()
            .insert(package_dir.clone());
    }

    let mut install_roots = std::collections::BTreeMap::<PathBuf, NodeInstallPlan>::new();
    for (lock_root, covered_packages) in packages_by_install_root {
        let managers = &lock_managers[&lock_root];
        let lock_manager = *managers
            .iter()
            .next()
            .expect("one manager after length check");
        let declared_version = reconcile_declared_package_manager_versions(
            &lock_root,
            &covered_packages,
            &declared_managers,
        )?;
        let installer = node_installer_for_package(
            declared_version,
            lock_manager,
            yarn_modern_by_root
                .get(&lock_root)
                .copied()
                .unwrap_or(false),
        );
        install_roots.insert(
            lock_root,
            NodeInstallPlan {
                installer,
                package_dirs: covered_packages,
            },
        );
    }

    // A checkout hook can inject an ignored node_modules below any tracked
    // source directory, even one without its own package.json. Node's upward
    // resolution would still consume it, so remove every unreviewed tree
    // before selecting or running a local check. Tracked files are preserved.
    clear_untracked_node_modules(host, probe_worktree)?;

    let cache = shared_node_cache.to_string_lossy().into_owned();
    let mkdir = probe_run(host, ["mkdir", "-p", cache.as_str()]).map_err(Error::Io)?;
    if !mkdir.status.success() {
        return Err(Error::Command {
            cmd: format!("mkdir -p {cache}"),
            status: mkdir.status.to_string(),
            stderr: String::from_utf8_lossy(&mkdir.stderr).into_owned(),
        });
    }

    let mut dependency_candidates = std::collections::BTreeSet::new();
    for (relative_root, plan) in &install_roots {
        dependency_candidates.insert(probe_worktree.join(relative_root).join("node_modules"));
        for package_dir in &plan.package_dirs {
            dependency_candidates.insert(probe_worktree.join(package_dir).join("node_modules"));
        }
        if plan.installer.yarn_modern {
            dependency_candidates.insert(probe_worktree.join(relative_root).join(".yarn/cache"));
        }
    }

    // A checkout hook can seed any ignored workspace package, not only the
    // lock root. Clear every possible installed tree before the first package
    // manager gets a chance to traverse a monorepo.
    for dependencies in dependency_candidates
        .iter()
        .filter(|path| path.file_name().is_some_and(|name| name == "node_modules"))
    {
        clear_isolated_dependency_tree(host, dependencies)?;
    }

    for (relative_root, plan) in &install_roots {
        let package_root = probe_worktree.join(relative_root);
        let mut plan_dependency_roots = plan
            .package_dirs
            .iter()
            .map(|package_dir| probe_worktree.join(package_dir).join("node_modules"))
            .collect::<std::collections::BTreeSet<_>>();
        plan_dependency_roots.insert(package_root.join("node_modules"));

        // npm and Bun do not have Corepack's explicit `manager@version`
        // selector. Prove the executable on the probe's login-shell PATH is
        // the sole reviewed version before allowing it to interpret the lock.
        verify_direct_node_installer_version(host, &package_root, &plan.installer)?;
        for dependencies in &plan_dependency_roots {
            // An earlier package manager or even a surprising `--version`
            // implementation may have populated this plan. Re-clear it
            // immediately before the frozen install.
            clear_isolated_dependency_tree(host, dependencies)?;
        }
        verify_dependency_bootstrap_checkout(
            host,
            probe_worktree,
            expected_head,
            "after package-manager version verification",
        )?;

        if plan.installer.yarn_modern {
            let relative_cache = relative_root.join(".yarn/cache");
            clear_untracked_yarn_runtime_cache(host, probe_worktree, &relative_cache)?;
        }

        let args = node_install_args(&plan.installer, shared_node_cache, &package_root);
        let argv: Vec<&str> = args.iter().map(String::as_str).collect();
        let root = package_root.to_string_lossy().into_owned();
        let out = run_in_dir(host, &root, &argv)?;
        if !out.status.success() {
            let stderr = dependency_install_diagnostics(&out);
            return Err(Error::Command {
                cmd: format!(
                    "{} (isolated package root {})",
                    args.join(" "),
                    display_relative_root(relative_root)
                ),
                status: out.status.to_string(),
                stderr,
            });
        }
    }

    let mut dependency_roots = discover_isolated_node_modules(host, probe_worktree)?;
    for dependency in dependency_candidates
        .into_iter()
        .filter(|path| path.file_name().is_none_or(|name| name != "node_modules"))
    {
        let dependency_text = dependency.to_string_lossy().into_owned();
        let exists =
            probe_run(host, ["test", "-e", dependency_text.as_str()]).map_err(Error::Io)?;
        let is_link =
            probe_run(host, ["test", "-L", dependency_text.as_str()]).map_err(Error::Io)?;
        if exists.status.success() || is_link.status.success() {
            dependency_roots.push(dependency);
        }
    }
    validate_isolated_dependency_links(host, probe_worktree, &dependency_roots)?;
    verify_dependency_bootstrap_checkout(
        host,
        probe_worktree,
        expected_head,
        "after dependency installation",
    )
}

fn node_manager_for_lockfile(name: &str) -> Option<NodeManagerKind> {
    match name {
        "package-lock.json" | "npm-shrinkwrap.json" => Some(NodeManagerKind::Npm),
        "pnpm-lock.yaml" => Some(NodeManagerKind::Pnpm),
        "yarn.lock" => Some(NodeManagerKind::Yarn),
        "bun.lock" | "bun.lockb" => Some(NodeManagerKind::Bun),
        _ => None,
    }
}

fn reviewed_file_text(
    host: &Host,
    probe_worktree: &std::path::Path,
    path: &std::path::Path,
) -> Result<String> {
    let revision = format!("HEAD:{}", path.to_string_lossy());
    let probe = probe_worktree.to_string_lossy().into_owned();
    probe_run_capture(
        host,
        ["git", "-C", probe.as_str(), "show", revision.as_str()],
    )
}

fn reviewed_package_manager(
    host: &Host,
    probe_worktree: &std::path::Path,
    package_json: &std::path::Path,
) -> Result<Option<DeclaredNodeManager>> {
    let text = reviewed_file_text(host, probe_worktree, package_json)?;
    let json: serde_json::Value = serde_json::from_str(&text).map_err(|e| {
        Error::Other(format!(
            "cannot parse reviewed `{}` while selecting a frozen dependency installer: {e}",
            package_json.display()
        ))
    })?;
    let Some(value) = json.get("packageManager") else {
        return Ok(None);
    };
    let declared = value.as_str().ok_or_else(|| {
        Error::Other(format!(
            "reviewed `{}` has a non-string packageManager field; refusing to choose an installer",
            package_json.display()
        ))
    })?;
    let (name, version) = declared
        .split_once('@')
        .map_or((declared, None), |(name, version)| (name, Some(version)));
    let kind = match name {
        "npm" => NodeManagerKind::Npm,
        "pnpm" => NodeManagerKind::Pnpm,
        "yarn" => NodeManagerKind::Yarn,
        "bun" => NodeManagerKind::Bun,
        _ => {
            return Err(Error::Other(format!(
                "reviewed `{}` declares unsupported package manager `{declared}`",
                package_json.display()
            )));
        }
    };
    Ok(Some(DeclaredNodeManager {
        kind,
        raw: declared.to_string(),
        version: version.map(str::to_string),
    }))
}

fn validate_declared_package_manager(
    package_json: &std::path::Path,
    declared: Option<&DeclaredNodeManager>,
    lock_manager: NodeManagerKind,
    yarn_modern: bool,
) -> Result<()> {
    let Some(declared) = declared else {
        return Ok(());
    };
    if declared.kind != lock_manager {
        return Err(Error::Other(format!(
            "reviewed `{}` declares `{}`, but its covering lockfile selects {}; refusing to test mismatched dependencies",
            package_json.display(),
            declared.raw,
            lock_manager.name()
        )));
    }
    if declared.kind == NodeManagerKind::Yarn {
        if let Some(major) = declared.version.as_deref().and_then(node_version_major) {
            if (major >= 2) != yarn_modern {
                return Err(Error::Other(format!(
                    "reviewed `{}` declares `{}`, but its reviewed yarn.lock/.yarnrc.yml select Yarn {}; refusing to mix package-manager generations",
                    package_json.display(),
                    declared.raw,
                    if yarn_modern { "Berry" } else { "Classic" }
                )));
            }
        }
    }
    Ok(())
}

fn reconcile_declared_package_manager_versions(
    lock_root: &std::path::Path,
    covered_packages: &std::collections::BTreeSet<PathBuf>,
    declared_managers: &std::collections::BTreeMap<PathBuf, Option<DeclaredNodeManager>>,
) -> Result<Option<String>> {
    let mut declarations_by_version =
        std::collections::BTreeMap::<String, Vec<(PathBuf, String)>>::new();
    for package_dir in covered_packages {
        let Some(declared) = declared_managers.get(package_dir).and_then(Option::as_ref) else {
            continue;
        };
        let Some(version) = declared.version.as_ref() else {
            continue;
        };
        declarations_by_version
            .entry(version.clone())
            .or_default()
            .push((package_dir.join("package.json"), declared.raw.clone()));
    }

    if declarations_by_version.len() > 1 {
        let declarations = declarations_by_version
            .values()
            .flatten()
            .map(|(path, raw)| format!("`{}` declares `{raw}`", path.display()))
            .collect::<Vec<_>>()
            .join(", ");
        return Err(Error::Other(format!(
            "reviewed packages covered by the lockfile at `{}` declare conflicting packageManager versions ({declarations}); refusing to choose which package-manager binary interprets the reviewed lockfile",
            display_relative_root(lock_root)
        )));
    }

    Ok(declarations_by_version.into_keys().next())
}

fn reviewed_yarn_is_modern(
    host: &Host,
    probe_worktree: &std::path::Path,
    lock_root: &std::path::Path,
    yarn_rc_dirs: &std::collections::BTreeSet<PathBuf>,
) -> Result<bool> {
    let lock = reviewed_file_text(host, probe_worktree, &lock_root.join("yarn.lock"))?;
    if lock
        .lines()
        .any(|line| line.trim_start().starts_with("__metadata:"))
    {
        return Ok(true);
    }

    for rc_dir in yarn_rc_dirs
        .iter()
        .filter(|rc_dir| lock_root.starts_with(rc_dir))
    {
        let rc = reviewed_file_text(host, probe_worktree, &rc_dir.join(".yarnrc.yml"))?;
        if yarn_rc_selects_yarn_path(&rc) {
            return Ok(true);
        }
    }
    Ok(false)
}

fn yarn_rc_selects_yarn_path(contents: &str) -> bool {
    contents.lines().any(|line| {
        let trimmed = line.trim_start();
        let value = ["yarnPath:", "\"yarnPath\":", "'yarnPath':"]
            .iter()
            .find_map(|prefix| trimmed.strip_prefix(prefix))
            .map(str::trim);
        let Some(value) = value else {
            return false;
        };
        let value = value.split('#').next().unwrap_or(value).trim();
        !matches!(value, "" | "false" | "null" | "~" | "\"\"" | "''")
    })
}

fn node_installer_for_package(
    declared_version: Option<String>,
    lock_manager: NodeManagerKind,
    yarn_modern: bool,
) -> NodeInstaller {
    let use_corepack = declared_version.is_some()
        && matches!(lock_manager, NodeManagerKind::Pnpm | NodeManagerKind::Yarn);
    NodeInstaller {
        kind: lock_manager,
        use_corepack,
        yarn_modern,
        declared_version,
    }
}

fn verify_direct_node_installer_version(
    host: &Host,
    package_root: &std::path::Path,
    installer: &NodeInstaller,
) -> Result<()> {
    if installer.use_corepack
        || !matches!(installer.kind, NodeManagerKind::Npm | NodeManagerKind::Bun)
    {
        return Ok(());
    }
    let Some(declared_version) = installer.declared_version.as_deref() else {
        return Ok(());
    };

    let manager = installer.kind.name();
    let root = package_root.to_string_lossy().into_owned();
    let out = run_in_dir(host, &root, &[manager, "--version"])?;
    if !out.status.success() {
        return Err(Error::Command {
            cmd: format!("{manager} --version (isolated package root {root})"),
            status: out.status.to_string(),
            stderr: dependency_install_diagnostics(&out),
        });
    }

    let actual = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let expected = executable_version_from_package_manager(declared_version);
    if actual.trim_start_matches('v') != expected.trim_start_matches('v') {
        return Err(Error::Other(format!(
            "reviewed packageManager selects {manager}@{declared_version}, but `{manager} --version` reported `{actual}` in isolated package root `{root}`; refusing to interpret the reviewed lockfile with a different package-manager binary"
        )));
    }
    Ok(())
}

fn executable_version_from_package_manager(version: &str) -> &str {
    version
        .split_once("+sha")
        .map_or(version, |(release, _integrity)| release)
}

fn clear_untracked_node_modules(host: &Host, probe_worktree: &std::path::Path) -> Result<()> {
    let probe = probe_worktree.to_string_lossy().into_owned();
    let clean = probe_run(
        host,
        [
            "git",
            "-C",
            probe.as_str(),
            "clean",
            "-ffdx",
            "--",
            "node_modules",
            ":(glob)**/node_modules",
            ":(glob)**/node_modules/**",
        ],
    )
    .map_err(Error::Io)?;
    if !clean.status.success() {
        return Err(Error::Command {
            cmd: format!("git -C {probe} clean -ffdx -- **/node_modules"),
            status: clean.status.to_string(),
            stderr: String::from_utf8_lossy(&clean.stderr).into_owned(),
        });
    }
    Ok(())
}

fn clear_isolated_dependency_tree(host: &Host, dependencies: &std::path::Path) -> Result<()> {
    let dependencies = dependencies.to_string_lossy().into_owned();
    let remove = probe_run(host, ["rm", "-rf", dependencies.as_str()]).map_err(Error::Io)?;
    if !remove.status.success() {
        return Err(Error::Command {
            cmd: format!("rm -rf {dependencies}"),
            status: remove.status.to_string(),
            stderr: String::from_utf8_lossy(&remove.stderr).into_owned(),
        });
    }
    Ok(())
}

fn discover_isolated_node_modules(
    host: &Host,
    probe_worktree: &std::path::Path,
) -> Result<Vec<PathBuf>> {
    let probe = probe_worktree.to_string_lossy().into_owned();
    let find = probe_run(
        host,
        [
            "find",
            probe.as_str(),
            "-name",
            "node_modules",
            "-prune",
            "-print0",
        ],
    )
    .map_err(Error::Io)?;
    if !find.status.success() {
        return Err(Error::Command {
            cmd: format!("find {probe} -name node_modules -prune -print0"),
            status: find.status.to_string(),
            stderr: String::from_utf8_lossy(&find.stderr).into_owned(),
        });
    }
    find.stdout
        .split(|byte| *byte == 0)
        .filter(|path| !path.is_empty())
        .map(|path| {
            String::from_utf8(path.to_vec())
                .map(PathBuf::from)
                .map_err(|_| {
                    Error::Other(
                        "refusing to validate an installed node_modules path with non-UTF-8 bytes"
                            .into(),
                    )
                })
        })
        .collect()
}

fn clear_untracked_yarn_runtime_cache(
    host: &Host,
    probe_worktree: &std::path::Path,
    relative_cache: &std::path::Path,
) -> Result<()> {
    let probe = probe_worktree.to_string_lossy().into_owned();
    let cache = relative_cache.to_string_lossy().into_owned();
    // Remove hook-injected ignored/untracked archives while preserving every
    // reviewed zero-install archive already tracked at HEAD.
    let clean = probe_run(
        host,
        [
            "git",
            "-C",
            probe.as_str(),
            "clean",
            "-ffdx",
            "--",
            cache.as_str(),
        ],
    )
    .map_err(Error::Io)?;
    if !clean.status.success() {
        return Err(Error::Command {
            cmd: format!("git -C {probe} clean -ffdx -- {cache}"),
            status: clean.status.to_string(),
            stderr: String::from_utf8_lossy(&clean.stderr).into_owned(),
        });
    }
    Ok(())
}

fn node_version_major(version: &str) -> Option<u64> {
    let digits: String = version
        .trim_start_matches('v')
        .chars()
        .take_while(char::is_ascii_digit)
        .collect();
    digits.parse().ok()
}

fn node_install_args(
    installer: &NodeInstaller,
    shared_node_cache: &std::path::Path,
    package_root: &std::path::Path,
) -> Vec<String> {
    let cache_for = |name: &str| shared_node_cache.join(name).to_string_lossy().into_owned();
    let mut args = vec!["env".to_string(), "NODE_ENV=development".to_string()];
    match installer.kind {
        NodeManagerKind::Npm => {
            args.push(format!("NPM_CONFIG_CACHE={}", cache_for("npm")));
            args.extend(
                [
                    "npm",
                    "ci",
                    "--prefer-offline",
                    "--include=dev",
                    "--no-audit",
                    "--no-fund",
                ]
                .into_iter()
                .map(str::to_string),
            );
        }
        NodeManagerKind::Pnpm => {
            if installer.use_corepack {
                args.push("corepack".into());
                args.push(format!(
                    "pnpm@{}",
                    installer
                        .declared_version
                        .as_deref()
                        .expect("Corepack pnpm selector requires reviewed version")
                ));
            } else {
                args.push("pnpm".into());
            }
            args.extend(
                [
                    "install",
                    "--frozen-lockfile",
                    "--prefer-offline",
                    "--package-import-method=copy",
                    "--store-dir",
                ]
                .into_iter()
                .map(str::to_string),
            );
            args.push(cache_for("pnpm"));
        }
        NodeManagerKind::Yarn => {
            // A reviewed .yarnrc.yml may request hardlinks-global. Override
            // it so mutable probe checks cannot share installed file inodes
            // through the download cache.
            args.push("YARN_NM_MODE=classic".into());
            if installer.yarn_modern {
                // PnP loads dependency bytes straight from cache archives.
                // Keep that runtime cache in the disposable checkout while
                // retaining Yarn's shared global folder only as a download
                // mirror. A check can mutate its local cache without changing
                // the bytes a later probe will consume.
                args.push("YARN_ENABLE_GLOBAL_CACHE=false".into());
                args.push("YARN_ENABLE_MIRROR=true".into());
                args.push("YARN_CHECKSUM_BEHAVIOR=throw".into());
                args.push(format!("YARN_GLOBAL_FOLDER={}", cache_for("yarn-modern")));
                args.push(format!(
                    "YARN_CACHE_FOLDER={}",
                    package_root.join(".yarn/cache").to_string_lossy()
                ));
            } else {
                // Yarn Classic can opt into PnP through installConfig.pnp.
                // Override it without persisting a package.json rewrite (the
                // --disable-pnp CLI flag would remove the reviewed setting).
                args.push("YARN_PLUGNPLAY_OVERRIDE=false".into());
                args.push(format!("YARN_CACHE_FOLDER={}", cache_for("yarn-classic")));
            }
            if installer.use_corepack {
                args.push("corepack".into());
                args.push(format!(
                    "yarn@{}",
                    installer
                        .declared_version
                        .as_deref()
                        .expect("Corepack Yarn selector requires reviewed version")
                ));
            } else {
                args.push("yarn".into());
            }
            args.push("install".into());
            args.push(if installer.yarn_modern {
                "--immutable".into()
            } else {
                "--frozen-lockfile".into()
            });
            if !installer.yarn_modern {
                args.push("--production=false".into());
            }
        }
        NodeManagerKind::Bun => {
            args.push(format!("BUN_INSTALL_CACHE_DIR={}", cache_for("bun")));
            args.extend(
                ["bun", "install", "--frozen-lockfile", "--backend=copyfile"]
                    .into_iter()
                    .map(str::to_string),
            );
        }
    }
    args
}

fn dependency_install_diagnostics(out: &Output) -> String {
    let stderr = String::from_utf8_lossy(&out.stderr);
    let stdout = String::from_utf8_lossy(&out.stdout);
    match (stderr.trim(), stdout.trim()) {
        ("", "") => "dependency installer failed without output".into(),
        ("", stdout) => stdout.to_string(),
        (stderr, "") => stderr.to_string(),
        (stderr, stdout) => format!("{stderr}\n{stdout}"),
    }
}

fn display_relative_root(path: &std::path::Path) -> String {
    if path.as_os_str().is_empty() {
        ".".into()
    } else {
        path.to_string_lossy().into_owned()
    }
}

fn verify_dependency_bootstrap_checkout(
    host: &Host,
    probe_worktree: &std::path::Path,
    expected_head: &str,
    phase: &str,
) -> Result<()> {
    let actual_head = probe_head_sha(host, probe_worktree, "HEAD^{commit}")?;
    let probe = probe_worktree.to_string_lossy().into_owned();
    let status = probe_run_capture(
        host,
        [
            "git",
            "-C",
            probe.as_str(),
            "status",
            "--porcelain=v1",
            "--untracked-files=all",
        ],
    )?;
    if actual_head == expected_head && status.trim().is_empty() {
        return Ok(());
    }
    Err(Error::Other(format!(
        "isolated Zen checkout changed {phase}: expected HEAD {expected_head}, found {actual_head}{}; refusing to run local checks against mutable or unreviewed content",
        if status.trim().is_empty() {
            String::new()
        } else {
            format!(" with working tree changes `{}`", status.trim())
        }
    )))
}

fn validate_isolated_dependency_links(
    host: &Host,
    probe_worktree: &std::path::Path,
    dependency_roots: &[PathBuf],
) -> Result<()> {
    if dependency_roots.is_empty() {
        return Ok(());
    }

    // One remote round trip collects path/target NUL-delimited pairs. `find`
    // does not follow links, so a hostile cycle cannot make the scan recurse
    // outside the disposable worktree.
    let probe = probe_worktree.to_string_lossy().into_owned();
    let scan_script = r#"find "$1" -type l -exec sh -c '
for link do
    printf "%s\\000" "$link" || exit 1
    readlink "$link" || exit 1
    printf "\\000" || exit 1
done
' sh {} +"#;
    let out = probe_run(host, ["sh", "-c", scan_script, "sh", probe.as_str()])
        .map_err(Error::Io)?;
    if !out.status.success() {
        return Err(Error::Command {
            cmd: format!("find {probe} -type l -exec readlink"),
            status: out.status.to_string(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        });
    }
    let stdout = String::from_utf8_lossy(&out.stdout);
    if stdout.contains('\u{fffd}') {
        return Err(Error::Other(
            "refusing to validate installed dependency links with non-UTF-8 paths".into(),
        ));
    }
    let fields: Vec<&str> = stdout.split_terminator('\0').collect();
    if !fields.len().is_multiple_of(2) {
        return Err(Error::Other(
            "installed dependency link scan returned an incomplete path/target pair".into(),
        ));
    }

    let probe_root = normalize_absolute_path(probe_worktree).ok_or_else(|| {
        Error::Other(format!(
            "isolated Zen probe path `{}` is not a safe absolute path",
            probe_worktree.display()
        ))
    })?;
    let dependency_roots: Vec<PathBuf> = dependency_roots
        .iter()
        .map(|path| {
            normalize_absolute_path(path).ok_or_else(|| {
                Error::Other(format!(
                    "isolated dependency path `{}` is not a safe absolute path",
                    path.display()
                ))
            })
        })
        .collect::<Result<_>>()?;
    let mut links = std::collections::HashMap::new();
    for pair in fields.as_chunks::<2>().0 {
        let path = normalize_absolute_path(std::path::Path::new(pair[0])).ok_or_else(|| {
            Error::Other(format!(
                "installed dependency link `{}` is not a safe absolute path",
                pair[0]
            ))
        })?;
        let target = pair[1].strip_suffix('\n').unwrap_or(pair[1]);
        links.insert(path, PathBuf::from(target));
    }

    for link in links
        .keys()
        .filter(|link| dependency_roots.iter().any(|root| link.starts_with(root)))
    {
        let resolved = resolve_link_path(link, &links).ok_or_else(|| {
            Error::Other(format!(
                "installed dependency link `{}` has a cyclic or unsafe target; refusing to run \
                 isolated Zen checks",
                link.display()
            ))
        })?;
        if !resolved.starts_with(&probe_root) {
            return Err(Error::Other(format!(
                "installed dependency link `{}` resolves outside the isolated Zen checkout to \
                 `{}`; refusing to run checks because writes could escape into persistent state",
                link.display(),
                resolved.display()
            )));
        }
    }
    Ok(())
}

fn normalize_absolute_path(path: &std::path::Path) -> Option<PathBuf> {
    if !path.is_absolute() {
        return None;
    }
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Prefix(prefix) => normalized.push(prefix.as_os_str()),
            Component::RootDir => normalized.push(std::path::MAIN_SEPARATOR_STR),
            Component::CurDir => {}
            Component::ParentDir => {
                if !normalized.pop() {
                    return None;
                }
            }
            Component::Normal(part) => normalized.push(part),
        }
    }
    Some(normalized)
}

fn resolve_link_path(
    start: &std::path::Path,
    links: &std::collections::HashMap<PathBuf, PathBuf>,
) -> Option<PathBuf> {
    if !start.is_absolute() {
        return None;
    }
    let mut pending = owned_path_components(start);
    let mut resolved = PathBuf::new();
    let mut followed_links = 0usize;

    while let Some(component) = pending.pop_front() {
        match component {
            OwnedPathComponent::Prefix(prefix) => {
                resolved.clear();
                resolved.push(prefix);
            }
            OwnedPathComponent::RootDir => {
                resolved.clear();
                resolved.push(std::path::MAIN_SEPARATOR_STR);
            }
            OwnedPathComponent::CurDir => {}
            OwnedPathComponent::ParentDir => {
                if !resolved.pop() {
                    return None;
                }
            }
            OwnedPathComponent::Normal(part) => {
                resolved.push(part);
                let Some(target) = links.get(&resolved) else {
                    continue;
                };
                followed_links += 1;
                if followed_links > 128 || !resolved.pop() {
                    return None;
                }

                // Process the target before the original remainder. This is
                // intentionally component-by-component: for a target such as
                // `bridge/../file`, the kernel resolves `bridge` before it
                // applies `..`, and the validator must do the same.
                let mut target_components = owned_path_components(target);
                while let Some(target_component) = target_components.pop_back() {
                    pending.push_front(target_component);
                }
            }
        }
    }
    resolved.is_absolute().then_some(resolved)
}

#[derive(Clone)]
enum OwnedPathComponent {
    Prefix(std::ffi::OsString),
    RootDir,
    CurDir,
    ParentDir,
    Normal(std::ffi::OsString),
}

fn owned_path_components(path: &std::path::Path) -> std::collections::VecDeque<OwnedPathComponent> {
    path.components()
        .map(|component| match component {
            Component::Prefix(prefix) => {
                OwnedPathComponent::Prefix(prefix.as_os_str().to_os_string())
            }
            Component::RootDir => OwnedPathComponent::RootDir,
            Component::CurDir => OwnedPathComponent::CurDir,
            Component::ParentDir => OwnedPathComponent::ParentDir,
            Component::Normal(part) => OwnedPathComponent::Normal(part.to_os_string()),
        })
        .collect()
}

/// Refuse to launch any check whose `cd <worktree>` would silently land
/// in `$HOME`. The local-host case is the easy one to detect: just stat
/// the path. For SSH hosts we let the remote shell surface its own cd
/// error rather than round-trip a separate "does the path exist" probe —
/// it still surfaces in the `output_tail` for the very first check.
fn ensure_worktree_present(host: &Host, worktree: &std::path::Path) -> Result<()> {
    if matches!(host, Host::Local) && !worktree.exists() {
        return Err(Error::Other(format!(
            "workspace worktree `{}` does not exist on disk — \
             dispatch the task to its workspace before probing, \
             or remove the stale assignment from the task",
            worktree.display()
        )));
    }
    Ok(())
}

#[cfg(test)]
fn run_one_check(host: &Host, worktree: &std::path::Path, cmd: &str) -> LocalCheck {
    run_one_check_with_shared_cargo_target(host, worktree, cmd, None)
}

fn run_one_check_with_shared_cargo_target(
    host: &Host,
    worktree: &std::path::Path,
    cmd: &str,
    shared_cargo_target: Option<&std::path::Path>,
) -> LocalCheck {
    let wt = worktree.to_string_lossy().into_owned();
    // We `cd` into the worktree first because some checks care about the
    // working directory, not just argv[0]'s path — anything that walks up
    // to a project root (Cargo.toml / package.json / pyproject.toml /
    // go.mod / mix.exs / Gemfile / ...) breaks if launched from `$HOME`.
    let cargo_setup = shared_cargo_target
        .map(|target| {
            format!(
                "export CARGO_TARGET_DIR={}; ",
                shell_escape(&target.to_string_lossy())
            )
        })
        .unwrap_or_default();
    let script = format!("{cargo_setup}cd {} && {}", shell_escape(&wt), cmd);

    let started = Instant::now();
    let output = run_check_script(host, &script);
    let elapsed = started.elapsed();

    let (exit_code, stdout, stderr) = match output {
        Ok(o) => {
            let code = o.status.code().unwrap_or(-1);
            (
                code,
                String::from_utf8_lossy(&o.stdout).into_owned(),
                String::from_utf8_lossy(&o.stderr).into_owned(),
            )
        }
        // The timeout / launch-failure notes are shelbi diagnostics, not tool
        // output; route them through the stderr slot so they tail like any
        // single-stream failure (there is no real stdout report to preserve
        // alongside them in these cases).
        Err(e) if e.kind() == std::io::ErrorKind::TimedOut => (
            LOCAL_CHECK_TIMED_OUT_EXIT,
            String::new(),
            format!(
                "(shelbi: check exceeded the {}s local-check timeout and was terminated. \
                 This bound keeps a wedged check from stalling `shelbi zen probe` on a \
                 loaded machine — the full suite runs in CI. Raise \
                 SHELBI_LOCAL_CHECK_TIMEOUT_SECS if this check is legitimately slower.)\n",
                local_check_timeout().as_secs()
            ),
        ),
        Err(e) => (
            -1,
            String::new(),
            format!("(shelbi: failed to launch command: {e})\n"),
        ),
    };

    let tail = build_output_tail(&stdout, &stderr, OUTPUT_TAIL_LINES);
    let tail = augment_command_not_found(host, cmd, exit_code, tail);

    LocalCheck {
        command: cmd.to_string(),
        exit_code,
        duration_ms: ms_truncating(elapsed),
        output_tail: tail,
    }
}

/// Run a check script through a login shell so the user's rc files
/// (~/.zprofile, ~/.bash_profile, etc.) populate `PATH` with tools
/// installed via rustup, asdf, mise, nvm, pyenv, rbenv, volta, or
/// homebrew before the check runs.
///
/// The hub process can inherit a stripped-down `PATH` when it's launched
/// outside the user's terminal — from launchd / Spotlight, or from a
/// tmux server that itself started in a non-login context — so trusting
/// the inherited environment isn't enough. Same trick `workspace.rs`,
/// `spawn.rs`, and [`run_in_dir`] use to keep agent launches and
/// `gh`/`git` calls finding the same tools the user sees in their own
/// terminal — see [`login_shell_prefix`] for the host-specific shell
/// resolution.
fn run_check_script(host: &Host, script: &str) -> std::io::Result<Output> {
    run_login_shell_script_with_deadline(host, script, local_check_timeout())
}

/// Default wall-clock budget for a single Zen local check. Generous enough
/// that a cold `cargo build && cargo test --workspace` on a slow-but-healthy
/// machine finishes comfortably, but bounded so a wedged check (the loaded-hub
/// hang that traps workers in multi-hour verification loops) fails fast
/// instead of stalling `shelbi zen probe` and the orchestrator behind it.
const DEFAULT_LOCAL_CHECK_TIMEOUT: Duration = Duration::from_secs(20 * 60);

/// Exit code reported for a check killed by [`local_check_timeout`]. Matches
/// GNU `timeout(1)`'s convention so the number reads the same to anyone who
/// has seen a shell `timeout` fire.
const LOCAL_CHECK_TIMED_OUT_EXIT: i32 = 124;

/// Per-check wall-clock budget, overridable via `SHELBI_LOCAL_CHECK_TIMEOUT_SECS`
/// for the rare host whose legitimate suite genuinely runs longer than the
/// default (or a test that wants a tiny budget). A value of `0` — or any
/// unparseable value — falls back to the default rather than disabling the
/// guard, since "no timeout" is the failure mode this exists to prevent.
fn local_check_timeout() -> Duration {
    match std::env::var("SHELBI_LOCAL_CHECK_TIMEOUT_SECS") {
        Ok(raw) => match raw.trim().parse::<u64>() {
            Ok(secs) if secs > 0 => Duration::from_secs(secs),
            _ => DEFAULT_LOCAL_CHECK_TIMEOUT,
        },
        Err(_) => DEFAULT_LOCAL_CHECK_TIMEOUT,
    }
}

/// Wall-clock ceiling on a single probe-internal subprocess (a `git`, `sh`,
/// `mkdir`, `test`, `find`, or `rm` invocation routed through [`probe_run`] /
/// [`probe_run_capture`]). Matches `git.rs`'s `GIT_OP_DEADLINE`: generous
/// enough that no healthy single git/sh op brushes it, low enough that a
/// wedged one fails the probe in a couple of minutes instead of freezing it.
///
/// The user-supplied *local checks* keep their own, much larger budget
/// ([`local_check_timeout`]); this bounds only the fixed plumbing Zen runs
/// around them. Without it a single stuck child — on a machine already loaded
/// by a worker's or `shelbi zen probe`'s own `cargo test --workspace` — stalls
/// the probe indefinitely, and in the test suite parks every probe test queued
/// behind the shared lock. The long dependency *install* is not routed here;
/// it goes through `run_in_dir`, which carries its own deadline.
const PROBE_OP_DEADLINE: Duration = Duration::from_secs(120);

/// [`shelbi_ssh::run`] with a [`PROBE_OP_DEADLINE`] wall-clock bound. Every
/// probe primitive shells out through this (never `shelbi_ssh::run` directly)
/// so no probe subprocess can hang the probe. A timeout surfaces as
/// `ErrorKind::TimedOut`, which callers already map to `Error::Io`.
fn probe_run<I, S>(host: &Host, argv: I) -> std::io::Result<Output>
where
    I: IntoIterator<Item = S>,
    S: AsRef<std::ffi::OsStr>,
{
    shelbi_ssh::run_with_deadline(host, argv, PROBE_OP_DEADLINE)
}

/// [`shelbi_ssh::run_capture`] with a [`PROBE_OP_DEADLINE`] wall-clock bound.
/// Same rationale as [`probe_run`]; preserves `run_capture`'s `Error::Command`
/// / ControlMaster-annotation contract on non-zero exit.
pub(crate) fn probe_run_capture<I, S>(host: &Host, argv: I) -> Result<String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<std::ffi::OsStr>,
{
    shelbi_ssh::run_capture_with_deadline(host, argv, PROBE_OP_DEADLINE)
}

/// If the check exited 127 (POSIX "command not found"), append a shelbi
/// hint that names the first token tried and what was searched. The hint
/// is templated on the user's actual command — no specific tool name is
/// baked into the binary, so this stays language-agnostic.
fn augment_command_not_found(host: &Host, cmd: &str, exit_code: i32, tail: String) -> String {
    if exit_code != 127 {
        return tail;
    }
    let Some(tool) = cmd.split_whitespace().next() else {
        return tail;
    };
    let (shell, _) = login_shell_prefix(host);
    // Strip a trailing `;` / `&&` / `|` if someone happened to chain on
    // the first token (`foo; bar`) — the human-readable name is just `foo`.
    let tool = tool.trim_end_matches([';', '&', '|']);
    let hint = format!(
        "shelbi: `{tool}` was not found on the login-shell PATH \
         (checked via `{shell} -lc 'command -v {tool}'`). \
         Install it or add it to PATH in your login shell's rc \
         (e.g. ~/.zprofile, ~/.bash_profile)."
    );
    let mut out = tail;
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
    out.push_str(&hint);
    out
}

/// How many trailing lines of combined output to keep per check.
pub const OUTPUT_TAIL_LINES: usize = 40;

fn ms_truncating(d: Duration) -> u64 {
    // Saturating cast: a check that ran for >500 million years truncates to
    // u64::MAX rather than overflowing. Realistic local checks fit in u64 ms
    // by ~10 orders of magnitude; this is just defensive against
    // pathological `Duration` values from tests.
    u64::try_from(d.as_millis()).unwrap_or(u64::MAX)
}

/// Build a check's `output_tail` from its captured streams, keeping the tail of
/// each independently when both carried output.
///
/// A check's actionable detail doesn't always live on the same stream. `cargo
/// build` and `cargo clippy` write their errors to stderr, but `cargo test`
/// prints the failing test's name, its `---- <test> stdout ----` block, the
/// `failures:` summary, and each binary's `test result: FAILED` line to
/// *stdout* — stderr carries only the `Running <binary>` lines and the trailing
/// `error: test failed`. A single concatenated tail (stdout then stderr, last
/// `n` lines) therefore buries the whole stdout failure report behind that
/// trailing stderr noise, so the log ends up unable to say which test failed or
/// why — the visibility bug this guards against. When both streams carried
/// output we keep the tail of *each*, labeled, so neither is lost; when only one
/// did we keep just that one, header-free (the common single-stream case).
fn build_output_tail(stdout: &str, stderr: &str, n: usize) -> String {
    let out = tail_lines(stdout, n);
    let err = tail_lines(stderr, n);
    match (out.is_empty(), err.is_empty()) {
        (true, true) => String::new(),
        (false, true) => out,
        (true, false) => err,
        (false, false) => format!("---- stdout ----\n{out}\n---- stderr ----\n{err}"),
    }
}

/// Return the last `n` non-empty trailing lines of `s`, joined with `\n`.
/// We trim the trailing blank line (most command output ends with one) so
/// the limit reflects what a human sees on screen, not the raw line count.
fn tail_lines(s: &str, n: usize) -> String {
    let trimmed = s.trim_end_matches('\n');
    let lines: Vec<&str> = trimmed.lines().collect();
    let start = lines.len().saturating_sub(n);
    lines[start..].join("\n")
}

fn shell_escape(s: &str) -> String {
    // Single-quote, doubled-up for any embedded single quotes. Works for
    // POSIX shells which is what `sh -c` invokes on every supported host.
    let mut out = String::with_capacity(s.len() + 2);
    out.push('\'');
    for c in s.chars() {
        if c == '\'' {
            out.push_str("'\\''");
        } else {
            out.push(c);
        }
    }
    out.push('\'');
    out
}

fn log_file_path(task_id: &str) -> Result<PathBuf> {
    let dir = shelbi_state::shelbi_home()?.join("logs");
    Ok(dir.join(format!("zen-{task_id}.log")))
}

fn init_log(path: &std::path::Path, task_id: &str, n_checks: usize) -> std::io::Result<()> {
    use std::fs::OpenOptions;
    use std::io::Write;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    // Truncate on each probe — the log is for this run, not history.
    let mut f = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .open(path)?;
    writeln!(
        f,
        "# shelbi zen probe — task {task_id} — {n_checks} check(s)"
    )?;
    Ok(())
}

fn append_log(path: &std::path::Path, check: &LocalCheck) -> std::io::Result<()> {
    use std::fs::OpenOptions;
    use std::io::Write;
    let mut f = OpenOptions::new().create(true).append(true).open(path)?;
    writeln!(f)?;
    writeln!(
        f,
        "$ {} (exit {}, {}ms)",
        check.command, check.exit_code, check.duration_ms
    )?;
    f.write_all(check.output_tail.as_bytes())?;
    if !check.output_tail.ends_with('\n') {
        writeln!(f)?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// merge_conflict

fn probe_merge_conflict(
    host: &Host,
    worktree: &std::path::Path,
    branch: &str,
    main: &str,
) -> Result<ConflictProbe> {
    let wt = worktree.to_string_lossy().into_owned();

    // Use `git merge-tree --write-tree` (the new variant, git >= 2.38) to
    // simulate a merge without touching any working tree. On success it
    // prints the merged tree OID; on conflict it exits non-zero and prints
    // conflict information we can parse for file names. This is
    // dramatically simpler than spinning up a temp worktree, and has no
    // cleanup obligation — the spirit of "abort regardless of outcome" is
    // satisfied because nothing was ever mutated.
    let out = probe_run(
        host,
        [
            "git",
            "-C",
            wt.as_str(),
            "merge-tree",
            "--write-tree",
            "--name-only",
            main,
            branch,
        ],
    )
    .map_err(Error::Io)?;

    let exit_code = out.status.code().unwrap_or(-1);
    if exit_code == 0 {
        return Ok(ConflictProbe::default());
    }
    if exit_code != 1 {
        // Anything other than 0 (clean) or 1 (conflict) is a hard error
        // — bad ref, missing main, etc. Surface it rather than masking
        // it as a conflict report.
        return Err(Error::Command {
            cmd: format!("git -C {wt} merge-tree --write-tree --name-only {main} {branch}"),
            status: out.status.to_string(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        });
    }

    // Exit 1 = conflicts. With --name-only the conflicted-file section is
    // a list of paths separated from the trailing informational messages
    // by a blank line. Stop at the first blank line so we don't slurp in
    // "Auto-merging foo.rs" etc.
    let stdout = String::from_utf8_lossy(&out.stdout);
    let mut lines = stdout.lines();
    let _tree_oid = lines.next(); // first line is the merged tree OID
    let files: Vec<String> = lines
        .take_while(|l| !l.trim().is_empty())
        .map(|l| l.trim().to_string())
        .collect();
    Ok(ConflictProbe {
        conflicts: true,
        files,
    })
}

// ---------------------------------------------------------------------------
// rebase divergence

/// Detect — without landing anything — whether replaying `head` onto `base`
/// with a sequential `git rebase` conflicts.
///
/// [`probe_merge_conflict`] models the mechanical, endpoint-to-endpoint 3-way
/// merge that GitHub's squash-merge (`gh pr merge --squash`) performs: it
/// collapses the whole branch to a single tree and merges that against the base
/// against their common merge-base. That collapse can silently auto-resolve a
/// delete/modify divergence — content the base *deleted* after the branch's
/// merge-base, which the branch still carries or touches — as a *non-conflict*,
/// yielding a tree that reintroduces what the base removed (a silent semantic
/// revert of a sibling change). A sequential `git rebase`, which replays each
/// branch commit in turn, still surfaces that same divergence as a conflict.
///
/// So a clean `merge-tree` is *not* sufficient evidence that the branch
/// integrates safely: the merge can undo a sibling change a rebase would refuse
/// to apply. This runs the rebase in a throwaway detached worktree — it never
/// fetches and never rewrites the durable task ref, so it is safe under
/// [`RebasePolicy::AsIs`], whose landing path skips the real rebase and would
/// otherwise report such a branch as cleanly mergeable — and returns the
/// conflicting paths so the dry-run's existing `rebase-conflict` gate can block
/// it instead of waving it through.
fn probe_rebase_would_conflict(
    host: &Host,
    repository_anchor: &std::path::Path,
    head: &str,
    base: &str,
) -> Result<ConflictProbe> {
    Ok(match trial_rebase(host, repository_anchor, head, base)? {
        TrialRebase::Clean { .. } => ConflictProbe::default(),
        TrialRebase::Conflict(files) => ConflictProbe {
            conflicts: true,
            files,
        },
    })
}

/// How a rebase that lands nowhere came out.
enum TrialRebase {
    /// Every commit replayed; `tree` is what the rebased tip holds.
    Clean { tree: String },
    /// A commit didn't apply; the conflicting paths.
    Conflict(Vec<String>),
}

/// Rebase `head` onto `base` in a scratch worktree that is always removed. Its
/// commits are unsigned, since none of them outlives this call.
fn trial_rebase(
    host: &Host,
    repository_anchor: &std::path::Path,
    head: &str,
    base: &str,
) -> Result<TrialRebase> {
    let anchor = repository_anchor.to_string_lossy().into_owned();

    // A branch that already contains the base tip cannot diverge from it: a
    // rebase would be a no-op. Skip the worktree churn for the common
    // up-to-date case (and for a stale base that is itself the merge-base,
    // where there is nothing to replay and nothing to detect).
    let ancestor = probe_run(
        host,
        [
            "git",
            "-C",
            anchor.as_str(),
            "merge-base",
            "--is-ancestor",
            base,
            head,
        ],
    )
    .map_err(Error::Io)?;
    if ancestor.status.success() {
        let tree = probe_head_sha(host, repository_anchor, &format!("{head}^{{tree}}"))?;
        return Ok(TrialRebase::Clean { tree });
    }

    let scratch = unique_probe_worktree_path(repository_anchor, "rebase-divergence");
    add_probe_worktree(host, repository_anchor, &scratch, head)?;
    let trial = trial_rebase_in(host, &scratch, base);
    let cleanup = remove_probe_worktree(host, repository_anchor, &scratch);
    match (trial, cleanup) {
        (Ok(trial), Ok(())) => Ok(trial),
        (Err(trial_err), _) => Err(trial_err),
        (Ok(_), Err(cleanup_err)) => Err(cleanup_err),
    }
}

/// Run and evaluate the detached rebase inside an already-added scratch
/// worktree. Split out so [`trial_rebase`] can always remove the worktree
/// afterward regardless of the rebase outcome.
fn trial_rebase_in(host: &Host, scratch: &std::path::Path, base: &str) -> Result<TrialRebase> {
    let wt = scratch.to_string_lossy().into_owned();
    // `--no-update-refs` so a user's `rebase.updateRefs=true` never rewrites a
    // sibling ref that happens to point into this detached history.
    let out = probe_run(
        host,
        [
            "git",
            "-C",
            wt.as_str(),
            "rebase",
            "--no-update-refs",
            "--no-gpg-sign",
            base,
        ],
    )
    .map_err(Error::Io)?;
    if out.status.success() {
        let tree = probe_head_sha(host, scratch, "HEAD^{tree}")?;
        return Ok(TrialRebase::Clean { tree });
    }

    // Capture the unmerged paths before aborting — `git rebase --abort` forgets
    // them. `--diff-filter=U` lists exactly the conflicted files.
    let files: Vec<String> = probe_run_capture(
        host,
        [
            "git",
            "-C",
            wt.as_str(),
            "diff",
            "--name-only",
            "--diff-filter=U",
        ],
    )
    .map(|s| {
        s.lines()
            .map(|l| l.trim().to_string())
            .filter(|l| !l.is_empty())
            .collect()
    })
    .unwrap_or_default();

    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    let _ = probe_run(host, ["git", "-C", wt.as_str(), "rebase", "--abort"]);

    if files.is_empty() {
        // A non-zero rebase with no unmerged paths is not a content conflict —
        // it is some other failure (a missing committer identity, a hook, an
        // empty-commit stop). Surface it rather than mislabel it a conflict or,
        // worse, swallow it and imply the branch integrates cleanly.
        return Err(Error::Command {
            cmd: format!("git -C {wt} rebase --no-update-refs --no-gpg-sign {base}"),
            status: out.status.to_string(),
            stderr,
        });
    }
    Ok(TrialRebase::Conflict(files))
}

// ---------------------------------------------------------------------------
// diff_size

fn probe_diff_size(
    host: &Host,
    worktree: &std::path::Path,
    from: &str,
    to: &str,
    three_dot: bool,
) -> Result<DiffSize> {
    let wt = worktree.to_string_lossy().into_owned();
    // The probe measures `base..integration` two-dot: the integration commit's
    // sole parent is the base, so that is exactly what landing changes, and a
    // revert of work already on the base shows up as removals. Without an
    // integration commit it falls back to the branch's three-dot `base...head`
    // (merge-base) diff, which ignores churn that landed on the base after the
    // branch was cut instead of counting it as spurious removals.
    let range = if three_dot {
        format!("{from}...{to}")
    } else {
        format!("{from}..{to}")
    };
    let stdout = probe_run_capture(
        host,
        [
            "git",
            "-C",
            wt.as_str(),
            "diff",
            "--shortstat",
            range.as_str(),
        ],
    )?;
    Ok(parse_shortstat(&stdout))
}

/// Parse the trailing summary line emitted by `git diff --shortstat`.
///
/// Expected shapes (note the leading space):
///
/// - `` (empty) — no diff
/// - ` 5 files changed, 87 insertions(+), 12 deletions(-)`
/// - ` 1 file changed, 5 insertions(+)`
/// - ` 1 file changed, 5 deletions(-)`
/// - ` 1 file changed` (binary-only / mode-only diffs)
pub fn parse_shortstat(s: &str) -> DiffSize {
    let line = s.trim();
    if line.is_empty() {
        return DiffSize::default();
    }
    let mut out = DiffSize::default();
    for part in line.split(',') {
        let part = part.trim();
        // " N files changed"
        if let Some(n) = strip_suffix_then_parse(part, " files changed")
            .or_else(|| strip_suffix_then_parse(part, " file changed"))
        {
            out.files = n;
        } else if let Some(n) = strip_suffix_then_parse(part, " insertions(+)")
            .or_else(|| strip_suffix_then_parse(part, " insertion(+)"))
        {
            out.lines_added = n;
        } else if let Some(n) = strip_suffix_then_parse(part, " deletions(-)")
            .or_else(|| strip_suffix_then_parse(part, " deletion(-)"))
        {
            out.lines_removed = n;
        }
    }
    out
}

fn strip_suffix_then_parse(s: &str, suffix: &str) -> Option<usize> {
    s.strip_suffix(suffix)
        .and_then(|head| head.trim().parse::<usize>().ok())
}

// ---------------------------------------------------------------------------
// branch_divergence

/// Compute how the published branch `head` diverges from `base` and how much
/// of what it carries the base already has.
///
/// `head` is the frozen published branch head (the same OID `diff_size` and
/// the PR flow use), never the workspace's live checkout — so a real one-commit
/// branch can never report zero divergence just because its slot was recycled
/// to a checkout sitting at the base.
fn probe_branch_divergence(
    host: &Host,
    worktree: &std::path::Path,
    head: &str,
    base: &str,
) -> Result<BranchDivergence> {
    let wt = worktree.to_string_lossy().into_owned();

    // `--left-right --count base...head` prints "<left>\t<right>": left =
    // commits reachable from `base` but not `head` (behind), right = commits
    // reachable from `head` but not `base` (ahead).
    let range = format!("{base}...{head}");
    let counts = probe_run_capture(
        host,
        [
            "git",
            "-C",
            wt.as_str(),
            "rev-list",
            "--left-right",
            "--count",
            range.as_str(),
        ],
    )?;
    let mut fields = counts.split_whitespace();
    let behind = fields
        .next()
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(0);
    let ahead = fields
        .next()
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(0);

    // `git cherry <base> <head>` lists each commit on `head` not reachable from
    // `base`, one per line, prefixed `-` when an equivalent patch (by
    // `git patch-id`) already exists in `base` and `+` when it is genuinely
    // new. A squash-merge relands identical content under a fresh SHA, so those
    // commits are patch-id equivalent and show up as `-` even though their OIDs
    // differ. Counting the `-` lines tells us how much of the branch's content
    // the base already carries.
    let cherry = probe_run_capture(host, ["git", "-C", wt.as_str(), "cherry", base, head])?;
    let ahead_already_in_base = cherry
        .lines()
        .filter(|line| line.trim_start().starts_with('-'))
        .count();

    // Only meaningful when the branch actually carries commits: a branch with
    // nothing ahead has no content to be redundant. When every ahead commit is
    // already present, merging is a no-op (or a revert against a moved base).
    let already_merged = ahead > 0 && ahead_already_in_base == ahead;

    Ok(BranchDivergence {
        ahead,
        behind,
        ahead_already_in_base,
        already_merged,
    })
}

// ---------------------------------------------------------------------------
// danger_paths

fn probe_danger_paths(
    project: &Project,
    workflow: Option<&Workflow>,
    host: &Host,
    worktree: &std::path::Path,
    branch: &str,
    base: &str,
) -> Result<DangerPaths> {
    let patterns = danger_paths_for_workflow(project, workflow);
    if patterns.is_empty() {
        return Ok(DangerPaths::default());
    }
    let wt = worktree.to_string_lossy().into_owned();
    // Three-dot (merge-base) diff — same rationale as `probe_diff_size`.
    // Two-dot would surface files touched on `base` after the branch was
    // cut and wrongly flag the branch for danger paths it never touched.
    let range = format!("{base}...{branch}");
    let stdout = probe_run_capture(
        host,
        [
            "git",
            "-C",
            wt.as_str(),
            "diff",
            "--name-only",
            range.as_str(),
        ],
    )?;
    let changed: Vec<&str> = stdout
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    Ok(match_danger_paths(&patterns, &changed))
}

/// Match `changed` paths against `patterns` (any-of), with globset's
/// default semantics (see [`crate::danger_glob`]). A bad glob is
/// silently skipped — the project YAML is user-authored and we'd rather
/// over-report than blow up the whole probe over one typo. The orchestrator
/// already validates the YAML on save; this is belt-and-suspenders.
pub fn match_danger_paths(patterns: &[String], changed: &[&str]) -> DangerPaths {
    let globs: Vec<Glob> = patterns.iter().filter_map(|p| Glob::new(p).ok()).collect();
    let matched = changed
        .iter()
        .filter(|path| globs.iter().any(|g| g.is_match(path)))
        .map(|path| (*path).to_string())
        .collect();
    DangerPaths { matched }
}

// ---------------------------------------------------------------------------
// Tests

#[cfg(test)]
mod probe_tests {
    use crate::repo_snapshot::Snapshot;
    use super::*;

    // --- diff_size parsing -------------------------------------------------

    #[test]
    fn parse_shortstat_empty() {
        assert_eq!(parse_shortstat(""), DiffSize::default());
        assert_eq!(parse_shortstat("   \n"), DiffSize::default());
    }

    #[test]
    fn parse_shortstat_full() {
        let s = " 5 files changed, 87 insertions(+), 12 deletions(-)\n";
        assert_eq!(
            parse_shortstat(s),
            DiffSize {
                files: 5,
                lines_added: 87,
                lines_removed: 12,
            }
        );
    }

    #[test]
    fn parse_shortstat_singular_units() {
        let s = " 1 file changed, 1 insertion(+), 1 deletion(-)";
        assert_eq!(
            parse_shortstat(s),
            DiffSize {
                files: 1,
                lines_added: 1,
                lines_removed: 1,
            }
        );
    }

    #[test]
    fn parse_shortstat_additions_only() {
        let s = " 1 file changed, 5 insertions(+)";
        assert_eq!(
            parse_shortstat(s),
            DiffSize {
                files: 1,
                lines_added: 5,
                lines_removed: 0,
            }
        );
    }

    #[test]
    fn parse_shortstat_deletions_only() {
        let s = " 2 files changed, 9 deletions(-)";
        assert_eq!(
            parse_shortstat(s),
            DiffSize {
                files: 2,
                lines_added: 0,
                lines_removed: 9,
            }
        );
    }

    #[test]
    fn parse_shortstat_binary_only() {
        let s = " 1 file changed";
        assert_eq!(
            parse_shortstat(s),
            DiffSize {
                files: 1,
                lines_added: 0,
                lines_removed: 0,
            }
        );
    }

    // --- tail / shell escape ----------------------------------------------

    #[test]
    fn tail_keeps_last_n() {
        let s = (1..=100)
            .map(|i| i.to_string())
            .collect::<Vec<_>>()
            .join("\n");
        let tail = tail_lines(&s, 5);
        assert_eq!(tail, "96\n97\n98\n99\n100");
    }

    #[test]
    fn tail_handles_short_input() {
        assert_eq!(tail_lines("a\nb", 5), "a\nb");
        assert_eq!(tail_lines("", 5), "");
    }

    #[test]
    fn tail_trims_trailing_blank_line() {
        // Typical command output ends with a newline; that shouldn't
        // count as an empty tail entry.
        let s = "one\ntwo\nthree\n";
        assert_eq!(tail_lines(s, 5), "one\ntwo\nthree");
    }

    #[test]
    fn shell_escape_wraps_in_single_quotes() {
        assert_eq!(shell_escape("/tmp/foo bar"), "'/tmp/foo bar'");
    }

    #[test]
    fn shell_escape_handles_embedded_single_quotes() {
        assert_eq!(shell_escape("it's fine"), "'it'\\''s fine'");
    }

    // --- danger paths matching --------------------------------------------

    #[test]
    fn danger_paths_matches_builtin_globs() {
        let patterns: Vec<String> = shelbi_core::BUILTIN_DANGER_PATHS
            .iter()
            .map(|s| s.to_string())
            .collect();
        let changed = vec![
            ".github/workflows/ci.yml",
            "src/foo.rs",
            "Cargo.lock",
            "LICENSE",
            "docs/intro.md",
        ];
        let res = match_danger_paths(&patterns, &changed);
        assert!(res.matched.iter().any(|p| p == ".github/workflows/ci.yml"));
        assert!(res.matched.iter().any(|p| p == "Cargo.lock"));
        assert!(res.matched.iter().any(|p| p == "LICENSE"));
        assert!(!res.matched.iter().any(|p| p == "src/foo.rs"));
        assert!(!res.matched.iter().any(|p| p == "docs/intro.md"));
    }

    #[test]
    fn danger_paths_glob_not_literal() {
        let patterns = vec!["migrations/**".to_string()];
        let changed = vec![
            "migrations/202601010001_init.sql",
            "src/migrations.rs",
            "migrations",
        ];
        let res = match_danger_paths(&patterns, &changed);
        assert_eq!(
            res.matched,
            vec!["migrations/202601010001_init.sql".to_string()]
        );
    }

    #[test]
    fn danger_paths_bad_glob_is_skipped_not_fatal() {
        // The unbalanced bracket isn't a valid glob; the good one still
        // applies.
        let patterns = vec!["[unclosed".to_string(), "*.yaml".to_string()];
        let changed = vec!["project.yaml", "src/foo.rs"];
        let res = match_danger_paths(&patterns, &changed);
        assert_eq!(res.matched, vec!["project.yaml".to_string()]);
    }

    #[test]
    fn danger_paths_empty_patterns_means_no_matches() {
        let res = match_danger_paths(&[], &["anything"]);
        assert!(res.matched.is_empty());
    }

    // --- git-backed primitives (real fixture repos) -----------------------

    /// Build a one-shot fixture repo on disk with two branches:
    /// - `main` — the baseline.
    /// - `feature` — diverges per `mutate_feature`.
    ///
    /// Returns the worktree path of the parent repo (main checked out).
    fn fixture_repo<F: FnOnce(&std::path::Path)>(
        mutate_feature: F,
    ) -> (tempfile::TempDir, PathBuf) {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().to_path_buf();
        run_git(&repo, &["init", "-q", "-b", "main", "."]);
        run_git(&repo, &["config", "user.email", "test@example.com"]);
        run_git(&repo, &["config", "user.name", "Test"]);
        std::fs::write(repo.join("README.md"), "hello\n").unwrap();
        run_git(&repo, &["add", "README.md"]);
        run_git(&repo, &["commit", "-q", "-m", "init"]);

        // Create feature branch, apply mutation, commit.
        run_git(&repo, &["checkout", "-q", "-b", "feature"]);
        mutate_feature(&repo);
        run_git(&repo, &["add", "-A"]);
        run_git(&repo, &["commit", "-q", "-m", "feature work"]);
        run_git(&repo, &["checkout", "-q", "main"]);
        (tmp, repo)
    }

    /// Wall-clock ceiling on a single `git` invocation a probe test runs to
    /// build or inspect a fixture repo. These tests spawn dozens of `git`
    /// children while — under the scenario this suite guards against — a
    /// worker's or `shelbi zen probe`'s own `cargo test --workspace` loads the
    /// machine. A raw `Command` has no bound, so one child that wedges (or
    /// blocks on an inherited stdin prompt) hangs the test forever while it
    /// holds the shared `test_lock`, parking every other probe test behind it.
    /// Routing through [`shelbi_ssh::run_with_deadline`] closes both holes: the
    /// child's stdin is `/dev/null` and a timeout fails the test fast.
    const PROBE_TEST_GIT_DEADLINE: Duration = Duration::from_secs(120);

    /// Run `git -C <cwd> <args>` under [`PROBE_TEST_GIT_DEADLINE`]. Panics
    /// (fails the test) on launch failure or timeout; returns the captured
    /// [`Output`] otherwise so callers can assert on status/stdout.
    fn bounded_git(cwd: &std::path::Path, args: &[&str]) -> Output {
        let cwd_str = cwd.to_str().expect("fixture repo path is UTF-8");
        let mut argv = vec!["git", "-C", cwd_str];
        argv.extend_from_slice(args);
        shelbi_ssh::run_with_deadline(&Host::Local, argv, PROBE_TEST_GIT_DEADLINE)
            .unwrap_or_else(|e| panic!("git {args:?} did not complete in {}: {e}", cwd.display()))
    }

    fn run_git(cwd: &std::path::Path, args: &[&str]) {
        let out = bounded_git(cwd, args);
        assert!(
            out.status.success(),
            "git {args:?} failed in {}: {}",
            cwd.display(),
            String::from_utf8_lossy(&out.stderr)
        );
    }

    fn git_stdout(cwd: &std::path::Path, args: &[&str]) -> String {
        let out = bounded_git(cwd, args);
        assert!(
            out.status.success(),
            "git {args:?} failed in {}: {}",
            cwd.display(),
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    #[test]
    fn diff_size_against_real_repo() {
        let (_tmp, repo) = fixture_repo(|r| {
            std::fs::write(r.join("a.txt"), "1\n2\n3\n").unwrap();
            std::fs::write(r.join("b.txt"), "x\n").unwrap();
        });
        let size = probe_diff_size(&Host::Local, &repo, "main", "feature", true).unwrap();
        assert_eq!(size.files, 2);
        assert_eq!(size.lines_added, 4);
        assert_eq!(size.lines_removed, 0);
    }

    #[test]
    fn diff_size_empty_when_branches_identical() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path();
        run_git(repo, &["init", "-q", "-b", "main", "."]);
        run_git(repo, &["config", "user.email", "test@example.com"]);
        run_git(repo, &["config", "user.name", "Test"]);
        std::fs::write(repo.join("x"), "x\n").unwrap();
        run_git(repo, &["add", "x"]);
        run_git(repo, &["commit", "-q", "-m", "init"]);
        run_git(repo, &["branch", "feature"]);
        let size = probe_diff_size(&Host::Local, repo, "main", "feature", true).unwrap();
        assert_eq!(size, DiffSize::default());
    }

    #[test]
    fn diff_size_ignores_main_side_churn_after_branch_cut() {
        // Reproduces the phantom -402 from the task report: an unrelated
        // branch merges into `main` *after* `feature` was cut. Two-dot
        // `main..feature` would subtract main's post-cut lines (and count
        // its new files); three-dot `main...feature` diffs against the
        // merge base, so `feature`'s size is exactly the one file it added
        // regardless of what landed on main in the meantime.
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path();
        run_git(repo, &["init", "-q", "-b", "main", "."]);
        run_git(repo, &["config", "user.email", "test@example.com"]);
        run_git(repo, &["config", "user.name", "Test"]);
        std::fs::write(repo.join("README.md"), "hello\n").unwrap();
        run_git(repo, &["add", "README.md"]);
        run_git(repo, &["commit", "-q", "-m", "init"]);

        // Cut feature and add ONE new file (analog of the 304-line file).
        run_git(repo, &["checkout", "-q", "-b", "feature"]);
        std::fs::write(repo.join("new.txt"), "a\nb\nc\n").unwrap();
        run_git(repo, &["add", "new.txt"]);
        run_git(repo, &["commit", "-q", "-m", "feature: one new file"]);

        // Meanwhile main advances with unrelated churn (the "other branch
        // merged" case). Two-dot would fold `other.txt` into feature's diff
        // as a spurious removal.
        run_git(repo, &["checkout", "-q", "main"]);
        std::fs::write(repo.join("other.txt"), "x\ny\nz\n").unwrap();
        run_git(repo, &["add", "other.txt"]);
        run_git(repo, &["commit", "-q", "-m", "unrelated merge into main"]);

        let size = probe_diff_size(&Host::Local, repo, "main", "feature", true).unwrap();
        assert_eq!(size.files, 1, "only feature's own file should count");
        assert_eq!(size.lines_added, 3);
        assert_eq!(size.lines_removed, 0, "no main-side churn should leak in");
    }

    #[test]
    fn diff_size_deletion_only() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path();
        run_git(repo, &["init", "-q", "-b", "main", "."]);
        run_git(repo, &["config", "user.email", "test@example.com"]);
        run_git(repo, &["config", "user.name", "Test"]);
        std::fs::write(repo.join("a.txt"), "1\n2\n3\n").unwrap();
        run_git(repo, &["add", "a.txt"]);
        run_git(repo, &["commit", "-q", "-m", "init"]);
        run_git(repo, &["checkout", "-q", "-b", "feature"]);
        std::fs::remove_file(repo.join("a.txt")).unwrap();
        run_git(repo, &["commit", "-q", "-am", "remove"]);
        run_git(repo, &["checkout", "-q", "main"]);
        let size = probe_diff_size(&Host::Local, repo, "main", "feature", true).unwrap();
        assert_eq!(size.files, 1);
        assert_eq!(size.lines_added, 0);
        assert_eq!(size.lines_removed, 3);
    }

    #[test]
    fn merge_conflict_clean_branch_reports_no_conflict() {
        let (_tmp, repo) = fixture_repo(|r| {
            std::fs::write(r.join("a.txt"), "added on feature\n").unwrap();
        });
        let probe = probe_merge_conflict(&Host::Local, &repo, "feature", "main").unwrap();
        assert!(!probe.conflicts);
        assert!(probe.files.is_empty());
    }

    #[test]
    fn merge_conflict_diverged_file_reports_conflict_and_filename() {
        // Branch both edit README.md at the same lines.
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path();
        run_git(repo, &["init", "-q", "-b", "main", "."]);
        run_git(repo, &["config", "user.email", "test@example.com"]);
        run_git(repo, &["config", "user.name", "Test"]);
        std::fs::write(repo.join("README.md"), "hello\n").unwrap();
        run_git(repo, &["add", "README.md"]);
        run_git(repo, &["commit", "-q", "-m", "init"]);

        // feature: change line 1 to "feature-side"
        run_git(repo, &["checkout", "-q", "-b", "feature"]);
        std::fs::write(repo.join("README.md"), "feature-side\n").unwrap();
        run_git(repo, &["commit", "-q", "-am", "feature edit"]);

        // main: change line 1 to "main-side"
        run_git(repo, &["checkout", "-q", "main"]);
        std::fs::write(repo.join("README.md"), "main-side\n").unwrap();
        run_git(repo, &["commit", "-q", "-am", "main edit"]);

        let probe = probe_merge_conflict(&Host::Local, repo, "feature", "main").unwrap();
        assert!(probe.conflicts, "expected conflict");
        assert!(
            probe.files.iter().any(|f| f == "README.md"),
            "expected README.md in files, got {:?}",
            probe.files
        );

        // Worktree must be clean — nothing was checked out.
        assert!(
            probe_git_stdout(repo, &["status", "--porcelain"]).is_empty(),
            "worktree must be clean"
        );
    }

    /// The core regression: a multi-commit branch whose *net* change is benign
    /// but whose intermediate commits touch a region the base has since deleted.
    /// GitHub's squash-merge (modelled by `probe_merge_conflict`) collapses the
    /// branch to one endpoint and merges cleanly; a sequential `git rebase`
    /// replays the touch-then-restore and conflicts on the delete/modify. The
    /// probe must report the branch as needs-rebase, not mergeable, so the
    /// mechanical merge does not silently land a tree a rebase would refuse.
    fn setup_delete_modify_divergence_repo() -> (tempfile::TempDir, PathBuf) {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().to_path_buf();
        run_git(&repo, &["init", "-q", "-b", "main", "."]);
        run_git(&repo, &["config", "user.email", "test@example.com"]);
        run_git(&repo, &["config", "user.name", "Test"]);
        // base: a symbol both the base deletion and the branch touch.
        std::fs::write(repo.join("app.rs"), "a\nb\nSYMBOL_X\nc\nd\n").unwrap();
        run_git(&repo, &["add", "app.rs"]);
        run_git(&repo, &["commit", "-q", "-m", "base: has SYMBOL_X"]);

        // A sibling PR lands on main and deletes SYMBOL_X.
        std::fs::write(repo.join("app.rs"), "a\nb\nc\nd\n").unwrap();
        run_git(&repo, &["commit", "-q", "-am", "#465: delete SYMBOL_X"]);

        // The branch was cut *before* that deletion. Two commits: the first
        // touches the SYMBOL_X line, the second restores it and adds unrelated
        // content — so the branch's net diff no longer touches SYMBOL_X, but a
        // replay of the first commit collides with main's deletion.
        run_git(&repo, &["checkout", "-q", "-b", "feature", "HEAD~1"]);
        std::fs::write(repo.join("app.rs"), "a\nb\nSYMBOL_X_touched\nc\nd\n").unwrap();
        run_git(&repo, &["commit", "-q", "-am", "c1: touch SYMBOL_X"]);
        std::fs::write(repo.join("app.rs"), "a\nb\nSYMBOL_X\nc\nNEW_at_end\n").unwrap();
        run_git(&repo, &["commit", "-q", "-am", "c2: restore SYMBOL_X, add tail"]);
        run_git(&repo, &["checkout", "-q", "main"]);
        (tmp, repo)
    }

    #[test]
    fn merge_tree_is_clean_but_rebase_diverges_on_delete_modify() {
        let (_tmp, repo) = setup_delete_modify_divergence_repo();

        // The mechanical squash-merge model reports no textual conflict...
        let merge = probe_merge_conflict(&Host::Local, &repo, "feature", "main").unwrap();
        assert!(
            !merge.conflicts,
            "merge-tree should auto-resolve the delete/modify as a clean merge, got {merge:?}"
        );

        // ...yet a sequential rebase conflicts, so the branch is not safe to
        // land as-is: `gh pr merge --squash` would silently revert the sibling.
        let rebase =
            probe_rebase_would_conflict(&Host::Local, &repo, "feature", "main").unwrap();
        assert!(
            rebase.conflicts,
            "a sequential rebase must surface the delete/modify divergence"
        );
        assert!(
            rebase.files.iter().any(|f| f == "app.rs"),
            "expected app.rs among the conflicting paths, got {:?}",
            rebase.files
        );

        // The detection left no worktree behind and never rewrote a ref.
        let worktrees = git_stdout(&repo, &["worktree", "list", "--porcelain"]);
        assert_eq!(
            worktrees
                .lines()
                .filter(|l| l.starts_with("worktree "))
                .count(),
            1,
            "the scratch rebase worktree must be removed:\n{worktrees}"
        );
        assert_eq!(
            git_stdout(&repo, &["rev-parse", "feature"]),
            git_stdout(&repo, &["rev-parse", "refs/heads/feature"]),
            "the task branch ref must be untouched"
        );
    }

    #[test]
    fn rebase_divergence_reports_clean_for_a_cleanly_rebasable_branch() {
        // A branch that touches an unrelated region rebases cleanly onto a moved
        // base — no false positive.
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path();
        run_git(repo, &["init", "-q", "-b", "main", "."]);
        run_git(repo, &["config", "user.email", "test@example.com"]);
        run_git(repo, &["config", "user.name", "Test"]);
        std::fs::write(repo.join("a.txt"), "1\n2\n3\n").unwrap();
        std::fs::write(repo.join("b.txt"), "x\n").unwrap();
        run_git(repo, &["add", "-A"]);
        run_git(repo, &["commit", "-q", "-m", "init"]);
        // main advances an unrelated file.
        run_git(repo, &["checkout", "-q", "-b", "feature", "HEAD"]);
        std::fs::write(repo.join("b.txt"), "feature\n").unwrap();
        run_git(repo, &["commit", "-q", "-am", "feature: edit b"]);
        run_git(repo, &["checkout", "-q", "main"]);
        std::fs::write(repo.join("a.txt"), "1\n2\n3\n4\n").unwrap();
        run_git(repo, &["commit", "-q", "-am", "main: edit a"]);

        let rebase = probe_rebase_would_conflict(&Host::Local, repo, "feature", "main").unwrap();
        assert!(!rebase.conflicts, "clean rebase must not be flagged, got {rebase:?}");
    }

    #[test]
    fn rebase_divergence_short_circuits_when_base_is_already_an_ancestor() {
        // Branch already contains the base tip: a rebase is a no-op, so no
        // scratch worktree is created and the result is clean.
        let (_tmp, repo) = fixture_repo(|r| {
            std::fs::write(r.join("a.txt"), "added on feature\n").unwrap();
        });
        // `feature` was cut from `main` and `main` has not moved, so main is an
        // ancestor of feature.
        let rebase = probe_rebase_would_conflict(&Host::Local, &repo, "feature", "main").unwrap();
        assert!(!rebase.conflicts);
        let worktrees = git_stdout(&repo, &["worktree", "list", "--porcelain"]);
        assert_eq!(
            worktrees
                .lines()
                .filter(|l| l.starts_with("worktree "))
                .count(),
            1,
            "no scratch worktree should be added for an up-to-date branch"
        );
    }

    #[test]
    fn local_check_runs_all_even_after_failure() {
        // Verify the "no short-circuit" promise without needing a Project
        // by calling run_one_check directly on a sequence.
        let tmp = tempfile::tempdir().unwrap();
        let wt = tmp.path();
        let fail = run_one_check(&Host::Local, wt, "exit 7");
        let ok = run_one_check(&Host::Local, wt, "echo ran-after-failure");
        assert_eq!(fail.exit_code, 7);
        assert_eq!(ok.exit_code, 0);
        assert!(ok.output_tail.contains("ran-after-failure"));
    }

    #[test]
    fn local_check_captures_stderr_too() {
        let tmp = tempfile::tempdir().unwrap();
        let wt = tmp.path();
        let res = run_one_check(&Host::Local, wt, "echo out; echo err 1>&2");
        assert_eq!(res.exit_code, 0);
        assert!(res.output_tail.contains("out"));
        assert!(res.output_tail.contains("err"));
    }

    #[test]
    fn local_check_runs_in_a_login_shell() {
        // Login shells prepend `-` to `$0` (e.g. `-bash`, `-sh`), per the
        // POSIX convention every UNIX shell honors. If `run_one_check`
        // regresses to a non-login `sh -c`, this assertion catches it —
        // and with it the rustup/asdf/homebrew-PATH bug that motivated
        // the login-shell switch.
        //
        // Override `$SHELL` to `/bin/sh` so the test doesn't depend on the
        // developer's preferred login shell being installed and well-
        // behaved (e.g. zsh's compinit complaining about insecure dirs).
        let _guard = crate::test_lock::acquire();
        let prev_shell = std::env::var_os("SHELL");
        std::env::set_var("SHELL", "/bin/sh");
        let tmp = tempfile::tempdir().unwrap();
        let wt = tmp.path();
        let res = run_one_check(
            &Host::Local,
            wt,
            r#"case "$0" in -*) echo login;; *) echo non-login;; esac"#,
        );
        match prev_shell {
            Some(v) => std::env::set_var("SHELL", v),
            None => std::env::remove_var("SHELL"),
        }
        assert_eq!(res.exit_code, 0);
        assert!(
            res.output_tail.contains("login"),
            "expected login-shell `$0`; got: {}",
            res.output_tail
        );
    }

    #[test]
    fn local_check_missing_tool_appends_shelbi_hint() {
        // A check whose first token genuinely isn't on the login-shell
        // PATH must surface a friendly "shelbi:" hint that names the
        // tool and what was searched — never the bare
        // `sh: <tool>: command not found` that bricks users new to
        // version-manager setups. Verified with a deliberately-random
        // identifier (not "cargo"/"npm"/"go" etc.) so the test stays
        // language-agnostic — same as the production code.
        let tmp = tempfile::tempdir().unwrap();
        let wt = tmp.path();
        let tool = "shelbi-test-no-such-tool-9c3a7b";
        let res = run_one_check(&Host::Local, wt, tool);
        assert_eq!(
            res.exit_code, 127,
            "expected POSIX 'command not found' exit"
        );
        assert!(
            res.output_tail.contains("shelbi:"),
            "expected shelbi-prefixed hint, got: {}",
            res.output_tail
        );
        assert!(
            res.output_tail.contains(tool),
            "expected hint to name the missing tool `{tool}`, got: {}",
            res.output_tail
        );
        assert!(
            res.output_tail.contains("login-shell PATH"),
            "expected hint to name what was searched, got: {}",
            res.output_tail
        );
    }

    #[test]
    fn local_check_resolves_tool_only_on_login_shell_path() {
        // Simulate the "tool installed via a version manager that
        // initialises PATH from the user's rc" case without touching
        // the developer's real rustup/asdf/nvm setup. Drops a fake
        // binary into a temp dir, then writes a private rc file that
        // adds that dir to PATH and points $SHELL/$ZDOTDIR/$HOME at
        // the test setup so the login shell sources it.
        //
        // Mirrors the rustup/asdf/mise/nvm/pyenv/rbenv/volta/homebrew
        // failure mode from the task spec — same shape, but with a
        // fixture binary so the test isn't Rust-coupled.
        let _guard = crate::test_lock::acquire();
        let tmp = tempfile::tempdir().unwrap();
        let bindir = tmp.path().join("custom-bin");
        std::fs::create_dir_all(&bindir).unwrap();
        let tool = "shelbi-test-login-shell-tool";
        let tool_path = bindir.join(tool);
        shelbi_state::test_support::write_executable(
            &tool_path,
            "#!/bin/sh\necho login-shell-tool-ran\n",
        );

        // Login bash-as-sh sources ~/.profile. Override $HOME so we drop
        // the rc file in the fixture's tmp dir without touching the
        // developer's real shell setup. Same shape every login shell
        // honors (bash, dash, ksh, ash) so the test isn't pinned to a
        // specific shell.
        let profile = tmp.path().join(".profile");
        std::fs::write(
            &profile,
            format!("export PATH=\"{}:$PATH\"\n", crate::test_lock::sh_path(&bindir)),
        )
        .unwrap();

        let prev_shell = std::env::var_os("SHELL");
        let prev_home = std::env::var_os("HOME");
        std::env::set_var("SHELL", "/bin/sh");
        std::env::set_var("HOME", tmp.path());

        let res = run_one_check(&Host::Local, tmp.path(), tool);

        match prev_shell {
            Some(v) => std::env::set_var("SHELL", v),
            None => std::env::remove_var("SHELL"),
        }
        match prev_home {
            Some(v) => std::env::set_var("HOME", v),
            None => std::env::remove_var("HOME"),
        }

        assert_eq!(
            res.exit_code, 0,
            "expected fake tool to be reachable via login-shell PATH; got: {}",
            res.output_tail
        );
        assert!(
            res.output_tail.contains("login-shell-tool-ran"),
            "expected fake tool's output, got: {}",
            res.output_tail
        );
    }

    #[test]
    fn local_check_that_hangs_is_killed_at_the_deadline() {
        // The loaded-hub failure this whole change targets: a local check
        // (real-world `cargo test --workspace`) wedges for many minutes. With
        // a bounded per-check deadline it must fail *fast* with a distinct
        // exit code instead of stalling the probe. We stand in a 30s `sleep`
        // for the wedge and pin the budget to 1s so the test itself is quick.
        let _guard = crate::test_lock::acquire();
        let prev_shell = std::env::var_os("SHELL");
        let prev_timeout = std::env::var_os("SHELBI_LOCAL_CHECK_TIMEOUT_SECS");
        std::env::set_var("SHELL", "/bin/sh");
        std::env::set_var("SHELBI_LOCAL_CHECK_TIMEOUT_SECS", "1");

        let tmp = tempfile::tempdir().unwrap();
        let started = Instant::now();
        let res = run_one_check(&Host::Local, tmp.path(), "sleep 30");
        let elapsed = started.elapsed();

        match prev_shell {
            Some(v) => std::env::set_var("SHELL", v),
            None => std::env::remove_var("SHELL"),
        }
        match prev_timeout {
            Some(v) => std::env::set_var("SHELBI_LOCAL_CHECK_TIMEOUT_SECS", v),
            None => std::env::remove_var("SHELBI_LOCAL_CHECK_TIMEOUT_SECS"),
        }

        assert_eq!(
            res.exit_code, LOCAL_CHECK_TIMED_OUT_EXIT,
            "a wedged check must report the timeout exit code; got: {}",
            res.output_tail
        );
        assert!(
            res.output_tail.contains("local-check timeout"),
            "timed-out check should explain itself; got: {}",
            res.output_tail
        );
        assert!(
            elapsed < Duration::from_secs(15),
            "the check must be killed near the 1s deadline, not run the full 30s sleep; \
             took {elapsed:?}"
        );
    }

    #[test]
    fn ensure_worktree_present_errors_with_friendly_message() {
        // The whole point of the preflight: when the worktree is gone,
        // the error has to name the path and explain *why* (so the user
        // knows they probed an unassigned task, not that cargo / npm /
        // pytest is broken). Hard-fail before we ever `cd $HOME && cmd`.
        let missing = std::path::Path::new("/definitely/does/not/exist/shelbi-probe-test");
        let err = ensure_worktree_present(&Host::Local, missing).unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains("does not exist on disk"),
            "expected 'does not exist on disk' in error, got: {msg}"
        );
        assert!(
            msg.contains(missing.to_str().unwrap()),
            "expected error to name the missing path, got: {msg}"
        );
    }

    #[test]
    fn ensure_worktree_present_accepts_real_dir() {
        let tmp = tempfile::tempdir().unwrap();
        ensure_worktree_present(&Host::Local, tmp.path()).unwrap();
    }

    #[test]
    fn local_check_output_tail_is_bounded() {
        let tmp = tempfile::tempdir().unwrap();
        let wt = tmp.path();
        let res = run_one_check(
            &Host::Local,
            wt,
            "i=0; while [ $i -lt 200 ]; do echo line-$i; i=$((i+1)); done",
        );
        let line_count = res.output_tail.lines().count();
        assert_eq!(line_count, OUTPUT_TAIL_LINES);
        // Last line is line-199.
        assert!(res.output_tail.ends_with("line-199"));
    }

    #[test]
    fn stdout_failure_detail_survives_a_stderr_flood() {
        // The cargo-test visibility bug in miniature: the actionable failure
        // report is on stdout (one distinctive line here; in `cargo test` it's
        // the `---- <test> stdout ----` panic block and `failures:` summary),
        // while stderr carries far more than `OUTPUT_TAIL_LINES` of trailing
        // noise (cargo's per-binary `Running ...` + `error: test failed`). The
        // old single-tail-of-concatenated-output dropped the stdout line
        // entirely; the per-stream tail must keep it.
        let tmp = tempfile::tempdir().unwrap();
        let wt = tmp.path();
        let flood = OUTPUT_TAIL_LINES * 2;
        let res = run_one_check(
            &Host::Local,
            wt,
            &format!(
                "echo DISTINCTIVE_STDOUT_FAILURE; \
                 i=0; while [ $i -lt {flood} ]; do echo noise-$i 1>&2; i=$((i+1)); done; \
                 exit 1"
            ),
        );
        assert_eq!(res.exit_code, 1);
        assert!(
            res.output_tail.contains("DISTINCTIVE_STDOUT_FAILURE"),
            "stdout failure detail must survive a stderr flood; got: {}",
            res.output_tail
        );
        // Both streams are labeled when both carried output, and the trailing
        // stderr is still there too (the last noise line).
        assert!(res.output_tail.contains("---- stdout ----"), "{}", res.output_tail);
        assert!(res.output_tail.contains("---- stderr ----"), "{}", res.output_tail);
        assert!(
            res.output_tail.contains(&format!("noise-{}", flood - 1)),
            "last stderr line must survive too; got: {}",
            res.output_tail
        );
    }

    #[test]
    fn build_output_tail_keeps_single_stream_header_free() {
        // Single-stream output (the build/clippy case) stays header-free and
        // identical to a plain tail, so nothing downstream that reads a lone
        // stream's tail changes shape.
        assert_eq!(build_output_tail("a\nb\nc", "", 2), "b\nc");
        assert_eq!(build_output_tail("", "x\ny\nz", 2), "y\nz");
        assert_eq!(build_output_tail("", "", 5), "");
        assert_eq!(
            build_output_tail("out1\nout2", "err1\nerr2", 5),
            "---- stdout ----\nout1\nout2\n---- stderr ----\nerr1\nerr2"
        );
    }

    // --- rebase-onto-default before probing -------------------------------
    //
    // These exercise `probe_in_workflow` end-to-end against real git repos
    // wired exactly the way production does: a workspace worktree at
    // `<machine.work_dir>/.shelbi/wt/<workspace>` with an `origin` it can
    // fetch from. The scenarios mirror the bug: the default branch advanced
    // after handoff, so the probe must fetch + rebase before it can speak
    // to the *current* state.

    use shelbi_core::{
        AgentRunnerSpec, GitConfig, HeartbeatConfig, MachineKind, OrchestratorSpec, ZenChecks,
        ZenConfig,
    };

    struct ProbeHomeGuard {
        previous: Option<std::ffi::OsString>,
        previous_cargo_target: Option<std::ffi::OsString>,
        previous_node_env: Option<std::ffi::OsString>,
        _home: tempfile::TempDir,
    }

    impl ProbeHomeGuard {
        fn install() -> Self {
            let home = tempfile::tempdir().unwrap();
            let previous = std::env::var_os("SHELBI_HOME");
            let previous_cargo_target = std::env::var_os("CARGO_TARGET_DIR");
            let previous_node_env = std::env::var_os("NODE_ENV");
            std::env::set_var("SHELBI_HOME", home.path());
            std::env::remove_var("CARGO_TARGET_DIR");
            std::env::remove_var("NODE_ENV");
            Self {
                previous,
                previous_cargo_target,
                previous_node_env,
                _home: home,
            }
        }
    }

    impl Drop for ProbeHomeGuard {
        fn drop(&mut self) {
            match self.previous.take() {
                Some(previous) => std::env::set_var("SHELBI_HOME", previous),
                None => std::env::remove_var("SHELBI_HOME"),
            }
            match self.previous_cargo_target.take() {
                Some(previous) => std::env::set_var("CARGO_TARGET_DIR", previous),
                None => std::env::remove_var("CARGO_TARGET_DIR"),
            }
            match self.previous_node_env.take() {
                Some(previous) => std::env::set_var("NODE_ENV", previous),
                None => std::env::remove_var("NODE_ENV"),
            }
        }
    }

    #[cfg(unix)]
    struct LoginToolGuard {
        previous_shell: Option<std::ffi::OsString>,
        previous_home: Option<std::ffi::OsString>,
        _home: tempfile::TempDir,
    }

    #[cfg(unix)]
    impl LoginToolGuard {
        fn install(tool: &str, script: &str) -> Self {

            let home = tempfile::tempdir().unwrap();
            let bin = home.path().join("bin");
            std::fs::create_dir_all(&bin).unwrap();
            let executable = bin.join(tool);
            shelbi_state::test_support::write_executable(&executable, script);
            std::fs::write(
                home.path().join(".profile"),
                format!(
                    "export PATH={}:$PATH\n",
                    shelbi_agent::shell_escape(&crate::test_lock::sh_path(&bin))
                ),
            )
            .unwrap();

            let previous_shell = std::env::var_os("SHELL");
            let previous_home = std::env::var_os("HOME");
            std::env::set_var("SHELL", "/bin/sh");
            std::env::set_var("HOME", home.path());
            Self {
                previous_shell,
                previous_home,
                _home: home,
            }
        }
    }

    #[cfg(unix)]
    impl Drop for LoginToolGuard {
        fn drop(&mut self) {
            match self.previous_shell.take() {
                Some(previous) => std::env::set_var("SHELL", previous),
                None => std::env::remove_var("SHELL"),
            }
            match self.previous_home.take() {
                Some(previous) => std::env::set_var("HOME", previous),
                None => std::env::remove_var("HOME"),
            }
        }
    }

    /// Stand up an `origin` bare repo seeded with `main` (one commit adding
    /// `seed.txt`) and clone it into the workspace's conventional worktree
    /// path. Returns the temp base (machine work_dir), the origin path, and
    /// the worktree path. The caller advances `origin/main` and creates the
    /// task branch to shape each scenario.
    fn setup_origin_and_worktree() -> (tempfile::TempDir, PathBuf, PathBuf) {
        static REPOS: std::sync::OnceLock<Snapshot> = std::sync::OnceLock::new();
        let base = REPOS.get_or_init(|| Snapshot::of(build_origin_and_worktree)).write_out();
        let origin = base.path().join("origin.git");
        let wt = base.path().join(".shelbi").join("wt").join("ws1");
        (base, origin, wt)
    }

    fn build_origin_and_worktree(base: &std::path::Path) {
        // Bare origin holding the canonical default branch.
        let origin = base.join("origin.git");
        run_git(
            base,
            &[
                "init",
                "-q",
                "--bare",
                "-b",
                "main",
                origin.to_str().unwrap(),
            ],
        );

        // A throwaway seed clone to push the initial `main` commit.
        let seed = base.join("seed");
        run_git(
            base,
            &[
                "clone",
                "-q",
                origin.to_str().unwrap(),
                seed.to_str().unwrap(),
            ],
        );
        run_git(&seed, &["config", "user.email", "test@example.com"]);
        run_git(&seed, &["config", "user.name", "Test"]);
        std::fs::write(seed.join("seed.txt"), "seed\n").unwrap();
        run_git(&seed, &["add", "seed.txt"]);
        run_git(&seed, &["commit", "-q", "-m", "seed main"]);
        run_git(&seed, &["push", "-q", "origin", "main"]);

        // The workspace worktree lives at the path `workspace_worktree`
        // computes, so `probe_in_workflow` resolves to it unchanged.
        let wt = base.join(".shelbi").join("wt").join("ws1");
        std::fs::create_dir_all(wt.parent().unwrap()).unwrap();
        run_git(
            base,
            &[
                "clone",
                "-q",
                origin.to_str().unwrap(),
                wt.to_str().unwrap(),
            ],
        );
        run_git(&wt, &["config", "user.email", "test@example.com"]);
        run_git(&wt, &["config", "user.name", "Test"]);
    }

    #[test]
    fn fetched_probe_base_is_not_replaced_by_a_concurrent_fetch_head() {
        let _home = crate::test_lock::shared_home();
        let (base, origin, wt) = setup_origin_and_worktree();
        let other = base.path().join("other-base");
        run_git(
            base.path(),
            &[
                "clone",
                "-q",
                origin.to_str().unwrap(),
                other.to_str().unwrap(),
            ],
        );
        run_git(&other, &["config", "user.email", "test@example.com"]);
        run_git(&other, &["config", "user.name", "Test"]);
        run_git(&other, &["checkout", "-q", "-b", "unrelated"]);
        std::fs::write(other.join("unrelated.txt"), "different fetched head\n").unwrap();
        run_git(&other, &["add", "unrelated.txt"]);
        run_git(&other, &["commit", "-q", "-m", "unrelated fetch target"]);
        run_git(&other, &["push", "-q", "origin", "unrelated"]);

        let expected_main = probe_git_stdout(&origin, &["rev-parse", "refs/heads/main"]);
        let unrelated = probe_git_stdout(&origin, &["rev-parse", "refs/heads/unrelated"]);
        let frozen = fetch_probe_base_after_fetch(&Host::Local, &wt, "main", || {
            // Deterministically replace repository-wide FETCH_HEAD after the
            // probe's fetch but before it resolves its private ref.
            run_git(&wt, &["fetch", "-q", "origin", "refs/heads/unrelated"]);
            assert_eq!(probe_git_stdout(&wt, &["rev-parse", "FETCH_HEAD"]), unrelated);
        })
        .unwrap();

        assert_eq!(frozen, expected_main);
        assert_eq!(
            probe_git_stdout(&wt, &["rev-parse", "FETCH_HEAD"]),
            unrelated,
            "the regression requires FETCH_HEAD to have moved"
        );
        assert!(
            probe_git_stdout(&wt, &["for-each-ref", "--format=%(refname)", "refs/shelbi/probe-base"])
                .is_empty(),
            "the private fetch ref must be removed after its OID is frozen"
        );
    }

    #[test]
    fn existing_origin_fetch_failure_cannot_fall_back_to_stale_local_base() {
        let _home = crate::test_lock::shared_home();
        let (base, _origin, wt) = setup_origin_and_worktree();
        let missing = base.path().join("missing-origin.git");
        run_git(&wt, &["remote", "set-url", "origin", missing.to_str().unwrap()]);

        let error = fetch_probe_base(&Host::Local, &wt, "main")
            .unwrap_err()
            .to_string();
        assert!(error.contains("fetch --no-tags origin"), "{error}");
        assert!(error.contains("missing-origin.git"), "{error}");
    }

    #[test]
    fn local_only_probe_can_resolve_its_local_base() {
        let _home = crate::test_lock::shared_home();
        let (_base, _origin, wt) = setup_origin_and_worktree();
        let expected = probe_git_stdout(&wt, &["rev-parse", "main"]);
        run_git(&wt, &["remote", "remove", "origin"]);

        assert_eq!(
            fetch_probe_base(&Host::Local, &wt, "main").unwrap(),
            expected
        );
    }

    /// Push a new commit onto `origin/main` from a fresh clone — simulating a
    /// blocker fix landing on the default branch after the workspace handed
    /// off. `mutate` shapes the working tree of that commit.
    fn advance_origin_main<F: FnOnce(&std::path::Path)>(
        base: &std::path::Path,
        origin: &std::path::Path,
        msg: &str,
        mutate: F,
    ) {
        let bump = base.join(format!("bump-{msg}").replace(' ', "-"));
        run_git(
            base,
            &[
                "clone",
                "-q",
                origin.to_str().unwrap(),
                bump.to_str().unwrap(),
            ],
        );
        run_git(&bump, &["config", "user.email", "test@example.com"]);
        run_git(&bump, &["config", "user.name", "Test"]);
        mutate(&bump);
        run_git(&bump, &["add", "-A"]);
        run_git(&bump, &["commit", "-q", "-m", msg]);
        run_git(&bump, &["push", "-q", "origin", "main"]);
    }

    /// Project pointing its single workspace's worktree at `work_dir`, with
    /// `local_checks` as its Zen local checks.
    fn probe_project(work_dir: &std::path::Path, local_checks: &[&str]) -> Project {
        let mut runners = std::collections::BTreeMap::new();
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
            name: "probe-test".into(),
            label: None,
            display_name: None,
            repo: work_dir.to_string_lossy().into(),
            default_branch: "main".into(),
            default_workflow: None,
            config_mode: None,
            machines: vec![Machine {
                name: "hub".into(),
                kind: MachineKind::Local,
                work_dir: work_dir.to_path_buf(),
                host: None,
                tags: Vec::new(),
                forward: None,
            }],
            orchestrator: OrchestratorSpec::new("claude"),
            agent_runners: runners,
            editor: None,
            github_url: None,
            workspaces: vec![WorkspaceSpec {
                name: "ws1".into(),
                machine: "hub".into(),
                tags: Vec::new(),
                slot: None,
            }],
            workspace_poll_interval_secs: 5,
            github_reconcile_interval_secs: 900,
            workspace_permissions_mode: Some("auto".into()),
            workspace_settings_template: None,
            zen: ZenConfig {
                checks: ZenChecks {
                    local: local_checks.iter().map(|s| s.to_string()).collect(),
                },
                ..ZenConfig::default()
            },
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
            git: GitConfig::default(),
            review: shelbi_core::ReviewConfig::default(),
        }
    }

    fn probe_task(branch: &str) -> Issue {
        let now = chrono::Utc::now();
        Issue {
            id: "task1".into(),
            title: "task1".into(),
            column: Column::review(),
            priority: 0,
            assigned_to: Some("ws1".into()),
            workflow: None,
            branch: Some(branch.into()),
            pr: None,
            depends_on: Vec::new(),
            prefers_machine: None,
            zen: None,
            launch: None,
            created_at: now,
            updated_at: now,
            params: std::collections::BTreeMap::new(),
        }
    }

    fn head_sha(repo: &std::path::Path) -> String {
        probe_git_stdout(repo, &["rev-parse", "HEAD"])
    }

    fn probe_git_stdout(repo: &std::path::Path, args: &[&str]) -> String {
        let out = bounded_git(repo, args);
        assert!(
            out.status.success(),
            "git {} failed in {}: {}",
            args.join(" "),
            repo.display(),
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    fn branch_sha(repo: &std::path::Path, branch: &str) -> String {
        probe_git_stdout(repo, &["rev-parse", &format!("refs/heads/{branch}")])
    }

    fn detach_for_handoff(repo: &std::path::Path, branch: &str) {
        let outcome = crate::workspace::detach_workspace_worktree(&Host::Local, repo);
        assert_eq!(
            outcome,
            crate::workspace::DetachOutcome::Detached {
                from_branch: Some(branch.into())
            }
        );
    }

    #[cfg(unix)]
    #[test]
    fn failed_probe_worktree_checkout_is_removed() {

        let (_base, _origin, wt) = setup_origin_and_worktree();
        let hook = wt.join(".git/hooks/post-checkout");
        shelbi_state::test_support::write_executable(&hook, "#!/bin/sh\nexit 1\n");

        let probe_path = unique_probe_worktree_path(&wt, "hook-failure");
        let head = head_sha(&wt);
        let err = add_probe_worktree(&Host::Local, &wt, &probe_path, &head)
            .unwrap_err()
            .to_string();
        assert!(err.contains("worktree add"), "{err}");

        let worktrees = probe_git_stdout(&wt, &["worktree", "list", "--porcelain"]);
        assert!(
            !worktrees.contains(&probe_path.to_string_lossy().into_owned()),
            "failed checkout left a registered probe worktree:\n{worktrees}"
        );
        assert!(
            !probe_path.exists(),
            "failed checkout left probe files at {}",
            probe_path.display()
        );
    }

    #[test]
    fn probe_rebases_stale_worktree_onto_advanced_default() {
        let _home = crate::test_lock::shared_home();
        // (a) The default advanced (a blocker fix added `fix.txt`) after the
        // workspace handed off. The probe must fetch + rebase so the local
        // check — which only passes when `fix.txt` is present — sees the new
        // default. Before the rebase the worktree is stale and the check
        // would fail.
        let (base, origin, wt) = setup_origin_and_worktree();

        // Issue branch off the seed commit, with its own work.
        run_git(&wt, &["checkout", "-q", "-b", "shelbi/task1"]);
        std::fs::write(wt.join("work.txt"), "task work\n").unwrap();
        run_git(&wt, &["add", "-A"]);
        run_git(&wt, &["commit", "-q", "-m", "task work"]);
        let before = branch_sha(&wt, "shelbi/task1");
        detach_for_handoff(&wt, "shelbi/task1");
        let detached_workspace_head = head_sha(&wt);

        // Blocker fix lands on origin/main after handoff.
        advance_origin_main(base.path(), &origin, "add fix", |r| {
            std::fs::write(r.join("fix.txt"), "fixed\n").unwrap();
        });

        let project = probe_project(base.path(), &["test -f fix.txt"]);
        let task = probe_task("shelbi/task1");
        let report = probe_in_workflow(
            &project,
            None,
            &task,
            "shelbi/task1",
            RebasePolicy::RebaseOntoDefault,
        )
        .unwrap();

        assert!(!report.rebase_conflict.conflicts, "clean rebase expected");
        assert_eq!(report.local_checks.len(), 1, "the local check must run");
        assert_eq!(
            report.local_checks[0].exit_code, 0,
            "check should see the rebased default (fix.txt present): {}",
            report.local_checks[0].output_tail
        );
        // The durable task ref was rewritten onto the advanced default, but
        // the detached workspace checkout was not touched.
        assert_ne!(
            branch_sha(&wt, "shelbi/task1"),
            before,
            "task branch must move after the rebase"
        );
        assert_eq!(
            head_sha(&wt),
            detached_workspace_head,
            "the handed-off workspace HEAD must remain untouched"
        );
        assert!(
            !wt.join("fix.txt").exists(),
            "the assigned workspace must not receive files from the probe rebase"
        );
        // The report pins the *post-rebase* tip — the SHA pr-merge must be
        // matched against, not the stale handoff commit.
        assert_eq!(
            report.head_sha,
            branch_sha(&wt, "shelbi/task1"),
            "head_sha must be the rebased branch tip"
        );
    }

    #[test]
    fn probe_self_recovers_when_primary_checkout_holds_the_task_branch() {
        let _home = crate::test_lock::shared_home();
        // Regression (fix-zen-hub-primary-checkout-left-on-a-feature-branch):
        // the hub's primary checkout is parked ON the task branch — never
        // detached at handoff, and with no local default branch to rest on.
        // The rebase moves the branch, so the probe must advance the durable
        // ref; it must self-recover by detaching the primary in place rather
        // than dead-ending because the branch is "still checked out".
        let (base, origin, wt) = setup_origin_and_worktree();

        run_git(&wt, &["checkout", "-q", "-b", "shelbi/task1"]);
        std::fs::write(wt.join("work.txt"), "task work\n").unwrap();
        run_git(&wt, &["add", "-A"]);
        run_git(&wt, &["commit", "-q", "-m", "task work"]);
        let before = branch_sha(&wt, "shelbi/task1");
        // Deliberately NOT detached: the primary stays pinned to the branch.

        // Blocker fix lands on origin/main, forcing a rebase that moves the tip.
        advance_origin_main(base.path(), &origin, "add fix", |r| {
            std::fs::write(r.join("fix.txt"), "fixed\n").unwrap();
        });

        let project = probe_project(base.path(), &["test -f fix.txt"]);
        let task = probe_task("shelbi/task1");
        let report = probe_in_workflow(
            &project,
            None,
            &task,
            "shelbi/task1",
            RebasePolicy::RebaseOntoDefault,
        )
        .unwrap();

        assert!(!report.rebase_conflict.conflicts, "clean rebase expected");
        assert_eq!(report.local_checks.len(), 1, "the local check must run");
        assert_eq!(
            report.local_checks[0].exit_code, 0,
            "check should see the rebased default: {}",
            report.local_checks[0].output_tail
        );

        // The durable ref advanced onto the rebased default.
        assert_ne!(
            branch_sha(&wt, "shelbi/task1"),
            before,
            "task branch must advance after the rebase"
        );
        assert_eq!(
            report.head_sha,
            branch_sha(&wt, "shelbi/task1"),
            "head_sha must be the rebased branch tip"
        );

        // The primary checkout was detached in place: HEAD stayed on the
        // pre-probe commit and the working tree is byte-for-byte intact.
        assert_eq!(
            head_sha(&wt),
            before,
            "primary HEAD must stay at the reviewed commit"
        );
        assert_eq!(
            probe_git_stdout(&wt, &["rev-parse", "--abbrev-ref", "HEAD"]),
            "HEAD",
            "primary checkout must be detached to free the branch ref"
        );
        assert!(
            wt.join("work.txt").exists(),
            "primary working tree must be preserved"
        );
        assert!(
            !wt.join("fix.txt").exists(),
            "primary must not receive files from the probe's rebase"
        );
    }

    #[test]
    fn probe_blocks_when_a_linked_workspace_worktree_holds_the_task_branch() {
        let _home = crate::test_lock::shared_home();
        // A *second* workspace worktree (an active worker) holds the branch.
        // Unlike the primary checkout, detaching it would disturb that worker,
        // so the probe must refuse with a structured error naming the worktree
        // — and must not advance the ref.
        let (base, origin, wt) = setup_origin_and_worktree();

        run_git(&wt, &["checkout", "-q", "-b", "shelbi/task1"]);
        std::fs::write(wt.join("work.txt"), "task work\n").unwrap();
        run_git(&wt, &["add", "-A"]);
        run_git(&wt, &["commit", "-q", "-m", "task work"]);
        let before = branch_sha(&wt, "shelbi/task1");

        // Free the branch from the primary, then hand it to a linked worktree.
        run_git(&wt, &["checkout", "-q", "--detach"]);
        let linked = base.path().join("linked-ws");
        run_git(
            &wt,
            &[
                "worktree",
                "add",
                "-q",
                linked.to_str().unwrap(),
                "shelbi/task1",
            ],
        );

        // Force a rebase that would move the branch, reaching the advance path.
        advance_origin_main(base.path(), &origin, "add fix", |r| {
            std::fs::write(r.join("fix.txt"), "fixed\n").unwrap();
        });

        let project = probe_project(base.path(), &["test -f fix.txt"]);
        let task = probe_task("shelbi/task1");
        let err = probe_in_workflow(
            &project,
            None,
            &task,
            "shelbi/task1",
            RebasePolicy::RebaseOntoDefault,
        )
        .unwrap_err()
        .to_string();

        assert!(
            err.contains("another workspace worktree"),
            "error must name the collision class: {err}"
        );
        assert!(
            err.contains("linked-ws"),
            "error must name the blocking worktree: {err}"
        );
        assert_eq!(
            branch_sha(&wt, "shelbi/task1"),
            before,
            "a blocked probe must not advance the branch ref"
        );
    }

    #[test]
    fn probe_refuses_linked_worktree_before_running_any_local_check() {
        let _home = crate::test_lock::shared_home();
        // A linked workspace worktree holds the branch, exactly as above — but
        // here `origin/main` is NOT advanced, so the probe's rebase is a no-op
        // and the branch ref never moves. The late guard only runs on the
        // ref-advance path, so without the early preflight this probe would
        // sail past the collision, run every local check (~10 minutes of
        // `cargo build` + `cargo test` on a real hub), and only then notice.
        // The early preflight must refuse up front, before any check runs.
        let (base, _origin, wt) = setup_origin_and_worktree();

        run_git(&wt, &["checkout", "-q", "-b", "shelbi/task1"]);
        std::fs::write(wt.join("work.txt"), "task work\n").unwrap();
        run_git(&wt, &["add", "-A"]);
        run_git(&wt, &["commit", "-q", "-m", "task work"]);
        let before = branch_sha(&wt, "shelbi/task1");

        // Free the branch from the primary, then hand it to a linked worktree.
        run_git(&wt, &["checkout", "-q", "--detach"]);
        let linked = base.path().join("linked-ws");
        run_git(
            &wt,
            &[
                "worktree",
                "add",
                "-q",
                linked.to_str().unwrap(),
                "shelbi/task1",
            ],
        );

        // The one local check records that it ran by creating this sentinel.
        // A genuine early refusal never reaches it, so the file must be absent.
        let sentinel = base.path().join("check-ran.sentinel");
        let check = format!("touch {}", sentinel.to_str().unwrap());
        let project = probe_project(base.path(), &[check.as_str()]);
        let task = probe_task("shelbi/task1");
        let err = probe_in_workflow(
            &project,
            None,
            &task,
            "shelbi/task1",
            RebasePolicy::RebaseOntoDefault,
        )
        .unwrap_err()
        .to_string();

        assert!(
            err.contains("another workspace worktree"),
            "error must name the collision class: {err}"
        );
        assert!(
            err.contains("linked-ws"),
            "error must name the blocking worktree: {err}"
        );
        assert!(
            !sentinel.exists(),
            "no local check must run when the probe refuses up front"
        );
        assert_eq!(
            branch_sha(&wt, "shelbi/task1"),
            before,
            "a blocked probe must not advance the branch ref"
        );
    }

    #[test]
    fn refuse_if_linked_worktree_holds_blocks_only_non_primary_holders() {
        let primary = "/repo/main".to_string();
        let linked = "/repo/.shelbi/wt/other".to_string();

        // Nothing checked out, or only the primary: a no-op the probe proceeds
        // through (the primary is detached in place later).
        assert!(refuse_if_linked_worktree_holds("b", &[], &primary).is_ok());
        assert!(
            refuse_if_linked_worktree_holds("b", std::slice::from_ref(&primary), &primary)
                .is_ok()
        );

        // A linked holder blocks, naming itself in the message.
        let err = refuse_if_linked_worktree_holds("b", std::slice::from_ref(&linked), &primary)
            .unwrap_err()
            .to_string();
        assert!(err.contains("another workspace worktree"), "{err}");
        assert!(err.contains(&linked), "{err}");
    }

    #[test]
    fn probe_blocks_when_primary_checkout_on_the_branch_is_dirty() {
        let _home = crate::test_lock::shared_home();
        // The primary checkout holds the branch AND has uncommitted user work.
        // Detaching wouldn't lose it, but silently moving HEAD out from under
        // pending edits is worse than a clear error, so the probe refuses and
        // names the remedy — without advancing the ref.
        let (base, origin, wt) = setup_origin_and_worktree();

        run_git(&wt, &["checkout", "-q", "-b", "shelbi/task1"]);
        std::fs::write(wt.join("work.txt"), "task work\n").unwrap();
        run_git(&wt, &["add", "-A"]);
        run_git(&wt, &["commit", "-q", "-m", "task work"]);
        let before = branch_sha(&wt, "shelbi/task1");
        // Uncommitted user edit in the primary checkout.
        std::fs::write(wt.join("work.txt"), "uncommitted user edit\n").unwrap();

        advance_origin_main(base.path(), &origin, "add fix", |r| {
            std::fs::write(r.join("fix.txt"), "fixed\n").unwrap();
        });

        let project = probe_project(base.path(), &["test -f fix.txt"]);
        let task = probe_task("shelbi/task1");
        let err = probe_in_workflow(
            &project,
            None,
            &task,
            "shelbi/task1",
            RebasePolicy::RebaseOntoDefault,
        )
        .unwrap_err()
        .to_string();

        assert!(
            err.contains("uncommitted changes"),
            "error must explain the dirty primary checkout: {err}"
        );
        assert_eq!(
            branch_sha(&wt, "shelbi/task1"),
            before,
            "a blocked probe must not advance the branch ref"
        );
        assert_eq!(
            std::fs::read_to_string(wt.join("work.txt")).unwrap(),
            "uncommitted user edit\n",
            "the user's uncommitted work must be left untouched"
        );
    }

    #[test]
    fn stacked_workflow_probe_uses_and_freezes_its_resolved_feature_base() {
        let _home = crate::test_lock::shared_home();
        let (base, _origin, wt) = setup_origin_and_worktree();

        run_git(&wt, &["checkout", "-q", "-b", "feature/app"]);
        std::fs::write(wt.join("app-base.txt"), "app feature base\n").unwrap();
        run_git(&wt, &["add", "app-base.txt"]);
        run_git(&wt, &["commit", "-q", "-m", "app feature base"]);
        run_git(&wt, &["push", "-q", "origin", "feature/app"]);
        let expected_base = branch_sha(&wt, "feature/app");

        run_git(&wt, &["checkout", "-q", "-b", "shelbi/task1"]);
        std::fs::write(wt.join("task-only.txt"), "reviewed subtask\n").unwrap();
        run_git(&wt, &["add", "task-only.txt"]);
        run_git(&wt, &["commit", "-q", "-m", "app subtask"]);
        detach_for_handoff(&wt, "shelbi/task1");

        let project = probe_project(base.path(), &["test -f app-base.txt"]);
        let task = probe_task("shelbi/task1");
        let mut workflow = shelbi_core::default_workflow();
        workflow.name = "app-subtask".into();
        workflow.git = Some(GitConfig {
            base_branch: Some("feature/app".into()),
            ..GitConfig::default()
        });

        let report = probe_in_workflow(
            &project,
            Some(&workflow),
            &task,
            "shelbi/task1",
            RebasePolicy::RebaseOntoDefault,
        )
        .unwrap();

        assert_eq!(report.base_branch, "feature/app");
        assert_eq!(report.base_sha, expected_base);
        assert_eq!(report.local_checks.len(), 1);
        assert_eq!(report.local_checks[0].exit_code, 0);
        assert_eq!(report.diff_size.files, 1);
        assert_eq!(
            report.head_sha,
            branch_sha(&wt, "shelbi/task1"),
            "the reported head and durable task ref must stay identical"
        );
    }

    #[test]
    fn probe_behind_but_clean_branch_reports_no_rebase_conflict() {
        let _home = crate::test_lock::shared_home();
        // Regression (zen-probe-false-rebase-conflict): main moved by one
        // commit touching none of the branch's files. The branch is one
        // behind and one ahead, and rebases cleanly, so neither conflict
        // probe may fire.
        let (base, origin, wt) = setup_origin_and_worktree();
        run_git(&wt, &["checkout", "-q", "-b", "shelbi/task1"]);
        std::fs::write(wt.join("work.txt"), "task work\n").unwrap();
        run_git(&wt, &["add", "-A"]);
        run_git(&wt, &["commit", "-q", "-m", "task work"]);
        detach_for_handoff(&wt, "shelbi/task1");
        advance_origin_main(base.path(), &origin, "unrelated merge", |r| {
            std::fs::write(r.join("other.txt"), "other\n").unwrap();
        });

        let project = probe_project(base.path(), &["true"]);
        let task = probe_task("shelbi/task1");
        for policy in [RebasePolicy::AsIs, RebasePolicy::RebaseOntoDefault] {
            if policy == RebasePolicy::AsIs {
                // AsIs never fetches; give the local base the moved tip.
                run_git(&wt, &["fetch", "-q", "origin", "main:main"]);
            }
            let report = probe_in_workflow(&project, None, &task, "shelbi/task1", policy)
                .unwrap_or_else(|e| panic!("{policy:?} probe failed: {e}"));
            assert!(
                !report.rebase_conflict.conflicts && report.rebase_conflict.files.is_empty(),
                "{policy:?}: clean rebase expected, got {:?}",
                report.rebase_conflict
            );
            assert!(!report.merge_conflict.conflicts, "{policy:?}");
        }
    }

    /// Turn commit signing on with a key that can't be loaded, the way a
    /// machine looks when its key is only in an agent this session can't reach.
    fn sign_with_an_unusable_key(repo: &std::path::Path) {
        run_git(repo, &["config", "commit.gpgsign", "true"]);
        run_git(repo, &["config", "gpg.format", "ssh"]);
        let key = repo.join(".git/no-such-key.pub");
        run_git(repo, &["config", "user.signingkey", key.to_str().unwrap()]);
    }

    #[test]
    fn probe_checks_a_behind_branch_when_commits_cannot_be_signed() {
        let _home = crate::test_lock::shared_home();
        let (base, origin, wt) = setup_origin_and_worktree();
        run_git(&wt, &["checkout", "-q", "-b", "shelbi/task1"]);
        std::fs::write(wt.join("work.txt"), "task work\n").unwrap();
        run_git(&wt, &["add", "-A"]);
        run_git(&wt, &["commit", "-q", "-m", "task work"]);
        let task_head = branch_sha(&wt, "shelbi/task1");
        detach_for_handoff(&wt, "shelbi/task1");
        advance_origin_main(base.path(), &origin, "unrelated merge", |r| {
            std::fs::write(r.join("other.txt"), "other\n").unwrap();
        });
        sign_with_an_unusable_key(&wt);

        // The check sees the branch's work on top of the moved base.
        let project = probe_project(base.path(), &["test -f work.txt && test -f other.txt"]);
        let task = probe_task("shelbi/task1");
        for policy in [RebasePolicy::RebaseOntoDefault, RebasePolicy::AsIs] {
            if policy == RebasePolicy::AsIs {
                // AsIs never fetches; give the local base the moved tip.
                run_git(&wt, &["fetch", "-q", "origin", "main:main"]);
            }
            let report = probe_in_workflow(&project, None, &task, "shelbi/task1", policy)
                .unwrap_or_else(|e| panic!("{policy:?} probe failed: {e}"));
            assert!(!report.rebase_conflict.conflicts, "{policy:?}");
            assert!(!report.merge_conflict.conflicts, "{policy:?}");
            assert_eq!(report.local_checks[0].exit_code, 0, "{policy:?}");
            assert_eq!(report.diff_size.files, 1, "{policy:?}");
            // The unsigned trial commits must not replace the branch's own.
            assert_eq!(report.head_sha, task_head, "{policy:?}");
            assert_eq!(branch_sha(&wt, "shelbi/task1"), task_head, "{policy:?}");
        }
    }

    #[test]
    fn probe_finds_a_rebase_conflict_past_a_commit_it_cannot_sign() {
        let _home = crate::test_lock::shared_home();
        let (base, origin, wt) = setup_origin_and_worktree();
        // The first commit replays cleanly, so signing it is what stops the
        // rebase. The conflict is in the second.
        run_git(&wt, &["checkout", "-q", "-b", "shelbi/task1"]);
        std::fs::write(wt.join("work.txt"), "task work\n").unwrap();
        run_git(&wt, &["add", "-A"]);
        run_git(&wt, &["commit", "-q", "-m", "task work"]);
        std::fs::write(wt.join("seed.txt"), "task side\n").unwrap();
        run_git(&wt, &["commit", "-q", "-am", "task edits seed"]);
        let task_head = branch_sha(&wt, "shelbi/task1");
        detach_for_handoff(&wt, "shelbi/task1");
        advance_origin_main(base.path(), &origin, "main edits seed", |r| {
            std::fs::write(r.join("seed.txt"), "main side\n").unwrap();
        });
        sign_with_an_unusable_key(&wt);

        let report = probe_in_workflow(
            &probe_project(base.path(), &["true"]),
            None,
            &probe_task("shelbi/task1"),
            "shelbi/task1",
            RebasePolicy::RebaseOntoDefault,
        )
        .unwrap();
        assert!(report.rebase_conflict.conflicts);
        assert_eq!(report.rebase_conflict.files, ["seed.txt"]);
        assert!(report.local_checks.is_empty());
        assert_eq!(branch_sha(&wt, "shelbi/task1"), task_head);
    }

    #[test]
    fn probe_names_the_machine_and_the_fix_when_it_needs_a_signed_rebase() {
        let _home = crate::test_lock::shared_home();
        let (base, origin, wt) = setup_origin_and_worktree();
        // The branch's first commit already landed under another SHA. A rebase
        // drops it and applies the second cleanly; a merge of the unrebased
        // tip conflicts. Only the real rebase can answer for this branch.
        run_git(&wt, &["checkout", "-q", "-b", "shelbi/task1"]);
        std::fs::write(wt.join("seed.txt"), "first\n").unwrap();
        run_git(&wt, &["commit", "-q", "-am", "first"]);
        std::fs::write(wt.join("seed.txt"), "second\n").unwrap();
        run_git(&wt, &["commit", "-q", "-am", "second"]);
        let task_head = branch_sha(&wt, "shelbi/task1");
        detach_for_handoff(&wt, "shelbi/task1");
        advance_origin_main(base.path(), &origin, "first landed", |r| {
            std::fs::write(r.join("seed.txt"), "first\n").unwrap();
        });
        sign_with_an_unusable_key(&wt);

        let msg = probe_in_workflow(
            &probe_project(base.path(), &["true"]),
            None,
            &probe_task("shelbi/task1"),
            "shelbi/task1",
            RebasePolicy::RebaseOntoDefault,
        )
        .expect_err("the unrebased tip can't stand in for the rebase")
        .to_string();
        assert!(msg.contains("commit signing failed on machine `hub`"), "{msg}");
        assert!(msg.contains("SSH_AUTH_SOCK"), "{msg}");
        assert!(msg.contains("shelbi zen probe"), "{msg}");
        assert_eq!(branch_sha(&wt, "shelbi/task1"), task_head);
    }

    #[cfg(unix)]
    #[test]
    fn probe_surfaces_non_conflict_rebase_failure_as_an_error() {
        let _home = crate::test_lock::shared_home();
        // Regression (zen-probe-false-rebase-conflict): a rebase that fails for
        // a reason other than a conflict is an error naming the machine, not
        // `conflicts: true` with no files. A hook refuses this one, so signing
        // must not get the blame even though it is on and broken.
        let (base, origin, wt) = setup_origin_and_worktree();
        run_git(&wt, &["checkout", "-q", "-b", "shelbi/task1"]);
        std::fs::write(wt.join("work.txt"), "task work\n").unwrap();
        run_git(&wt, &["add", "-A"]);
        run_git(&wt, &["commit", "-q", "-m", "task work"]);
        detach_for_handoff(&wt, "shelbi/task1");
        advance_origin_main(base.path(), &origin, "unrelated merge", |r| {
            std::fs::write(r.join("other.txt"), "other\n").unwrap();
        });
        sign_with_an_unusable_key(&wt);
        shelbi_state::test_support::write_executable(
            wt.join(".git/hooks/pre-rebase"),
            "#!/bin/sh\nexit 1\n",
        );

        let msg = probe_in_workflow(
            &probe_project(base.path(), &["true"]),
            None,
            &probe_task("shelbi/task1"),
            "shelbi/task1",
            RebasePolicy::RebaseOntoDefault,
        )
        .expect_err("a refused rebase must not produce a report")
        .to_string();
        assert!(msg.contains("could not rebase task branch"), "{msg}");
        assert!(msg.contains("on machine `hub`"), "{msg}");
        assert!(!msg.contains("commit signing failed"), "{msg}");
    }

    #[test]
    fn probe_reports_rebase_conflict_and_skips_checks() {
        let _home = crate::test_lock::shared_home();
        // (b) The default advanced on the same lines the task touched, so the
        // rebase conflicts. The probe must report `rebase_conflict` with the
        // conflicting file, abort the rebase, and NOT run the local checks.
        let (base, origin, wt) = setup_origin_and_worktree();

        // Issue edits seed.txt.
        run_git(&wt, &["checkout", "-q", "-b", "shelbi/task1"]);
        std::fs::write(wt.join("seed.txt"), "task side\n").unwrap();
        run_git(&wt, &["commit", "-q", "-am", "task edits seed"]);
        let task_head = branch_sha(&wt, "shelbi/task1");
        detach_for_handoff(&wt, "shelbi/task1");
        let detached_workspace_head = head_sha(&wt);

        // Conflicting edit lands on origin/main.
        advance_origin_main(base.path(), &origin, "main edits seed", |r| {
            std::fs::write(r.join("seed.txt"), "main side\n").unwrap();
        });

        // A check that would obviously "pass" — proving the skip, not the
        // check result, is what suppresses it.
        let project = probe_project(base.path(), &["true"]);
        let task = probe_task("shelbi/task1");
        let report = probe_in_workflow(
            &project,
            None,
            &task,
            "shelbi/task1",
            RebasePolicy::RebaseOntoDefault,
        )
        .unwrap();

        assert!(
            report.rebase_conflict.conflicts,
            "expected a rebase conflict"
        );
        assert!(
            report.rebase_conflict.files.iter().any(|f| f == "seed.txt"),
            "conflict files should name seed.txt, got {:?}",
            report.rebase_conflict.files
        );
        assert!(
            report.local_checks.is_empty(),
            "local checks must be skipped on rebase conflict, got {:?}",
            report.local_checks
        );
        // The three-way merge conflicts too, so no correct integration commit
        // exists and the report carries none to publish or land.
        assert!(
            report.merge_conflict.conflicts,
            "{:?}",
            report.merge_conflict
        );
        assert_eq!(report.integration_sha, None);
        assert_eq!(report.head_sha, task_head);
        assert_eq!(branch_sha(&wt, "shelbi/task1"), task_head);
        assert_eq!(head_sha(&wt), detached_workspace_head);

        // The conflict and abort happened only in the temporary worktree.
        // The detached assigned workspace remains clean and unchanged.
        assert!(
            probe_git_stdout(&wt, &["status", "--porcelain"]).is_empty(),
            "worktree must be clean after the aborted rebase"
        );
    }

    #[test]
    fn asis_dry_run_flags_a_branch_the_squash_merge_would_silently_revert() {
        let _home = crate::test_lock::shared_home();
        // A sibling PR deleted SYMBOL_X on the default branch after this branch
        // was cut. The branch's *net* diff no longer touches SYMBOL_X, so
        // GitHub's squash-merge (modelled by `merge-tree`) integrates cleanly —
        // yet a sequential rebase conflicts on the intermediate commit that
        // touched the now-deleted region. The AsIs dry-run never lands a rebase,
        // so before this fix it reported the branch as cleanly mergeable and
        // `gh pr merge --squash` would have silently reverted the sibling. It
        // must now surface the divergence as a rebase conflict.
        let (base, _origin, wt) = setup_origin_and_worktree();

        // Base commit carrying SYMBOL_X.
        run_git(&wt, &["checkout", "-q", "main"]);
        std::fs::write(wt.join("app.rs"), "a\nb\nSYMBOL_X\nc\nd\n").unwrap();
        run_git(&wt, &["add", "app.rs"]);
        run_git(&wt, &["commit", "-q", "-m", "base: has SYMBOL_X"]);

        // Branch cut from that base: touch then restore SYMBOL_X, add a tail, so
        // the net diff is benign but a replay of the first commit collides with
        // the deletion.
        run_git(&wt, &["checkout", "-q", "-b", "shelbi/task1"]);
        std::fs::write(wt.join("app.rs"), "a\nb\nSYMBOL_X_touched\nc\nd\n").unwrap();
        run_git(&wt, &["commit", "-q", "-am", "c1: touch SYMBOL_X"]);
        std::fs::write(wt.join("app.rs"), "a\nb\nSYMBOL_X\nc\nNEW_at_end\n").unwrap();
        run_git(&wt, &["commit", "-q", "-am", "c2: restore SYMBOL_X, add tail"]);
        let task_head = branch_sha(&wt, "shelbi/task1");

        // The sibling deletion lands on the *local* default branch — AsIs reads
        // its base locally and never fetches.
        run_git(&wt, &["checkout", "-q", "main"]);
        std::fs::write(wt.join("app.rs"), "a\nb\nc\nd\n").unwrap();
        run_git(&wt, &["commit", "-q", "-am", "#465: delete SYMBOL_X"]);

        // Detach from the task branch to model handoff, then probe as-is.
        run_git(&wt, &["checkout", "-q", "shelbi/task1"]);
        detach_for_handoff(&wt, "shelbi/task1");

        let project = probe_project(base.path(), &["true"]);
        let task = probe_task("shelbi/task1");
        let report =
            probe_in_workflow(&project, None, &task, "shelbi/task1", RebasePolicy::AsIs).unwrap();

        // The mechanical squash-merge model sees no textual conflict...
        assert!(
            !report.merge_conflict.conflicts,
            "merge-tree should report the delete/modify as clean, got {:?}",
            report.merge_conflict
        );
        // ...but the detect-only rebase surfaces the divergence.
        assert!(
            report.rebase_conflict.conflicts,
            "AsIs must detect that a rebase would conflict"
        );
        assert!(
            report.rebase_conflict.files.iter().any(|f| f == "app.rs"),
            "conflict files should name app.rs, got {:?}",
            report.rebase_conflict.files
        );
        // A branch reported as needs-rebase must not have its stale content
        // tested and reported green.
        assert!(
            report.local_checks.is_empty(),
            "local checks must be skipped when a rebase would conflict, got {:?}",
            report.local_checks
        );
        // The behind count is truthful: the branch does not contain the tip that
        // deleted SYMBOL_X, so it is not `behind: 0`.
        assert!(
            report.branch_divergence.behind >= 1,
            "branch is behind the base that deleted SYMBOL_X, got {:?}",
            report.branch_divergence
        );
        // The AsIs contract holds: the durable task ref never moved.
        assert_eq!(branch_sha(&wt, "shelbi/task1"), task_head);

        // End to end: the dry-run gate blocks the merge with a rebase-conflict
        // reason rather than waving the silent revert through.
        let decision = evaluate_probe("task1", &report);
        assert_eq!(decision.action, DryRunAction::BlockMerge);
        assert_eq!(decision.detail, "rebase-conflict");
    }

    /// Reproduce the `tui-about` (#1933) history: the task branch tip is a
    /// two-parent merge commit whose first parent is the task work rebased
    /// onto main at the time and whose second parent is an older integration
    /// commit cut from an even older main. The merge keeps the first parent's
    /// tree (`-s ours`). Main then moves on (#1935: a new `textbox.rs` and a
    /// converted `seed.txt`), so the tip's tree predates the base.
    ///
    /// `conflicting_replay` gives the older integration commit different
    /// `feature.txt` content, so a sequential rebase of the tip (which
    /// linearizes the merge and replays both sides) conflicts on it, as the
    /// real rebase did. Otherwise the older commit replays as a no-op.
    ///
    /// Returns the temp base, the worktree, the new base (`main` and
    /// `origin/main`), and the merge-commit tip.
    fn merge_commit_tip_behind_main(
        conflicting_replay: bool,
    ) -> (tempfile::TempDir, PathBuf, String, String) {
        let (base, origin, wt) = setup_origin_and_worktree();

        // The older integration commit, cut from the original main.
        run_git(&wt, &["checkout", "-q", "-b", "old-integration"]);
        let old_feature = if conflicting_replay {
            "older feature\n"
        } else {
            "feature\n"
        };
        std::fs::write(wt.join("feature.txt"), old_feature).unwrap();
        run_git(&wt, &["add", "feature.txt"]);
        run_git(&wt, &["commit", "-q", "-m", "older integration commit"]);

        // #1934 lands; the task work is rebased onto it.
        advance_origin_main(base.path(), &origin, "1934 footer", |r| {
            std::fs::write(r.join("footer.txt"), "footer\n").unwrap();
        });
        run_git(&wt, &["fetch", "-q", "origin"]);
        run_git(
            &wt,
            &["checkout", "-q", "-b", "shelbi/task1", "origin/main"],
        );
        std::fs::write(wt.join("feature.txt"), "feature\n").unwrap();
        run_git(&wt, &["add", "feature.txt"]);
        run_git(&wt, &["commit", "-q", "-m", "task work rebased onto main"]);
        let rebased = head_sha(&wt);

        // The tip: merge the older integration commit, keeping our tree.
        run_git(
            &wt,
            &["merge", "-q", "-s", "ours", "--no-edit", "old-integration"],
        );
        let tip = head_sha(&wt);
        assert_eq!(
            probe_git_stdout(&wt, &["rev-parse", &format!("{tip}^{{tree}}")]),
            probe_git_stdout(&wt, &["rev-parse", &format!("{rebased}^{{tree}}")]),
            "the merge-commit tip must carry its first parent's tree"
        );

        // #1935 lands after the tip was built.
        advance_origin_main(base.path(), &origin, "1935 textbox", |r| {
            std::fs::write(r.join("textbox.rs"), "pub struct Textbox;\n").unwrap();
            std::fs::write(r.join("seed.txt"), "seed\nconverted\n").unwrap();
        });
        run_git(&wt, &["fetch", "-q", "origin"]);
        // AsIs reads its base from the local default branch; keep it current.
        run_git(&wt, &["branch", "-f", "main", "origin/main"]);
        let new_base = probe_git_stdout(&wt, &["rev-parse", "origin/main"]);
        detach_for_handoff(&wt, "shelbi/task1");
        (base, wt, new_base, tip)
    }

    #[test]
    fn integration_keeps_main_commits_a_merge_commit_tip_predates() {
        let _home = crate::test_lock::shared_home();
        let (base, wt, new_base, tip) = merge_commit_tip_behind_main(false);

        // The check reads the working tree, proving the integration's files
        // (not the stale tip's) are what the local checks see.
        let project = probe_project(
            base.path(),
            &["test -f textbox.rs && grep -q converted seed.txt && test -f feature.txt"],
        );
        let task = probe_task("shelbi/task1");
        let report =
            probe_in_workflow(&project, None, &task, "shelbi/task1", RebasePolicy::AsIs).unwrap();

        assert_eq!(report.base_sha, new_base);
        assert_eq!(report.head_sha, tip, "AsIs reports the unrebased tip");
        assert!(
            !report.rebase_conflict.conflicts,
            "{:?}",
            report.rebase_conflict
        );
        assert!(
            !report.merge_conflict.conflicts,
            "{:?}",
            report.merge_conflict
        );
        let integration = report.integration_sha.clone().expect("integration commit");
        assert_eq!(
            probe_git_stdout(&wt, &["rev-parse", &format!("{integration}^")]),
            new_base,
            "the integration commit's sole parent is the reviewed base"
        );
        // Before the fix the integration took the tip's tree verbatim, which
        // deleted textbox.rs and reverted seed.txt.
        assert_eq!(
            probe_git_stdout(&wt, &["show", &format!("{integration}:textbox.rs")]),
            "pub struct Textbox;"
        );
        assert_eq!(
            probe_git_stdout(&wt, &["show", &format!("{integration}:seed.txt")]),
            "seed\nconverted"
        );
        assert_eq!(
            probe_git_stdout(&wt, &["show", &format!("{integration}:feature.txt")]),
            "feature"
        );
        assert_eq!(
            probe_git_stdout(&wt, &["diff", "--name-only", &new_base, &integration]),
            "feature.txt",
            "landing changes only what the branch changed"
        );
        // diff_size is base -> integration: the one added file, no removals.
        assert_eq!(
            report.diff_size,
            DiffSize {
                files: 1,
                lines_added: 1,
                lines_removed: 0,
            }
        );
        assert_eq!(report.local_checks.len(), 1);
        assert_eq!(
            report.local_checks[0].exit_code, 0,
            "{}",
            report.local_checks[0].output_tail
        );
        assert_eq!(
            branch_sha(&wt, "shelbi/task1"),
            tip,
            "AsIs never moves the ref"
        );
    }

    #[test]
    fn probe_fails_closed_when_a_merge_commit_tip_does_not_rebase() {
        let _home = crate::test_lock::shared_home();
        // The incident: the rebase conflicts replaying the older integration
        // commit, the three-way merge looks clean, and the old probe built its
        // integration commit from the tip's stale tree.
        let (base, wt, _new_base, tip) = merge_commit_tip_behind_main(true);

        let project = probe_project(base.path(), &["true"]);
        let task = probe_task("shelbi/task1");
        let error = probe_in_workflow(
            &project,
            None,
            &task,
            "shelbi/task1",
            RebasePolicy::RebaseOntoDefault,
        )
        .unwrap_err()
        .to_string();

        assert!(error.contains("merge commit"), "{error}");
        assert!(error.contains(&tip), "names the merge-commit tip: {error}");
        assert!(error.contains("feature.txt"), "names the conflict: {error}");
        assert_eq!(
            branch_sha(&wt, "shelbi/task1"),
            tip,
            "a refused probe leaves the task ref where it was"
        );
    }

    #[test]
    fn integration_scope_rejects_a_tree_that_reverts_untouched_base_files() {
        let _home = crate::test_lock::shared_home();
        let (_base, wt, new_base, tip) = merge_commit_tip_behind_main(false);
        let host = Host::Local;

        // The integration the old probe built: the tip's tree on the new base.
        let tip_tree = probe_git_stdout(&wt, &["rev-parse", &format!("{tip}^{{tree}}")]);
        let stale = probe_git_stdout(
            &wt,
            &[
                "commit-tree",
                &tip_tree,
                "-p",
                &new_base,
                "-m",
                "stale integration",
            ],
        );
        let error = verify_integration_scope(&host, &wt, &new_base, &tip, &stale)
            .unwrap_err()
            .to_string();
        assert!(error.contains("drops textbox.rs"), "{error}");
        assert!(error.contains("rewrites seed.txt"), "{error}");
        // pr-create and pr-merge re-verify a pinned identity the same way, so
        // an identity carrying the stale integration is refused there too.
        let error = verify_integration_commit(&host, wt.to_str().unwrap(), &new_base, &tip, &stale)
            .unwrap_err()
            .to_string();
        assert!(error.contains("three-way integration tree"), "{error}");

        // The real integration passes both checks.
        let integration =
            create_squash_integration_commit(
                &host, &wt, &new_base, &tip, "squash", &probe_task("shelbi/task1"),
            )
            .unwrap();
        verify_integration_scope(&host, &wt, &new_base, &tip, &integration).unwrap();
        assert_eq!(
            probe_git_stdout(&wt, &["show", &format!("{integration}:textbox.rs")]),
            "pub struct Textbox;"
        );
    }

    #[test]
    fn probe_on_current_worktree_does_not_rewrite_and_runs_checks() {
        let _home = crate::test_lock::shared_home();
        // (c) The worktree already contains the current default — fetch is a
        // no-op, the rebase is up-to-date, and the checks run immediately. We
        // prove "no extra work" by asserting HEAD is byte-for-byte unchanged
        // (no rewrite happened).
        let (base, _origin, wt) = setup_origin_and_worktree();

        run_git(&wt, &["checkout", "-q", "-b", "shelbi/task1"]);
        std::fs::write(wt.join("work.txt"), "task work\n").unwrap();
        run_git(&wt, &["add", "-A"]);
        run_git(&wt, &["commit", "-q", "-m", "task work"]);
        let before = branch_sha(&wt, "shelbi/task1");
        detach_for_handoff(&wt, "shelbi/task1");
        let detached_workspace_head = head_sha(&wt);

        let project = probe_project(base.path(), &["true"]);
        let task = probe_task("shelbi/task1");
        let report = probe_in_workflow(
            &project,
            None,
            &task,
            "shelbi/task1",
            RebasePolicy::RebaseOntoDefault,
        )
        .unwrap();

        assert!(
            !report.rebase_conflict.conflicts,
            "no conflict on a current worktree"
        );
        assert_eq!(
            report.local_checks.len(),
            1,
            "the check runs when up to date"
        );
        assert_eq!(report.local_checks[0].exit_code, 0);
        assert_eq!(
            branch_sha(&wt, "shelbi/task1"),
            before,
            "an up-to-date branch must not be rewritten"
        );
        assert_eq!(head_sha(&wt), detached_workspace_head);
        assert_eq!(
            report.head_sha, before,
            "head_sha must be the (unmoved) branch tip"
        );
        assert_eq!(
            probe_git_stdout(
                &wt,
                &[
                    "rev-parse",
                    &format!("{}^", report.integration_sha.as_deref().unwrap())
                ]
            ),
            report.base_sha,
            "the integration candidate must descend directly from the reviewed base"
        );
        assert_eq!(
            probe_git_stdout(
                &wt,
                &[
                    "rev-parse",
                    &format!("{}^{{tree}}", report.integration_sha.as_deref().unwrap())
                ],
            ),
            probe_git_stdout(&wt, &["rev-parse", &format!("{}^{{tree}}", report.head_sha)]),
            "the candidate must contain exactly the reviewed head tree"
        );
    }

    #[cfg(unix)]
    #[test]
    fn reused_workspace_probe_installs_reviewed_dependencies_in_isolation() {

        let _lock = crate::test_lock::acquire();
        let _home = ProbeHomeGuard::install();
        // A daemon launched for a production app can inherit this ambient
        // value. Probe installation must still include dev tools used by
        // lint, typecheck, and build checks.
        std::env::set_var("NODE_ENV", "production");
        let (base, _origin, wt) = setup_origin_and_worktree();
        let install_log = base.path().join("npm-install.log");
        let npm_script = format!(
            r#"#!/bin/sh
if [ "$1" = --version ]; then printf '%s\n' 10.0.0; exit 0; fi
printf '%s\n' "$PWD|$NPM_CONFIG_CACHE|$NODE_ENV|$*" > {install_log}
test "$(cat package-lock.json)" = reviewed-lock || exit 61
grep -q '"packageManager":"npm@10.0.0"' package.json || exit 62
test ! -e node_modules || exit 63
case " $* " in *" --include=dev "*) ;; *) exit 64 ;; esac
mkdir -p node_modules/review-tool node_modules/.bin
printf '%s\n' '#!/bin/sh' \
  'test "$(cat reviewed.txt)" = "old reviewed task" || exit 21' \
  'test "$(cat node_modules/review-tool/source-marker)" = installed-from-reviewed-lock || exit 22' \
  'printf "mutated only in probe\n" > node_modules/review-tool/source-marker' \
  'printf "checked:%s\n" "$(git rev-parse HEAD)"' \
  > node_modules/review-tool/check-reviewed
chmod +x node_modules/review-tool/check-reviewed
printf '%s\n' installed-from-reviewed-lock > node_modules/review-tool/source-marker
ln -s ../review-tool/check-reviewed node_modules/.bin/review-tool
"#,
            install_log = shelbi_agent::shell_escape(&install_log.to_string_lossy()),
        );
        let _tools = LoginToolGuard::install("npm", &npm_script);

        // The old task's package metadata and lockfile are reviewed together.
        // The fake package manager accepts only this exact pair.
        std::fs::create_dir_all(wt.join("site")).unwrap();
        std::fs::write(wt.join(".gitignore"), "site/node_modules/\n").unwrap();
        std::fs::write(
            wt.join("site/package.json"),
            "{\"private\":true,\"packageManager\":\"npm@10.0.0\"}\n",
        )
        .unwrap();
        std::fs::write(wt.join("site/package-lock.json"), "reviewed-lock\n").unwrap();
        std::fs::write(wt.join("replacement.txt"), "replacement base\n").unwrap();
        run_git(
            &wt,
            &[
                "add",
                ".gitignore",
                "site/package.json",
                "site/package-lock.json",
                "replacement.txt",
            ],
        );
        run_git(&wt, &["commit", "-q", "-m", "add site package"]);
        run_git(&wt, &["push", "-q", "origin", "main"]);

        run_git(&wt, &["checkout", "-q", "-b", "shelbi/task1"]);
        std::fs::write(wt.join("site/reviewed.txt"), "old reviewed task\n").unwrap();
        run_git(&wt, &["add", "site/reviewed.txt"]);
        run_git(&wt, &["commit", "-q", "-m", "reviewed site task"]);
        let reviewed_head = branch_sha(&wt, "shelbi/task1");
        detach_for_handoff(&wt, "shelbi/task1");

        // The freed slot now serves an unrelated replacement task. Its
        // package metadata and installed dependency both disagree with the
        // reviewed task, so consuming either would make the check fail.
        run_git(&wt, &["checkout", "-q", "-b", "replacement-task", "main"]);
        std::fs::write(wt.join("replacement.txt"), "replacement staged\n").unwrap();
        run_git(&wt, &["add", "replacement.txt"]);
        std::fs::write(wt.join("replacement.txt"), "replacement unstaged\n").unwrap();
        std::fs::write(wt.join("replacement-untracked.txt"), "untracked\n").unwrap();
        std::fs::write(
            wt.join("site/package.json"),
            "{\"private\":true,\"packageManager\":\"pnpm@9.0.0\"}\n",
        )
        .unwrap();
        std::fs::write(wt.join("site/package-lock.json"), "replacement-lock\n").unwrap();

        let dependency = wt.join("site/node_modules/review-tool");
        std::fs::create_dir_all(&dependency).unwrap();
        std::fs::write(dependency.join("source-marker"), "replacement-dependency\n").unwrap();

        let replacement_branch_before =
            probe_git_stdout(&wt, &["rev-parse", "--abbrev-ref", "HEAD"]);
        let replacement_head_before = head_sha(&wt);
        let replacement_status_before =
            probe_git_stdout(&wt, &["status", "--porcelain=v1", "--untracked-files=all"]);
        let replacement_index_before = probe_git_stdout(&wt, &["diff", "--cached", "--binary"]);
        let replacement_diff_before = probe_git_stdout(&wt, &["diff", "--binary"]);
        let replacement_file_before = std::fs::read(wt.join("replacement.txt")).unwrap();
        let replacement_untracked_before =
            std::fs::read(wt.join("replacement-untracked.txt")).unwrap();
        let replacement_package_before = std::fs::read(wt.join("site/package.json")).unwrap();
        let replacement_lock_before = std::fs::read(wt.join("site/package-lock.json")).unwrap();
        let source_dependency_before = std::fs::read(dependency.join("source-marker")).unwrap();

        // `git worktree add` runs this hook in the new isolated checkout.
        // Its ignored dependency must not be accepted merely because it is
        // already present when bootstrap begins.
        let hook = wt.join(".git/hooks/post-checkout");
        shelbi_state::test_support::write_executable(
            &hook,
            "#!/bin/sh\ncase \"$PWD\" in *'.shelbi-probe-'*) mkdir -p site/node_modules/review-tool; printf '%s\\n' hook-injected > site/node_modules/review-tool/source-marker ;; esac\n",
        );

        let project = probe_project(base.path(), &["exit 99"]);
        let mut workflow = shelbi_core::default_workflow();
        workflow.zen = Some(shelbi_core::WorkflowZenConfig {
            checks: Some(ZenChecks {
                local: vec!["cd site && test -L node_modules/.bin/review-tool && \
                     ./node_modules/.bin/review-tool"
                    .into()],
            }),
            ..Default::default()
        });
        let report = probe_in_workflow(
            &project,
            Some(&workflow),
            &probe_task("shelbi/task1"),
            "shelbi/task1",
            RebasePolicy::RebaseOntoDefault,
        )
        .unwrap();

        assert_eq!(report.head_sha, reviewed_head);
        assert_eq!(report.head_sha, branch_sha(&wt, "shelbi/task1"));
        assert_eq!(report.local_checks.len(), 1);
        assert_eq!(
            report.local_checks[0].exit_code, 0,
            "ignored dependency-backed check failed: {}",
            report.local_checks[0].output_tail
        );
        assert!(
            report.local_checks[0].output_tail.contains(&format!(
                "checked:{}",
                report.integration_sha.as_deref().unwrap()
            )),
            "check must run against the exact integration commit: {}",
            report.local_checks[0].output_tail
        );

        let install = std::fs::read_to_string(&install_log).unwrap();
        let fields: Vec<_> = install.trim().split('|').collect();
        assert_eq!(fields.len(), 4, "unexpected npm invocation log: {install}");
        assert_ne!(fields[0], wt.join("site").to_string_lossy());
        assert!(fields[0].contains(".shelbi-probe-"), "{install}");
        assert_eq!(
            fields[1],
            base.path()
                .join(".shelbi/cache/zen-node/npm")
                .to_string_lossy()
        );
        assert_eq!(fields[2], "development", "{install}");
        assert!(fields[3].starts_with("ci --prefer-offline"), "{install}");
        assert!(fields[3].contains("--include=dev"), "{install}");

        // No byte in the replacement task was a dependency input or write
        // target, even though the installed check modified its isolated copy.
        assert_eq!(
            std::fs::read(dependency.join("source-marker")).unwrap(),
            source_dependency_before
        );
        assert_eq!(
            probe_git_stdout(&wt, &["rev-parse", "--abbrev-ref", "HEAD"]),
            replacement_branch_before
        );
        assert_eq!(head_sha(&wt), replacement_head_before);
        assert_eq!(
            probe_git_stdout(&wt, &["status", "--porcelain=v1", "--untracked-files=all"]),
            replacement_status_before
        );
        assert_eq!(
            probe_git_stdout(&wt, &["diff", "--cached", "--binary"]),
            replacement_index_before
        );
        assert_eq!(
            probe_git_stdout(&wt, &["diff", "--binary"]),
            replacement_diff_before
        );
        assert_eq!(
            std::fs::read(wt.join("replacement.txt")).unwrap(),
            replacement_file_before
        );
        assert_eq!(
            std::fs::read(wt.join("replacement-untracked.txt")).unwrap(),
            replacement_untracked_before
        );
        assert_eq!(
            std::fs::read(wt.join("site/package.json")).unwrap(),
            replacement_package_before
        );
        assert_eq!(
            std::fs::read(wt.join("site/package-lock.json")).unwrap(),
            replacement_lock_before
        );
    }

    #[cfg(unix)]
    #[test]
    fn reviewed_package_manager_and_lockfile_mismatch_fails_before_checks() {
        let _lock = crate::test_lock::acquire();
        let _home = ProbeHomeGuard::install();
        let (base, _origin, wt) = setup_origin_and_worktree();
        let npm_invoked = base.path().join("npm-was-invoked");
        let npm_script = format!(
            "#!/bin/sh\nprintf invoked > {}\n",
            shelbi_agent::shell_escape(&npm_invoked.to_string_lossy())
        );
        let _tools = LoginToolGuard::install("npm", &npm_script);

        run_git(&wt, &["checkout", "-q", "-b", "shelbi/task1"]);
        std::fs::write(wt.join(".gitignore"), "node_modules/\n").unwrap();
        std::fs::write(
            wt.join("package.json"),
            "{\"private\":true,\"packageManager\":\"pnpm@9.0.0\"}\n",
        )
        .unwrap();
        std::fs::write(wt.join("package-lock.json"), "npm-lock\n").unwrap();
        run_git(
            &wt,
            &["add", ".gitignore", "package.json", "package-lock.json"],
        );
        run_git(
            &wt,
            &["commit", "-q", "-m", "mismatched reviewed package metadata"],
        );
        let reviewed_head = branch_sha(&wt, "shelbi/task1");
        detach_for_handoff(&wt, "shelbi/task1");

        // Reuse the freed slot for a dirty replacement task. A fail-closed
        // dependency decision for the reviewed branch must not inspect,
        // clean, or otherwise rewrite this live checkout.
        run_git(&wt, &["checkout", "-q", "-b", "replacement-task", "main"]);
        std::fs::write(wt.join("replacement.txt"), "replacement staged\n").unwrap();
        run_git(&wt, &["add", "replacement.txt"]);
        std::fs::write(wt.join("replacement.txt"), "replacement unstaged\n").unwrap();
        std::fs::write(wt.join("replacement-untracked.txt"), "untracked\n").unwrap();
        let replacement_dependency = wt.join("node_modules/replacement-marker");
        std::fs::create_dir_all(replacement_dependency.parent().unwrap()).unwrap();
        std::fs::write(&replacement_dependency, "replacement dependency\n").unwrap();

        let replacement_branch_before =
            probe_git_stdout(&wt, &["rev-parse", "--abbrev-ref", "HEAD"]);
        let replacement_head_before = head_sha(&wt);
        let replacement_status_before =
            probe_git_stdout(&wt, &["status", "--porcelain=v1", "--untracked-files=all"]);
        let replacement_index_before = probe_git_stdout(&wt, &["diff", "--cached", "--binary"]);
        let replacement_diff_before = probe_git_stdout(&wt, &["diff", "--binary"]);
        let replacement_file_before = std::fs::read(wt.join("replacement.txt")).unwrap();
        let replacement_untracked_before =
            std::fs::read(wt.join("replacement-untracked.txt")).unwrap();
        let replacement_dependency_before = std::fs::read(&replacement_dependency).unwrap();

        let check_ran = base.path().join("target/check-ran-after-mismatch");
        let project = probe_project(
            base.path(),
            &[&format!(
                "printf ran > {}",
                shelbi_agent::shell_escape(&check_ran.to_string_lossy())
            )],
        );
        let err = probe_in_workflow(
            &project,
            None,
            &probe_task("shelbi/task1"),
            "shelbi/task1",
            RebasePolicy::RebaseOntoDefault,
        )
        .unwrap_err()
        .to_string();

        assert!(err.contains("declares `pnpm@9.0.0`"), "{err}");
        assert!(err.contains("lockfile selects npm"), "{err}");
        assert!(err.contains("mismatched dependencies"), "{err}");
        assert!(!npm_invoked.exists(), "no installer may run after mismatch");
        assert!(!check_ran.exists(), "no local check may run after mismatch");
        assert_eq!(branch_sha(&wt, "shelbi/task1"), reviewed_head);
        assert_eq!(
            probe_git_stdout(&wt, &["rev-parse", "--abbrev-ref", "HEAD"]),
            replacement_branch_before
        );
        assert_eq!(head_sha(&wt), replacement_head_before);
        assert_eq!(
            probe_git_stdout(&wt, &["status", "--porcelain=v1", "--untracked-files=all"]),
            replacement_status_before
        );
        assert_eq!(
            probe_git_stdout(&wt, &["diff", "--cached", "--binary"]),
            replacement_index_before
        );
        assert_eq!(
            probe_git_stdout(&wt, &["diff", "--binary"]),
            replacement_diff_before
        );
        assert_eq!(
            std::fs::read(wt.join("replacement.txt")).unwrap(),
            replacement_file_before
        );
        assert_eq!(
            std::fs::read(wt.join("replacement-untracked.txt")).unwrap(),
            replacement_untracked_before
        );
        assert_eq!(
            std::fs::read(&replacement_dependency).unwrap(),
            replacement_dependency_before
        );
    }

    #[cfg(unix)]
    #[test]
    fn child_package_manager_mismatch_fails_before_install_or_checks() {
        let _lock = crate::test_lock::acquire();
        let _home = ProbeHomeGuard::install();
        let (base, _origin, wt) = setup_origin_and_worktree();
        let npm_invoked = base.path().join("npm-was-invoked-for-child");
        let npm_script = format!(
            "#!/bin/sh\nprintf invoked > {}\n",
            shelbi_agent::shell_escape(&npm_invoked.to_string_lossy())
        );
        let _tools = LoginToolGuard::install("npm", &npm_script);

        run_git(&wt, &["checkout", "-q", "-b", "shelbi/task1"]);
        std::fs::create_dir_all(wt.join("packages/app")).unwrap();
        std::fs::write(wt.join(".gitignore"), "node_modules/\n").unwrap();
        std::fs::write(
            wt.join("package.json"),
            "{\"private\":true,\"packageManager\":\"npm@10.0.0\"}\n",
        )
        .unwrap();
        std::fs::write(wt.join("package-lock.json"), "reviewed npm lock\n").unwrap();
        std::fs::write(
            wt.join("packages/app/package.json"),
            "{\"private\":true,\"packageManager\":\"pnpm@9.0.0\"}\n",
        )
        .unwrap();
        run_git(
            &wt,
            &[
                "add",
                ".gitignore",
                "package.json",
                "package-lock.json",
                "packages/app/package.json",
            ],
        );
        run_git(
            &wt,
            &["commit", "-q", "-m", "mismatched child package manager"],
        );
        detach_for_handoff(&wt, "shelbi/task1");

        let check_ran = base.path().join("target/check-ran-after-child-mismatch");
        let project = probe_project(
            base.path(),
            &[&format!(
                "printf ran > {}",
                shelbi_agent::shell_escape(&check_ran.to_string_lossy())
            )],
        );
        let err = probe_in_workflow(
            &project,
            None,
            &probe_task("shelbi/task1"),
            "shelbi/task1",
            RebasePolicy::RebaseOntoDefault,
        )
        .unwrap_err()
        .to_string();

        assert!(err.contains("packages/app/package.json"), "{err}");
        assert!(err.contains("declares `pnpm@9.0.0`"), "{err}");
        assert!(err.contains("covering lockfile selects npm"), "{err}");
        assert!(!npm_invoked.exists(), "no installer may run after mismatch");
        assert!(!check_ran.exists(), "no local check may run after mismatch");
    }

    #[cfg(unix)]
    #[test]
    fn child_only_package_manager_version_controls_root_installer() {
        let _lock = crate::test_lock::acquire();
        let _home = ProbeHomeGuard::install();

        for (manager, version, lockfile, tool) in [
            ("npm", "10.7.0", "package-lock.json", "npm"),
            ("bun", "1.2", "bun.lock", "bun"),
            ("pnpm", "9.12.0", "pnpm-lock.yaml", "corepack"),
        ] {
            let (base, _origin, wt) = setup_origin_and_worktree();
            let install_log = base.path().join(format!("{manager}-child-only.log"));
            let escaped_log = shelbi_agent::shell_escape(&install_log.to_string_lossy());
            let script = match manager {
                "npm" => format!(
                    "#!/bin/sh\nprintf '%s\\n' \"$*\" >> {escaped_log}\nif [ \"$1\" = --version ]; then printf '%s\\n' {version}; exit 0; fi\ntest \"$1\" = ci || exit 81\nmkdir -p node_modules\nprintf installed > node_modules/child-version-marker\n"
                ),
                "bun" => format!(
                    "#!/bin/sh\nprintf '%s\\n' \"$*\" >> {escaped_log}\nif [ \"$1\" = --version ]; then printf '%s\\n' {version}; exit 0; fi\ntest \"$1 $2\" = 'install --frozen-lockfile' || exit 82\nmkdir -p node_modules\nprintf installed > node_modules/child-version-marker\n"
                ),
                "pnpm" => format!(
                    "#!/bin/sh\nprintf '%s\\n' \"$*\" >> {escaped_log}\ntest \"$1\" = 'pnpm@{version}' || exit 83\ntest \"$2\" = install || exit 84\nmkdir -p node_modules\nprintf installed > node_modules/child-version-marker\n"
                ),
                _ => unreachable!(),
            };
            let _tools = LoginToolGuard::install(tool, &script);

            run_git(&wt, &["checkout", "-q", "-b", "shelbi/task1"]);
            std::fs::create_dir_all(wt.join("packages/app")).unwrap();
            std::fs::write(wt.join(".gitignore"), "node_modules/\n").unwrap();
            std::fs::write(wt.join("package.json"), "{\"private\":true}\n").unwrap();
            std::fs::write(
                wt.join("packages/app/package.json"),
                format!("{{\"private\":true,\"packageManager\":\"{manager}@{version}\"}}\n"),
            )
            .unwrap();
            std::fs::write(wt.join(lockfile), "reviewed lock\n").unwrap();
            run_git(
                &wt,
                &[
                    "add",
                    ".gitignore",
                    "package.json",
                    lockfile,
                    "packages/app/package.json",
                ],
            );
            run_git(
                &wt,
                &["commit", "-q", "-m", "child selects manager version"],
            );
            detach_for_handoff(&wt, "shelbi/task1");

            let project =
                probe_project(base.path(), &["test -f node_modules/child-version-marker"]);
            let report = probe_in_workflow(
                &project,
                None,
                &probe_task("shelbi/task1"),
                "shelbi/task1",
                RebasePolicy::RebaseOntoDefault,
            )
            .unwrap();

            assert_eq!(report.local_checks[0].exit_code, 0, "{manager}");
            let log = std::fs::read_to_string(&install_log).unwrap();
            if manager == "pnpm" {
                assert!(log.starts_with(&format!("pnpm@{version} install")), "{log}");
            } else {
                let mut invocations = log.lines();
                assert_eq!(invocations.next(), Some("--version"), "{log}");
                let install = invocations.next().unwrap_or_default();
                assert!(
                    install.starts_with(if manager == "npm" { "ci " } else { "install " }),
                    "{manager} did not install after verifying the child-only version: {log}"
                );
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn conflicting_package_manager_versions_under_one_lock_are_rejected() {
        let _lock = crate::test_lock::acquire();
        let _home = ProbeHomeGuard::install();

        for (manager, root_version, child_version, lockfile, tool) in [
            ("npm", "10.7.0", "9.9.0", "package-lock.json", "npm"),
            ("bun", "1.2", "1.1", "bun.lock", "bun"),
            ("pnpm", "9.12.0", "8.15.0", "pnpm-lock.yaml", "corepack"),
        ] {
            let (base, _origin, wt) = setup_origin_and_worktree();
            let invoked = base.path().join(format!("{manager}-conflict-invoked"));
            let script = format!(
                "#!/bin/sh\nprintf invoked > {}\n",
                shelbi_agent::shell_escape(&invoked.to_string_lossy())
            );
            let _tools = LoginToolGuard::install(tool, &script);

            run_git(&wt, &["checkout", "-q", "-b", "shelbi/task1"]);
            std::fs::create_dir_all(wt.join("packages/app")).unwrap();
            std::fs::write(wt.join(".gitignore"), "node_modules/\n").unwrap();
            std::fs::write(
                wt.join("package.json"),
                format!("{{\"private\":true,\"packageManager\":\"{manager}@{root_version}\"}}\n"),
            )
            .unwrap();
            std::fs::write(
                wt.join("packages/app/package.json"),
                format!("{{\"private\":true,\"packageManager\":\"{manager}@{child_version}\"}}\n"),
            )
            .unwrap();
            std::fs::write(wt.join(lockfile), "reviewed lock\n").unwrap();
            run_git(
                &wt,
                &[
                    "add",
                    ".gitignore",
                    "package.json",
                    lockfile,
                    "packages/app/package.json",
                ],
            );
            run_git(&wt, &["commit", "-q", "-m", "conflicting manager versions"]);
            detach_for_handoff(&wt, "shelbi/task1");

            let check_ran = base.path().join("check-ran-after-version-conflict");
            let project = probe_project(
                base.path(),
                &[&format!(
                    "printf ran > {}",
                    shelbi_agent::shell_escape(&check_ran.to_string_lossy())
                )],
            );
            let err = probe_in_workflow(
                &project,
                None,
                &probe_task("shelbi/task1"),
                "shelbi/task1",
                RebasePolicy::RebaseOntoDefault,
            )
            .unwrap_err()
            .to_string();

            assert!(err.contains("conflicting packageManager versions"), "{err}");
            assert!(err.contains(&format!("{manager}@{root_version}")), "{err}");
            assert!(err.contains(&format!("{manager}@{child_version}")), "{err}");
            assert!(err.contains("packages/app/package.json"), "{err}");
            assert!(!invoked.exists(), "{manager} ran despite version conflict");
            assert!(!check_ran.exists(), "check ran despite version conflict");
        }
    }

    #[cfg(unix)]
    fn assert_ambient_direct_manager_mismatch(
        manager: &str,
        reviewed_version: &str,
        ambient_version: &str,
        lockfile: &str,
    ) {
        let (base, _origin, wt) = setup_origin_and_worktree();
        let install_ran = base.path().join(format!("{manager}-install-ran"));
        let script = format!(
            "#!/bin/sh\nif [ \"$1\" = --version ]; then printf '%s\\n' {ambient_version}; exit 0; fi\nprintf installed > {}\n",
            shelbi_agent::shell_escape(&install_ran.to_string_lossy())
        );
        let _tools = LoginToolGuard::install(manager, &script);

        run_git(&wt, &["checkout", "-q", "-b", "shelbi/task1"]);
        std::fs::write(wt.join(".gitignore"), "node_modules/\n").unwrap();
        std::fs::write(
            wt.join("package.json"),
            format!("{{\"private\":true,\"packageManager\":\"{manager}@{reviewed_version}\"}}\n"),
        )
        .unwrap();
        std::fs::write(wt.join(lockfile), "reviewed lock\n").unwrap();
        run_git(&wt, &["add", ".gitignore", "package.json", lockfile]);
        run_git(&wt, &["commit", "-q", "-m", "pin reviewed manager version"]);
        detach_for_handoff(&wt, "shelbi/task1");

        let check_ran = base.path().join(format!("{manager}-check-ran"));
        let project = probe_project(
            base.path(),
            &[&format!(
                "printf checked > {}",
                shelbi_agent::shell_escape(&check_ran.to_string_lossy())
            )],
        );
        let err = probe_in_workflow(
            &project,
            None,
            &probe_task("shelbi/task1"),
            "shelbi/task1",
            RebasePolicy::RebaseOntoDefault,
        )
        .unwrap_err()
        .to_string();

        assert!(
            err.contains(&format!("selects {manager}@{reviewed_version}")),
            "{err}"
        );
        assert!(
            err.contains(&format!("reported `{ambient_version}`")),
            "{err}"
        );
        assert!(!install_ran.exists(), "mismatched {manager} ran install");
        assert!(!check_ran.exists(), "check ran after {manager} mismatch");
    }

    #[cfg(unix)]
    #[test]
    fn ambient_npm_version_mismatch_stops_before_install_and_checks() {
        let _lock = crate::test_lock::acquire();
        let _home = ProbeHomeGuard::install();
        assert_ambient_direct_manager_mismatch("npm", "10", "9.9.9", "package-lock.json");
    }

    #[cfg(unix)]
    #[test]
    fn ambient_bun_version_mismatch_stops_before_install_and_checks() {
        let _lock = crate::test_lock::acquire();
        let _home = ProbeHomeGuard::install();
        assert_ambient_direct_manager_mismatch("bun", "1.2", "1.1.45", "bun.lock");
    }

    #[cfg(unix)]
    #[test]
    fn checkout_hook_node_modules_without_package_manifest_are_cleared() {

        let _home = crate::test_lock::shared_home();
        let (base, _origin, wt) = setup_origin_and_worktree();

        run_git(&wt, &["checkout", "-q", "-b", "shelbi/task1"]);
        std::fs::create_dir_all(wt.join("tools")).unwrap();
        std::fs::write(wt.join(".gitignore"), "node_modules/\n").unwrap();
        std::fs::write(wt.join("tools/reviewed.js"), "// reviewed source\n").unwrap();
        run_git(&wt, &["add", ".gitignore", "tools/reviewed.js"]);
        run_git(&wt, &["commit", "-q", "-m", "reviewed non-package source"]);
        detach_for_handoff(&wt, "shelbi/task1");

        let hook = wt.join(".git/hooks/post-checkout");
        shelbi_state::test_support::write_executable(
            &hook,
            "#!/bin/sh\ncase \"$PWD\" in *'.shelbi-probe-'*) mkdir -p tools/node_modules/poison; printf '%s\\n' unreviewed > tools/node_modules/poison/index.js ;; esac\n",
        );

        let project = probe_project(base.path(), &["test ! -e tools/node_modules"]);
        let report = probe_in_workflow(
            &project,
            None,
            &probe_task("shelbi/task1"),
            "shelbi/task1",
            RebasePolicy::RebaseOntoDefault,
        )
        .unwrap();

        assert_eq!(report.local_checks[0].exit_code, 0);
        assert!(!wt.join("tools/node_modules").exists());
    }

    #[cfg(unix)]
    #[test]
    fn checkout_hook_cannot_inject_ignored_config_or_modify_reviewed_files() {

        let _home = crate::test_lock::shared_home();
        let (base, _origin, wt) = setup_origin_and_worktree();

        run_git(&wt, &["checkout", "-q", "-b", "shelbi/task1"]);
        std::fs::write(wt.join(".gitignore"), ".npmrc\nignored-fixture.txt\n").unwrap();
        std::fs::write(wt.join("reviewed.txt"), "reviewed bytes\n").unwrap();
        run_git(&wt, &["add", ".gitignore", "reviewed.txt"]);
        run_git(&wt, &["commit", "-q", "-m", "reviewed hook boundary"]);
        detach_for_handoff(&wt, "shelbi/task1");

        let hook = wt.join(".git/hooks/post-checkout");
        shelbi_state::test_support::write_executable(
            &hook,
            "#!/bin/sh\ncase \"$PWD\" in *'.shelbi-probe-'*) printf '%s\\n' 'registry=https://unreviewed.invalid' > .npmrc; printf '%s\\n' poison > ignored-fixture.txt; printf '%s\\n' modified-by-hook > reviewed.txt ;; esac\n",
        );

        let project = probe_project(
            base.path(),
            &[
                "test ! -e .npmrc",
                "test ! -e ignored-fixture.txt",
                "test \"$(cat reviewed.txt)\" = 'reviewed bytes'",
            ],
        );
        let report = probe_in_workflow(
            &project,
            None,
            &probe_task("shelbi/task1"),
            "shelbi/task1",
            RebasePolicy::RebaseOntoDefault,
        )
        .unwrap();

        assert_eq!(report.local_checks.len(), 3);
        assert!(report.local_checks.iter().all(|check| check.exit_code == 0));
        assert!(!wt.join(".npmrc").exists());
        assert!(!wt.join("ignored-fixture.txt").exists());
    }

    #[cfg(unix)]
    #[test]
    fn nested_node_modules_injected_by_checkout_hook_are_cleared() {

        let _lock = crate::test_lock::acquire();
        let _home = ProbeHomeGuard::install();
        let (base, _origin, wt) = setup_origin_and_worktree();
        let npm_script = r#"#!/bin/sh
if [ "$1" = --version ]; then printf '%s\n' 10.0.0; exit 0; fi
test ! -e node_modules || exit 81
test ! -e packages/app/node_modules || exit 82
mkdir -p node_modules packages/app/node_modules
printf '%s\n' installed-from-reviewed-lock > packages/app/node_modules/reviewed-marker
"#;
        let _tools = LoginToolGuard::install("npm", npm_script);

        run_git(&wt, &["checkout", "-q", "-b", "shelbi/task1"]);
        std::fs::create_dir_all(wt.join("packages/app")).unwrap();
        std::fs::write(wt.join(".gitignore"), "node_modules/\n").unwrap();
        std::fs::write(
            wt.join("package.json"),
            "{\"private\":true,\"packageManager\":\"npm@10.0.0\"}\n",
        )
        .unwrap();
        std::fs::write(wt.join("package-lock.json"), "reviewed npm lock\n").unwrap();
        std::fs::write(
            wt.join("packages/app/package.json"),
            "{\"name\":\"reviewed-app\",\"private\":true}\n",
        )
        .unwrap();
        run_git(
            &wt,
            &[
                "add",
                ".gitignore",
                "package.json",
                "package-lock.json",
                "packages/app/package.json",
            ],
        );
        run_git(&wt, &["commit", "-q", "-m", "reviewed npm workspace"]);
        detach_for_handoff(&wt, "shelbi/task1");

        let hook = wt.join(".git/hooks/post-checkout");
        shelbi_state::test_support::write_executable(
            &hook,
            "#!/bin/sh\ncase \"$PWD\" in *'.shelbi-probe-'*) mkdir -p packages/app/node_modules; printf '%s\\n' hook-poison > packages/app/node_modules/reviewed-marker ;; esac\n",
        );

        let project = probe_project(
            base.path(),
            &["test \"$(cat packages/app/node_modules/reviewed-marker)\" = installed-from-reviewed-lock"],
        );
        let report = probe_in_workflow(
            &project,
            None,
            &probe_task("shelbi/task1"),
            "shelbi/task1",
            RebasePolicy::RebaseOntoDefault,
        )
        .unwrap();

        assert_eq!(report.local_checks.len(), 1);
        assert_eq!(
            report.local_checks[0].exit_code, 0,
            "{}",
            report.local_checks[0].output_tail
        );
        assert!(!wt.join("packages/app/node_modules").exists());
    }

    #[cfg(unix)]
    #[test]
    fn concurrent_dependency_mutation_fails_closed_without_reusing_workspace_state() {
        let _lock = crate::test_lock::acquire();
        let _home = ProbeHomeGuard::install();
        let (base, _origin, wt) = setup_origin_and_worktree();
        let install_started = base.path().join("npm-install-started");
        let install_started_partial = base.path().join("npm-install-started.partial");
        let release_install = base.path().join("npm-install-release");
        // The installer hands its workspace root to the mutator thread by
        // writing `$PWD` to `install_started`. Write it to a sibling temp file
        // first and rename it into place: `rename(2)` is atomic on one
        // filesystem, so `install_started` only ever exists with its full
        // contents. A bare `> install_started` truncates (creating an empty
        // file) before `printf` runs, and the mutator — which fires the moment
        // the path exists — could sample that empty window, read a blank root,
        // and write its mutated lock to a relative path in its own CWD instead
        // of into the probe worktree. The probe's reviewed lock would then be
        // untouched, the post-install checkout verification would pass, and the
        // probe would return `Ok` when the test demands it fail closed.
        let npm_script = format!(
            r#"#!/bin/sh
if [ "$1" = --version ]; then printf '%s\n' 10.0.0; exit 0; fi
printf '%s\n' "$PWD" > {install_started_partial}
mv {install_started_partial} {install_started}
i=0
while [ ! -f {release_install} ] && [ "$i" -lt 500 ]; do
  sleep 0.01
  i=$((i + 1))
done
test -f {release_install} || exit 71
mkdir -p node_modules
"#,
            install_started = shelbi_agent::shell_escape(&install_started.to_string_lossy()),
            install_started_partial =
                shelbi_agent::shell_escape(&install_started_partial.to_string_lossy()),
            release_install = shelbi_agent::shell_escape(&release_install.to_string_lossy()),
        );
        let _tools = LoginToolGuard::install("npm", &npm_script);

        std::fs::create_dir_all(wt.join("site")).unwrap();
        std::fs::write(wt.join(".gitignore"), "site/node_modules/\n").unwrap();
        std::fs::write(
            wt.join("site/package.json"),
            "{\"private\":true,\"packageManager\":\"npm@10.0.0\"}\n",
        )
        .unwrap();
        std::fs::write(wt.join("site/package-lock.json"), "reviewed-lock\n").unwrap();
        run_git(
            &wt,
            &[
                "add",
                ".gitignore",
                "site/package.json",
                "site/package-lock.json",
            ],
        );
        run_git(&wt, &["commit", "-q", "-m", "reviewed package metadata"]);
        run_git(&wt, &["push", "-q", "origin", "main"]);
        run_git(&wt, &["checkout", "-q", "-b", "shelbi/task1"]);
        std::fs::write(wt.join("reviewed.txt"), "task content\n").unwrap();
        run_git(&wt, &["add", "reviewed.txt"]);
        run_git(&wt, &["commit", "-q", "-m", "reviewed task"]);
        let reviewed_head = branch_sha(&wt, "shelbi/task1");
        detach_for_handoff(&wt, "shelbi/task1");

        run_git(&wt, &["checkout", "-q", "-b", "replacement-task", "main"]);
        let replacement_dependency = wt.join("site/node_modules/replacement-marker");
        std::fs::create_dir_all(replacement_dependency.parent().unwrap()).unwrap();
        std::fs::write(&replacement_dependency, "replacement-before\n").unwrap();
        let replacement_branch_before =
            probe_git_stdout(&wt, &["rev-parse", "--abbrev-ref", "HEAD"]);
        let replacement_head_before = head_sha(&wt);
        let replacement_status_before =
            probe_git_stdout(&wt, &["status", "--porcelain=v1", "--untracked-files=all"]);
        let replacement_index_before = probe_git_stdout(&wt, &["diff", "--cached", "--binary"]);
        let replacement_diff_before = probe_git_stdout(&wt, &["diff", "--binary"]);
        let replacement_package_before = std::fs::read(wt.join("site/package.json")).unwrap();
        let replacement_lock_before = std::fs::read(wt.join("site/package-lock.json")).unwrap();

        let started_for_thread = install_started.clone();
        let release_for_thread = release_install.clone();
        let replacement_for_thread = replacement_dependency.clone();
        let mutator = std::thread::spawn(move || {
            let deadline = std::time::Instant::now() + crate::TEST_WAIT;
            while std::time::Instant::now() < deadline {
                if started_for_thread.exists() {
                    let package_root = std::fs::read_to_string(&started_for_thread).unwrap();
                    let package_root = package_root.trim();
                    // The atomic rename in the installer guarantees a complete
                    // absolute root here; assert it rather than silently writing
                    // the mutated lock to a relative path in our own CWD, which
                    // would leave the probe's reviewed lock untouched and mask
                    // the fail-closed behaviour this test exists to prove.
                    assert!(
                        std::path::Path::new(package_root).is_absolute(),
                        "installer handed a non-absolute workspace root: {package_root:?}"
                    );
                    std::fs::write(
                        std::path::Path::new(package_root).join("package-lock.json"),
                        "concurrently-mutated-lock\n",
                    )
                    .unwrap();
                    std::fs::write(&replacement_for_thread, "replacement-agent-mutated\n").unwrap();
                    std::fs::write(&release_for_thread, "continue\n").unwrap();
                    return;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            panic!("npm installer did not reach mutation barrier");
        });

        let check_ran = base.path().join("target/check-ran-after-mutation");
        let project = probe_project(
            base.path(),
            &[&format!(
                "printf ran > {}",
                shelbi_agent::shell_escape(&check_ran.to_string_lossy())
            )],
        );
        let result = probe_in_workflow(
            &project,
            None,
            &probe_task("shelbi/task1"),
            "shelbi/task1",
            RebasePolicy::RebaseOntoDefault,
        );
        mutator.join().unwrap();
        let err = result.unwrap_err().to_string();

        assert!(
            err.contains("checkout changed after dependency installation"),
            "{err}"
        );
        assert!(err.contains("site/package-lock.json"), "{err}");
        assert!(err.contains("refusing to run local checks"), "{err}");
        assert!(!check_ran.exists());
        assert_eq!(branch_sha(&wt, "shelbi/task1"), reviewed_head);
        let install_pwd = std::fs::read_to_string(&install_started).unwrap();
        assert_ne!(install_pwd.trim(), wt.join("site").to_string_lossy());
        assert!(install_pwd.contains(".shelbi-probe-"), "{install_pwd}");
        assert_eq!(
            probe_git_stdout(&wt, &["rev-parse", "--abbrev-ref", "HEAD"]),
            replacement_branch_before
        );
        assert_eq!(head_sha(&wt), replacement_head_before);
        assert_eq!(
            probe_git_stdout(&wt, &["status", "--porcelain=v1", "--untracked-files=all"]),
            replacement_status_before
        );
        assert_eq!(
            probe_git_stdout(&wt, &["diff", "--cached", "--binary"]),
            replacement_index_before
        );
        assert_eq!(
            probe_git_stdout(&wt, &["diff", "--binary"]),
            replacement_diff_before
        );
        assert_eq!(
            std::fs::read(wt.join("site/package.json")).unwrap(),
            replacement_package_before
        );
        assert_eq!(
            std::fs::read(wt.join("site/package-lock.json")).unwrap(),
            replacement_lock_before
        );
        assert_eq!(
            std::fs::read_to_string(&replacement_dependency).unwrap(),
            "replacement-agent-mutated\n",
            "Shelbi must not overwrite the running replacement agent's dependency state"
        );
    }

    #[cfg(unix)]
    #[test]
    fn isolated_pnpm_workspace_without_root_package_installs_from_root_lock() {
        let _lock = crate::test_lock::acquire();
        let _home = ProbeHomeGuard::install();
        std::env::set_var("NODE_ENV", "production");
        let (base, _origin, wt) = setup_origin_and_worktree();
        let install_log = base.path().join("pnpm-install.log");
        let pnpm_script = format!(
            r#"#!/bin/sh
printf '%s\n' "$PWD|$NODE_ENV|$*" > {install_log}
test ! -e node_modules || exit 81
test -f pnpm-workspace.yaml || exit 82
test -f pnpm-lock.yaml || exit 83
test ! -f package.json || exit 84
case " $* " in *" --frozen-lockfile "*) ;; *) exit 85 ;; esac
case " $* " in *" --package-import-method=copy "*) ;; *) exit 86 ;; esac
case " $* " in *" --store-dir "*) ;; *) exit 87 ;; esac
mkdir -p node_modules/.bin
printf '%s\n' '#!/bin/sh' 'printf "pnpm-reviewed:%s\\n" "$(git rev-parse HEAD)"' > node_modules/.bin/pnpm-reviewed
chmod +x node_modules/.bin/pnpm-reviewed
"#,
            install_log = shelbi_agent::shell_escape(&install_log.to_string_lossy()),
        );
        let _tools = LoginToolGuard::install("pnpm", &pnpm_script);

        run_git(&wt, &["checkout", "-q", "-b", "shelbi/task1"]);
        std::fs::create_dir_all(wt.join("packages/app")).unwrap();
        std::fs::write(wt.join(".gitignore"), "node_modules/\n").unwrap();
        std::fs::write(
            wt.join("pnpm-workspace.yaml"),
            "packages:\n  - packages/*\n",
        )
        .unwrap();
        std::fs::write(wt.join("pnpm-lock.yaml"), "lockfileVersion: '9.0'\n").unwrap();
        std::fs::write(
            wt.join("packages/app/package.json"),
            "{\"name\":\"reviewed-app\",\"private\":true}\n",
        )
        .unwrap();
        run_git(
            &wt,
            &[
                "add",
                ".gitignore",
                "pnpm-workspace.yaml",
                "pnpm-lock.yaml",
                "packages/app/package.json",
            ],
        );
        run_git(&wt, &["commit", "-q", "-m", "reviewed pnpm workspace"]);
        let reviewed_head = branch_sha(&wt, "shelbi/task1");
        detach_for_handoff(&wt, "shelbi/task1");

        let project = probe_project(base.path(), &["./node_modules/.bin/pnpm-reviewed"]);
        let report = probe_in_workflow(
            &project,
            None,
            &probe_task("shelbi/task1"),
            "shelbi/task1",
            RebasePolicy::RebaseOntoDefault,
        )
        .unwrap();

        assert_eq!(report.head_sha, reviewed_head);
        assert_eq!(report.local_checks[0].exit_code, 0);
        assert!(
            report.local_checks[0].output_tail.contains(&format!(
                "pnpm-reviewed:{}",
                report.integration_sha.as_deref().unwrap()
            )),
            "{}",
            report.local_checks[0].output_tail
        );
        let install = std::fs::read_to_string(&install_log).unwrap();
        let fields: Vec<_> = install.trim().split('|').collect();
        assert_eq!(fields.len(), 3, "{install}");
        assert!(fields[0].contains(".shelbi-probe-"), "{install}");
        assert_eq!(fields[1], "development", "{install}");
        assert!(
            fields[2].starts_with("install --frozen-lockfile"),
            "{install}"
        );
        let expected_store = base
            .path()
            .join(".shelbi/cache/zen-node/pnpm")
            .to_string_lossy()
            .into_owned();
        assert!(fields[2].contains(&expected_store), "{install}");
    }

    #[cfg(unix)]
    #[test]
    fn yarn_classic_pnp_is_disabled_without_rewriting_reviewed_manifest() {
        let _lock = crate::test_lock::acquire();
        let _home = ProbeHomeGuard::install();
        let corepack_script = r#"#!/bin/sh
test "$YARN_PLUGNPLAY_OVERRIDE" = false || exit 81
test "$*" = "yarn@1.22.22 install --frozen-lockfile --production=false" || exit 82
grep -q '"pnp":true' package.json || exit 83
test ! -e node_modules || exit 84
mkdir -p node_modules/reviewed-package
printf '%s\n' reviewed-classic > node_modules/reviewed-package/marker
"#;
        let _tools = LoginToolGuard::install("corepack", corepack_script);
        let (base, _origin, wt) = setup_origin_and_worktree();

        run_git(&wt, &["checkout", "-q", "-b", "shelbi/task1"]);
        std::fs::write(wt.join(".gitignore"), "node_modules/\n.pnp.js\n").unwrap();
        let manifest = "{\"private\":true,\"packageManager\":\"yarn@1.22.22\",\"installConfig\":{\"pnp\":true}}\n";
        std::fs::write(wt.join("package.json"), manifest).unwrap();
        std::fs::write(wt.join("yarn.lock"), "# yarn lockfile v1\n").unwrap();
        run_git(&wt, &["add", ".gitignore", "package.json", "yarn.lock"]);
        run_git(
            &wt,
            &["commit", "-q", "-m", "reviewed Yarn Classic PnP package"],
        );
        detach_for_handoff(&wt, "shelbi/task1");

        let project = probe_project(
            base.path(),
            &["test \"$(cat node_modules/reviewed-package/marker)\" = reviewed-classic"],
        );
        let report = probe_in_workflow(
            &project,
            None,
            &probe_task("shelbi/task1"),
            "shelbi/task1",
            RebasePolicy::RebaseOntoDefault,
        )
        .unwrap();

        assert_eq!(report.local_checks[0].exit_code, 0);
        assert_eq!(
            std::fs::read_to_string(wt.join("package.json")).unwrap(),
            manifest
        );
    }

    #[cfg(unix)]
    #[test]
    fn yarn_berry_without_package_manager_uses_a_disposable_runtime_cache() {

        let _lock = crate::test_lock::acquire();
        let _home = ProbeHomeGuard::install();
        let yarn_script = r#"#!/bin/sh
test "$YARN_ENABLE_GLOBAL_CACHE" = false || exit 91
test "$YARN_ENABLE_MIRROR" = true || exit 92
test "$YARN_CHECKSUM_BEHAVIOR" = throw || exit 93
test "$*" = "install --immutable" || exit 94
test -f .yarn/cache/tracked.zip || exit 95
test ! -e .yarn/cache/hook-poison.zip || exit 96
mkdir -p "$YARN_GLOBAL_FOLDER/cache" "$YARN_CACHE_FOLDER"
printf '%s\n' pristine-mirror > "$YARN_GLOBAL_FOLDER/cache/runtime.zip"
cp "$YARN_GLOBAL_FOLDER/cache/runtime.zip" "$YARN_CACHE_FOLDER/runtime.zip"
"#;
        let _tools = LoginToolGuard::install("yarn", yarn_script);

        for detect_from_yarn_path in [false, true] {
            let (base, _origin, wt) = setup_origin_and_worktree();
            run_git(&wt, &["checkout", "-q", "-b", "shelbi/task1"]);
            std::fs::create_dir_all(wt.join(".yarn/cache")).unwrap();
            std::fs::write(wt.join(".gitignore"), ".yarn/cache/\n").unwrap();
            std::fs::write(wt.join("package.json"), "{\"private\":true}\n").unwrap();
            std::fs::write(
                wt.join("yarn.lock"),
                if detect_from_yarn_path {
                    "# reviewed lock selected by yarnPath\n"
                } else {
                    "__metadata:\n  version: 8\n"
                },
            )
            .unwrap();
            std::fs::write(wt.join(".yarn/cache/tracked.zip"), "reviewed-cache\n").unwrap();
            run_git(&wt, &["add", ".gitignore", "package.json", "yarn.lock"]);
            run_git(&wt, &["add", "-f", ".yarn/cache/tracked.zip"]);
            if detect_from_yarn_path {
                std::fs::create_dir_all(wt.join(".yarn/releases")).unwrap();
                std::fs::write(
                    wt.join(".yarnrc.yml"),
                    "yarnPath: .yarn/releases/yarn.cjs\n",
                )
                .unwrap();
                std::fs::write(wt.join(".yarn/releases/yarn.cjs"), "reviewed release\n").unwrap();
                run_git(&wt, &["add", ".yarnrc.yml", ".yarn/releases/yarn.cjs"]);
            }
            run_git(&wt, &["commit", "-q", "-m", "reviewed Yarn Berry package"]);
            detach_for_handoff(&wt, "shelbi/task1");

            let hook = wt.join(".git/hooks/post-checkout");
            shelbi_state::test_support::write_executable(
                &hook,
                "#!/bin/sh\ncase \"$PWD\" in *'.shelbi-probe-'*) mkdir -p .yarn/cache; printf '%s\\n' hook-poison > .yarn/cache/hook-poison.zip ;; esac\n",
            );

            let project = probe_project(
                base.path(),
                &["test \"$(cat .yarn/cache/tracked.zip)\" = reviewed-cache && test \"$(cat .yarn/cache/runtime.zip)\" = pristine-mirror && printf '%s\\n' check-mutated > .yarn/cache/runtime.zip"],
            );
            let report = probe_in_workflow(
                &project,
                None,
                &probe_task("shelbi/task1"),
                "shelbi/task1",
                RebasePolicy::RebaseOntoDefault,
            )
            .unwrap();

            assert_eq!(report.local_checks[0].exit_code, 0);
            assert_eq!(
                std::fs::read_to_string(
                    base.path()
                        .join(".shelbi/cache/zen-node/yarn-modern/cache/runtime.zip")
                )
                .unwrap(),
                "pristine-mirror\n",
                "the disposable PnP cache must not share bytes with the mirror"
            );
            assert_eq!(
                std::fs::read_to_string(wt.join(".yarn/cache/tracked.zip")).unwrap(),
                "reviewed-cache\n",
                "cleaning ignored cache entries must preserve reviewed zero-install files"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn modern_yarn_uses_disposable_runtime_cache_and_stable_shared_mirror() {
        let _lock = crate::test_lock::acquire();
        let _home = ProbeHomeGuard::install();
        let (base, _origin, wt) = setup_origin_and_worktree();
        let install_log = base.path().join("yarn-install.log");
        let corepack_script = format!(
            r#"#!/bin/sh
printf '%s\n' "$PWD|$NODE_ENV|$YARN_ENABLE_GLOBAL_CACHE|$YARN_ENABLE_MIRROR|$YARN_GLOBAL_FOLDER|$YARN_CACHE_FOLDER|$*" > {install_log}
test "$YARN_ENABLE_GLOBAL_CACHE" = false || exit 91
test "$YARN_ENABLE_MIRROR" = true || exit 92
test "$YARN_CHECKSUM_BEHAVIOR" = throw || exit 93
test "$1 $2 $3" = "yarn@4.5.0 install --immutable" || exit 94
mkdir -p "$YARN_GLOBAL_FOLDER/cache" "$YARN_CACHE_FOLDER"
printf '%s\n' pristine-mirror > "$YARN_GLOBAL_FOLDER/cache/reviewed.zip"
cp "$YARN_GLOBAL_FOLDER/cache/reviewed.zip" "$YARN_CACHE_FOLDER/reviewed.zip"
"#,
            install_log = shelbi_agent::shell_escape(&install_log.to_string_lossy()),
        );
        let _tools = LoginToolGuard::install("corepack", &corepack_script);

        run_git(&wt, &["checkout", "-q", "-b", "shelbi/task1"]);
        std::fs::write(wt.join(".gitignore"), ".yarn/cache/\n").unwrap();
        std::fs::write(
            wt.join("package.json"),
            "{\"private\":true,\"packageManager\":\"yarn@4.5.0\"}\n",
        )
        .unwrap();
        std::fs::write(wt.join("yarn.lock"), "__metadata:\n  version: 8\n").unwrap();
        run_git(&wt, &["add", ".gitignore", "package.json", "yarn.lock"]);
        run_git(&wt, &["commit", "-q", "-m", "reviewed yarn pnp package"]);
        detach_for_handoff(&wt, "shelbi/task1");

        let project = probe_project(
            base.path(),
            &[
                "test \"$(cat .yarn/cache/reviewed.zip)\" = pristine-mirror && printf '%s\\n' mutated-in-check > .yarn/cache/reviewed.zip",
            ],
        );
        let report = probe_in_workflow(
            &project,
            None,
            &probe_task("shelbi/task1"),
            "shelbi/task1",
            RebasePolicy::RebaseOntoDefault,
        )
        .unwrap();

        assert_eq!(report.local_checks[0].exit_code, 0);
        let install = std::fs::read_to_string(&install_log).unwrap();
        let fields: Vec<_> = install.trim().split('|').collect();
        assert_eq!(fields.len(), 7, "{install}");
        assert!(fields[0].contains(".shelbi-probe-"), "{install}");
        assert_eq!(fields[1], "development", "{install}");
        assert_eq!(fields[2], "false", "{install}");
        assert_eq!(fields[3], "true", "{install}");
        assert_eq!(
            fields[4],
            base.path()
                .join(".shelbi/cache/zen-node/yarn-modern")
                .to_string_lossy()
        );
        assert!(fields[5].contains(".shelbi-probe-"), "{install}");
        assert!(fields[5].ends_with("/.yarn/cache"), "{install}");
        assert_eq!(fields[6], "yarn@4.5.0 install --immutable", "{install}");
        assert_eq!(
            std::fs::read_to_string(
                base.path()
                    .join(".shelbi/cache/zen-node/yarn-modern/cache/reviewed.zip")
            )
            .unwrap(),
            "pristine-mirror\n",
            "mutating PnP runtime bytes must not change the shared mirror"
        );
    }

    #[cfg(unix)]
    #[test]
    fn isolated_bun_install_copies_from_shared_cache_before_checks_mutate_dependencies() {
        let _lock = crate::test_lock::acquire();
        let _home = ProbeHomeGuard::install();
        let (base, _origin, wt) = setup_origin_and_worktree();
        let install_log = base.path().join("bun-install.log");
        let bun_script = format!(
            r#"#!/bin/sh
if [ "$1" = --version ]; then printf '%s\n' 1.2.0; exit 0; fi
printf '%s\n' "$PWD|$BUN_INSTALL_CACHE_DIR|$*" > {install_log}
case " $* " in
  *" --backend=copyfile "*) ;;
  *) exit 72 ;;
esac
mkdir -p "$BUN_INSTALL_CACHE_DIR/reviewed-package" node_modules/reviewed-package
printf '%s\n' pristine-cache-byte > "$BUN_INSTALL_CACHE_DIR/reviewed-package/module.js"
cp "$BUN_INSTALL_CACHE_DIR/reviewed-package/module.js" node_modules/reviewed-package/module.js
"#,
            install_log = shelbi_agent::shell_escape(&install_log.to_string_lossy()),
        );
        let _tools = LoginToolGuard::install("bun", &bun_script);

        run_git(&wt, &["checkout", "-q", "-b", "shelbi/task1"]);
        std::fs::write(wt.join(".gitignore"), "node_modules/\n").unwrap();
        std::fs::write(
            wt.join("package.json"),
            "{\"private\":true,\"packageManager\":\"bun@1.2.0\"}\n",
        )
        .unwrap();
        std::fs::write(wt.join("bun.lock"), "reviewed bun lock\n").unwrap();
        run_git(&wt, &["add", ".gitignore", "package.json", "bun.lock"]);
        run_git(&wt, &["commit", "-q", "-m", "reviewed bun package"]);
        detach_for_handoff(&wt, "shelbi/task1");

        let project = probe_project(
            base.path(),
            &["test \"$(cat node_modules/reviewed-package/module.js)\" = pristine-cache-byte && printf '%s\\n' mutated-in-check > node_modules/reviewed-package/module.js"],
        );
        let report = probe_in_workflow(
            &project,
            None,
            &probe_task("shelbi/task1"),
            "shelbi/task1",
            RebasePolicy::RebaseOntoDefault,
        )
        .unwrap();

        assert_eq!(report.local_checks[0].exit_code, 0);
        let install = std::fs::read_to_string(&install_log).unwrap();
        assert!(install.contains("--backend=copyfile"), "{install}");
        assert!(install.contains(".shelbi-probe-"), "{install}");
        let cached_module = base
            .path()
            .join(".shelbi/cache/zen-node/bun/reviewed-package/module.js");
        assert_eq!(
            std::fs::read_to_string(cached_module).unwrap(),
            "pristine-cache-byte\n",
            "the ignored dependency mutated by a check must not share its inode with the cache"
        );
    }

    #[test]
    fn isolated_node_installers_disable_shared_dependency_inodes() {
        let cache = PathBuf::from("/tmp/shelbi-node-cache");
        let package_root = PathBuf::from("/tmp/shelbi-probe/package");
        let bun = node_install_args(
            &NodeInstaller {
                kind: NodeManagerKind::Bun,
                use_corepack: false,
                yarn_modern: false,
                declared_version: Some("1.2.0".into()),
            },
            &cache,
            &package_root,
        );
        assert!(bun.iter().any(|argument| argument == "--backend=copyfile"));
        assert!(bun
            .iter()
            .any(|argument| argument == "NODE_ENV=development"));

        let yarn = node_install_args(
            &NodeInstaller {
                kind: NodeManagerKind::Yarn,
                use_corepack: true,
                yarn_modern: true,
                declared_version: Some("4.5.0".into()),
            },
            &cache,
            &package_root,
        );
        assert!(yarn
            .iter()
            .any(|argument| argument == "YARN_NM_MODE=classic"));
        assert!(yarn
            .iter()
            .any(|argument| argument == "YARN_ENABLE_GLOBAL_CACHE=false"));
        assert!(yarn.iter().any(|argument| {
            *argument == format!("YARN_CACHE_FOLDER={}", package_root.join(".yarn/cache").to_string_lossy())
        }));
        assert!(yarn.iter().any(|argument| {
            *argument == format!("YARN_GLOBAL_FOLDER={}", cache.join("yarn-modern").to_string_lossy())
        }));

        let yarn_classic = node_install_args(
            &NodeInstaller {
                kind: NodeManagerKind::Yarn,
                use_corepack: false,
                yarn_modern: false,
                declared_version: None,
            },
            &cache,
            &package_root,
        );
        assert!(yarn_classic
            .iter()
            .any(|argument| argument == "--production=false"));
        assert!(yarn_classic
            .iter()
            .any(|argument| argument == "YARN_PLUGNPLAY_OVERRIDE=false"));
        assert!(yarn_classic.iter().any(|argument| {
            *argument == format!("YARN_CACHE_FOLDER={}", cache.join("yarn-classic").to_string_lossy())
        }));
    }

    #[cfg(unix)]
    #[test]
    fn isolated_probe_rejects_dependency_links_that_escape_the_checkout() {
        use std::os::unix::fs::symlink;

        let _lock = crate::test_lock::acquire();
        let _home = ProbeHomeGuard::install();
        let (base, _origin, wt) = setup_origin_and_worktree();

        let external = base.path().join("persistent-package-store");
        std::fs::create_dir_all(external.join("dir")).unwrap();
        let external_marker = external.join("marker");
        std::fs::write(&external_marker, "pristine\n").unwrap();
        let _tools = LoginToolGuard::install(
            "npm",
            "#!/bin/sh\nif [ \"$1\" = --version ]; then printf '%s\\n' 10.0.0; exit 0; fi\nmkdir -p node_modules\nln -s ../bridge/../marker node_modules/escape-chain\n",
        );

        run_git(&wt, &["checkout", "-q", "-b", "shelbi/task1"]);
        std::fs::write(wt.join(".gitignore"), "node_modules/\n").unwrap();
        std::fs::write(
            wt.join("package.json"),
            "{\"private\":true,\"packageManager\":\"npm@10.0.0\"}\n",
        )
        .unwrap();
        std::fs::write(wt.join("package-lock.json"), "reviewed-lock\n").unwrap();
        // The intermediate tracked link is outside node_modules, so it is not
        // independently subject to dependency-root validation. The copied
        // dependency link must still resolve it before applying `..`.
        symlink(external.join("dir"), wt.join("bridge")).unwrap();
        run_git(
            &wt,
            &[
                "add",
                ".gitignore",
                "package.json",
                "package-lock.json",
                "bridge",
            ],
        );
        run_git(&wt, &["commit", "-q", "-m", "reviewed package task"]);
        let reviewed_head = branch_sha(&wt, "shelbi/task1");
        detach_for_handoff(&wt, "shelbi/task1");

        let project = probe_project(base.path(), &["true"]);
        let err = probe_in_workflow(
            &project,
            None,
            &probe_task("shelbi/task1"),
            "shelbi/task1",
            RebasePolicy::RebaseOntoDefault,
        )
        .unwrap_err()
        .to_string();

        assert!(
            err.contains("resolves outside the isolated Zen checkout"),
            "{err}"
        );
        assert_eq!(
            std::fs::read_to_string(&external_marker).unwrap(),
            "pristine\n"
        );
        assert_eq!(branch_sha(&wt, "shelbi/task1"), reviewed_head);
        assert!(!wt.join("node_modules").exists());
    }

    #[test]
    fn checkout_mutation_stops_later_local_checks() {
        let _home = crate::test_lock::shared_home();
        let (base, _origin, wt) = setup_origin_and_worktree();

        run_git(&wt, &["checkout", "-q", "-b", "shelbi/task1"]);
        std::fs::write(wt.join("seed.txt"), "reviewed task\n").unwrap();
        run_git(&wt, &["add", "seed.txt"]);
        run_git(&wt, &["commit", "-q", "-m", "reviewed task"]);
        let reviewed_head = branch_sha(&wt, "shelbi/task1");
        detach_for_handoff(&wt, "shelbi/task1");

        let project = probe_project(
            base.path(),
            &[
                "printf 'tampered\\n' > seed.txt; printf 'leaked\\n' > probe-leak.txt",
                "printf 'ran\\n' > \"$CARGO_TARGET_DIR/zen-check-after-mutation\"",
            ],
        );
        let report = probe_in_workflow(
            &project,
            None,
            &probe_task("shelbi/task1"),
            "shelbi/task1",
            RebasePolicy::RebaseOntoDefault,
        )
        .unwrap();

        assert_eq!(report.head_sha, reviewed_head);
        assert_eq!(
            report.local_checks.len(),
            1,
            "no later check may observe state derived from changed reviewed content"
        );
        assert_eq!(
            report.local_checks[0].exit_code, 1,
            "a check that changes reviewed source must fail closed"
        );
        assert!(
            report.local_checks[0]
                .output_tail
                .contains("remaining local checks were skipped"),
            "{}",
            report.local_checks[0].output_tail
        );
        assert!(
            !base.path().join("target/zen-check-after-mutation").exists(),
            "the later check must not execute"
        );
        assert_eq!(branch_sha(&wt, "shelbi/task1"), reviewed_head);
    }

    #[test]
    fn isolated_probe_overrides_ambient_cargo_target_in_reused_workspace() {
        let _lock = crate::test_lock::acquire();
        let _home = ProbeHomeGuard::install();
        let (base, _origin, wt) = setup_origin_and_worktree();

        run_git(&wt, &["checkout", "-q", "-b", "shelbi/task1"]);
        std::fs::write(wt.join("work.txt"), "reviewed task\n").unwrap();
        run_git(&wt, &["add", "work.txt"]);
        run_git(&wt, &["commit", "-q", "-m", "reviewed task"]);
        detach_for_handoff(&wt, "shelbi/task1");
        run_git(&wt, &["checkout", "-q", "-b", "replacement-task", "main"]);

        let replacement_target = wt.join("replacement-cargo-target");
        std::env::set_var("CARGO_TARGET_DIR", &replacement_target);
        let project = probe_project(
            base.path(),
            &["mkdir -p \"$CARGO_TARGET_DIR\"; printf '%s\\n' \"$CARGO_TARGET_DIR\"; printf reviewed > \"$CARGO_TARGET_DIR/forced-target-marker\""],
        );
        let report = probe_in_workflow(
            &project,
            None,
            &probe_task("shelbi/task1"),
            "shelbi/task1",
            RebasePolicy::RebaseOntoDefault,
        )
        .unwrap();

        let shared_target = base.path().join("target");
        assert_eq!(report.local_checks[0].exit_code, 0);
        assert!(shared_target.join("forced-target-marker").is_file());
        assert!(
            report.local_checks[0]
                .output_tail
                .contains(shared_target.to_string_lossy().as_ref()),
            "{}",
            report.local_checks[0].output_tail
        );
        assert!(
            !replacement_target.exists(),
            "ambient Cargo configuration must not write into the replacement workspace"
        );
        assert_eq!(
            probe_git_stdout(&wt, &["status", "--porcelain=v1", "--untracked-files=all"]),
            "",
            "the replacement workspace must remain untouched"
        );
    }

    /// Puts a `du` first on `PATH` that says every folder holds 30 GiB.
    #[cfg(unix)]
    struct HugeFolders {
        path: Option<std::ffi::OsString>,
        _bin: tempfile::TempDir,
    }

    #[cfg(unix)]
    impl HugeFolders {
        fn install() -> Self {
            use std::os::unix::fs::PermissionsExt;
            let bin = tempfile::tempdir().unwrap();
            let du = bin.path().join("du");
            std::fs::write(&du, "#!/bin/sh\necho 31457280 \"$2\"\n").unwrap();
            std::fs::set_permissions(&du, std::fs::Permissions::from_mode(0o755)).unwrap();
            let path = std::env::var_os("PATH");
            let mut dirs = vec![bin.path().to_path_buf()];
            dirs.extend(std::env::split_paths(path.as_deref().unwrap_or_default()));
            std::env::set_var("PATH", std::env::join_paths(dirs).unwrap());
            Self { path, _bin: bin }
        }
    }

    #[cfg(unix)]
    impl Drop for HugeFolders {
        fn drop(&mut self) {
            match self.path.take() {
                Some(path) => std::env::set_var("PATH", path),
                None => std::env::remove_var("PATH"),
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn only_a_probe_with_local_checks_clears_the_shared_cargo_target() {
        let _lock = crate::test_lock::acquire();
        let _home = ProbeHomeGuard::install();
        let _huge = HugeFolders::install();
        let (base, _origin, wt) = setup_origin_and_worktree();

        run_git(&wt, &["checkout", "-q", "-b", "shelbi/task1"]);
        std::fs::write(wt.join("work.txt"), "task work\n").unwrap();
        run_git(&wt, &["add", "work.txt"]);
        run_git(&wt, &["commit", "-q", "-m", "task work"]);
        detach_for_handoff(&wt, "shelbi/task1");

        let built = base.path().join("target/debug/built");
        std::fs::create_dir_all(built.parent().unwrap()).unwrap();
        std::fs::write(&built, "").unwrap();
        let probe = |checks: &[&str]| {
            probe_in_workflow(
                &probe_project(base.path(), checks),
                None,
                &probe_task("shelbi/task1"),
                "shelbi/task1",
                RebasePolicy::RebaseOntoDefault,
            )
            .unwrap()
        };

        probe(&[]);
        assert!(built.exists(), "a probe that builds nothing clears nothing");

        let report = probe(&["true"]);
        assert_eq!(report.local_checks[0].exit_code, 0);
        assert!(!built.exists(), "a probe that builds clears a folder over the limit");
    }

    #[test]
    fn isolated_probes_share_the_machine_cargo_target_cache() {
        let _home = crate::test_lock::shared_home();
        let (base, _origin, wt) = setup_origin_and_worktree();

        run_git(&wt, &["checkout", "-q", "-b", "shelbi/task1"]);
        std::fs::write(wt.join("work.txt"), "task work\n").unwrap();
        run_git(&wt, &["add", "work.txt"]);
        run_git(&wt, &["commit", "-q", "-m", "task work"]);
        detach_for_handoff(&wt, "shelbi/task1");

        let cache_check = "mkdir -p \"$CARGO_TARGET_DIR\"; \
if test -f \"$CARGO_TARGET_DIR/zen-probe-sentinel\"; then echo cache:warm; \
else echo cache:cold; : > \"$CARGO_TARGET_DIR/zen-probe-sentinel\"; fi; \
printf 'target:%s\\n' \"$CARGO_TARGET_DIR\"";
        let project = probe_project(base.path(), &[cache_check]);
        let task = probe_task("shelbi/task1");

        let first = probe_in_workflow(
            &project,
            None,
            &task,
            "shelbi/task1",
            RebasePolicy::RebaseOntoDefault,
        )
        .unwrap();
        assert_eq!(first.local_checks[0].exit_code, 0);
        assert!(
            first.local_checks[0].output_tail.contains("cache:cold"),
            "{}",
            first.local_checks[0].output_tail
        );

        let second = probe_in_workflow(
            &project,
            None,
            &task,
            "shelbi/task1",
            RebasePolicy::RebaseOntoDefault,
        )
        .unwrap();
        assert_eq!(second.local_checks[0].exit_code, 0);
        assert!(
            second.local_checks[0].output_tail.contains("cache:warm"),
            "{}",
            second.local_checks[0].output_tail
        );

        let shared_target = base.path().join("target");
        assert!(shared_target.join("zen-probe-sentinel").is_file());
        assert!(
            second.local_checks[0]
                .output_tail
                .contains(&format!("target:{}", shared_target.display())),
            "{}",
            second.local_checks[0].output_tail
        );
        assert!(
            !shared_target.starts_with(&wt),
            "shared cache must live outside the replacement workspace"
        );
        let worktrees = probe_git_stdout(&wt, &["worktree", "list", "--porcelain"]);
        assert_eq!(
            worktrees
                .lines()
                .filter(|line| line.starts_with("worktree "))
                .count(),
            1,
            "probe cleanup must not delete the shared cache or retain temp worktrees:\n{worktrees}"
        );
    }

    #[test]
    fn checkout_cannot_attach_between_probe_scan_and_ref_advance() {
        let _lock = crate::test_lock::acquire();
        let _home = ProbeHomeGuard::install();
        let (_base, _origin, wt) = setup_origin_and_worktree();

        // The reviewed task ref is durable but no longer checked out after
        // handoff. A separate branch models the isolated probe's rewritten
        // result without moving the task ref yet.
        run_git(&wt, &["checkout", "-q", "-b", "shelbi/task1"]);
        std::fs::write(wt.join("reviewed.txt"), "reviewed task\n").unwrap();
        run_git(&wt, &["add", "reviewed.txt"]);
        run_git(&wt, &["commit", "-q", "-m", "reviewed task"]);
        let expected = branch_sha(&wt, "shelbi/task1");
        detach_for_handoff(&wt, "shelbi/task1");

        run_git(&wt, &["checkout", "-q", "-b", "probed-result"]);
        std::fs::write(wt.join("probed-only.txt"), "exact probed tree\n").unwrap();
        run_git(&wt, &["add", "probed-only.txt"]);
        run_git(&wt, &["commit", "-q", "-m", "probed result"]);
        let proposed = head_sha(&wt);
        assert_eq!(branch_sha(&wt, "shelbi/task1"), expected);

        // A missing second workspace will attempt the real pane-recovery
        // named-attach path against this same repository.
        let machine = Machine {
            name: "nested-hub".into(),
            kind: MachineKind::Local,
            work_dir: wt.clone(),
            host: None,
            tags: Vec::new(),
            forward: None,
        };
        let workspace = WorkspaceSpec {
            name: "ws2".into(),
            machine: machine.name.clone(),
            tags: Vec::new(),
            slot: None,
        };
        let attached_worktree = crate::workspace::workspace_worktree(&machine, &workspace);
        assert!(!attached_worktree.exists());

        let (scanned_tx, scanned_rx) = std::sync::mpsc::channel();
        let (resume_tx, resume_rx) = std::sync::mpsc::channel();
        let probe_repo = wt.clone();
        let probe_expected = expected.clone();
        let probe_proposed = proposed.clone();
        let probe_thread = std::thread::spawn(move || {
            finalize_probed_task_ref_after_scan(
                "probe-test",
                &Host::Local,
                &probe_repo,
                "shelbi/task1",
                "refs/heads/shelbi/task1",
                &probe_expected,
                &probe_proposed,
                || {
                    scanned_tx.send(()).unwrap();
                    resume_rx.recv().unwrap();
                },
            )
        });

        // Wait until the probe has observed no checkout while holding the Git
        // lock, then start the second workspace attach at that exact point.
        scanned_rx.recv().unwrap();
        let (attempting_tx, attempting_rx) = std::sync::mpsc::channel();
        let (completed_tx, completed_rx) = std::sync::mpsc::channel();
        let attach_machine = machine.clone();
        let attach_workspace = workspace.clone();
        let attach_thread = std::thread::spawn(move || {
            attempting_tx.send(()).unwrap();
            let result = crate::workspace::ensure_workspace_worktree(
                "probe-test",
                &attach_machine,
                &attach_workspace,
                "shelbi/task1",
                "main",
            );
            completed_tx.send(()).unwrap();
            result
        });
        attempting_rx.recv().unwrap();

        // The attach must not finish while the probe is paused between scan
        // and CAS. Without the shared lock it checks out `expected` here, then
        // the CAS silently leaves its symbolic HEAD at `proposed` while its
        // index and files still describe `expected`.
        let completed_while_paused = completed_rx.recv_timeout(Duration::from_millis(500));
        resume_tx.send(()).unwrap();

        probe_thread.join().unwrap().unwrap();
        attach_thread.join().unwrap().unwrap();
        assert!(
            matches!(
                completed_while_paused,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout)
            ),
            "the second workspace attached while probe scan/CAS was paused"
        );

        assert_eq!(branch_sha(&wt, "shelbi/task1"), proposed);
        assert_eq!(
            probe_git_stdout(&attached_worktree, &["rev-parse", "--abbrev-ref", "HEAD"]),
            "shelbi/task1"
        );
        assert_eq!(head_sha(&attached_worktree), proposed);
        // The tree is pinned by `head_sha` above; line endings in the checkout
        // follow the machine's `core.autocrlf` (true by default on Windows).
        assert_eq!(
            std::fs::read_to_string(attached_worktree.join("probed-only.txt"))
                .unwrap()
                .replace("\r\n", "\n"),
            "exact probed tree\n"
        );
        assert_eq!(
            probe_git_stdout(&attached_worktree, &["status", "--porcelain"]),
            "",
            "the attached worktree's index/files must match the advanced ref"
        );
    }

    #[test]
    fn advancing_probed_ref_rejects_a_concurrent_branch_move() {
        let _home = crate::test_lock::shared_home();
        let (base, _origin, wt) = setup_origin_and_worktree();
        run_git(&wt, &["checkout", "-q", "-b", "shelbi/task1"]);
        std::fs::write(wt.join("work.txt"), "task work\n").unwrap();
        run_git(&wt, &["add", "work.txt"]);
        run_git(&wt, &["commit", "-q", "-m", "task work"]);
        let expected = branch_sha(&wt, "shelbi/task1");
        detach_for_handoff(&wt, "shelbi/task1");

        run_git(&wt, &["checkout", "-q", "-b", "concurrent", "main"]);
        std::fs::write(wt.join("concurrent.txt"), "concurrent work\n").unwrap();
        run_git(&wt, &["add", "concurrent.txt"]);
        run_git(&wt, &["commit", "-q", "-m", "concurrent update"]);
        let concurrent = head_sha(&wt);
        let proposed = probe_git_stdout(&wt, &["rev-parse", "main"]);
        run_git(
            &wt,
            &[
                "update-ref",
                "refs/heads/shelbi/task1",
                &concurrent,
                &expected,
            ],
        );

        let err = finalize_probed_task_ref(
            "probe-test",
            &Host::Local,
            &wt,
            "shelbi/task1",
            "refs/heads/shelbi/task1",
            &expected,
            &proposed,
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("moved"), "{err}");
        assert!(err.contains(&expected), "{err}");
        assert!(err.contains(&concurrent), "{err}");
        assert_eq!(branch_sha(&wt, "shelbi/task1"), concurrent);
        drop(base);
    }
}

// ===========================================================================
// Backlog scan — mechanical eligibility for Zen auto-promotion
// ===========================================================================
//
// `mechanically_eligible` answers a narrow question: which backlog task ids
// are safe to lift to `todo` purely from a state-machine standpoint? It is
// *not* the final say — the orchestrator's prompt layers judgment about
// "type of work", "recent issue follow-up", and "larger body of work the
// user kicked off" on top of this list. That separation is deliberate: the
// rules here are mechanical (and Rust-tested); the rules there are
// user-tunable (and live in the prompt).

/// The ownership gate the Zen scan applies: the shared tracker-ownership check
/// every dispatch path uses ([`shelbi_state::ownership`]). On a remote tracker
/// only backlog issues assigned to the authenticated user are mechanically
/// eligible; an unresolved login fails closed; the filesystem board is
/// unrestricted.
pub use shelbi_state::{OwnershipGate, StartPolicy};

/// Backlog task ids that are mechanically eligible for Zen auto-promotion,
/// sorted by priority (lower number = higher priority). See module docs for
/// the rules — and what we *don't* check.
///
/// I/O: loads every task file in the project plus its `state.json`. Returns an
/// empty list when the backlog is empty or every backlog task is blocked.
pub fn mechanically_eligible(project: &Project) -> Result<Vec<String>> {
    // Runs on the heartbeat cadence, so it must not pay the full `state=all`
    // sweep `list()` runs on the github backend. It needs the terminal `done`
    // column visible (a backlog task unblocks once its deps are done — see
    // `Issue::is_blocked`), so assemble the board from the two *cached* scoped
    // reads instead of the live full sweep.
    let tasks = board_from_caches(project)?;
    let demoted = shelbi_state::zen_demoted_task_ids(&project.name)?;
    let policy = resolve_start_policy(project)?;
    Ok(mechanically_eligible_with(&tasks, &demoted, &policy))
}

/// Build the start policy for `project`'s Zen scan: whose issues they are, and
/// the agent rules each one is under.
///
/// Both come from the daemon-owned board index with no extra API call
/// ([`StartPolicy::from_index`]), so the heartbeat-cadence scan adds no tracker
/// request per tick. A remote backend whose login we can't resolve fails
/// closed, so Zen never promotes an issue it can't attribute; nor does it
/// promote one whose board rules haven't been applied yet.
fn resolve_start_policy(project: &Project) -> Result<StartPolicy> {
    let policy = StartPolicy::from_index(&project.name, &project.issue_tracker)?;
    if policy.gate == OwnershipGate::FailClosed {
        // Say why: the board index carries no authenticated login yet (the
        // daemon hasn't published one, or the token has no identity), so we
        // cannot tell which backlog issues the user owns.
        tracing::warn!(
            project = %project.name,
            "zen: external tracker but no authenticated login in the board index; \
             failing closed (nothing is mechanically eligible until the daemon \
             republishes the index with a viewer login)"
        );
    }
    Ok(policy)
}

/// The whole board — open plus terminal history — assembled from the open index
/// (`list_open`) plus the on-demand done-history page (`list_closed`) rather than
/// the live full `state=all` sweep [`IssueStore::list`] runs on the github
/// backend.
///
/// The dependency checks in [`mechanically_eligible`] / [`resolve_probe_base`]
/// need the `done` column visible, but both sit on periodic scan/heartbeat
/// cadences, so paying the six-page history sweep every tick would defeat the
/// caching. The open board comes from the daemon-owned index; `list_closed` is
/// the first on-demand page of terminal history (§4), served from the long-TTL
/// `done-history.json` cache — the same cached page the Issues board and `issue
/// list --status done|canceled` read, never a `state=closed` sweep or the
/// refresh tick. Deduped by id because the `file_system` backend's
/// `list_open`/`list_closed` both fall back to the whole-board `list`.
fn board_from_caches(project: &Project) -> Result<Vec<shelbi_state::IssueFile>> {
    // The open board comes from the daemon-owned index (§5); the terminal
    // history comes from the on-demand done-history page (§4), out of the index.
    let mut tasks = open_board(project)?;
    let mut seen: std::collections::HashSet<String> =
        tasks.iter().map(|tf| tf.task.id.clone()).collect();
    let store = shelbi_state::issue_store_for_project(project)?;
    for tf in store.list_closed()? {
        if seen.insert(tf.task.id.clone()) {
            tasks.push(tf);
        }
    }
    Ok(tasks)
}

/// The **open** board for `project` from the daemon-owned `board-index.json`
/// (`Plans/github-issue-caching-and-rate-limits.md` §5) via the shared
/// [`shelbi_state::read_board`] helper — the read the Zen scan sweeps (the
/// scoped CI poll, the GitHub-merge reconcile, the dry-run tick, and the
/// eligibility board above) share instead of a per-tick backend `list_open`
/// sweep. These all run on the heartbeat/scan cadence, so keeping them off the
/// backend is exactly what §5 is for.
fn open_board(project: &Project) -> Result<Vec<shelbi_state::IssueFile>> {
    Ok(shelbi_state::read_board_with_cfg(&project.name, &project.issue_tracker)?.into_issues())
}

/// Pure-logic core of [`mechanically_eligible`] under the default agent
/// rules ([`mechanically_eligible_with`]). Split out so the unit tests can
/// drive it with in-memory fixtures without touching disk or `SHELBI_HOME`.
pub fn mechanically_eligible_from(
    tasks: &[shelbi_state::IssueFile],
    demoted: &std::collections::HashSet<String>,
    ownership: &OwnershipGate,
) -> Vec<String> {
    mechanically_eligible_with(tasks, demoted, &ownership.clone().into())
}

/// [`mechanically_eligible_from`] under each issue's own agent rules: the
/// project's `issue_tracker.agent_rules`, with what the board rules it matches
/// change ([`StartPolicy::zen_may_promote`]). For an issue that lives on a
/// remote tracker:
///
/// - `require_review` on: it is never eligible. Every tracker issue waits in
///   backlog for a human to move it to a ready status (which still
///   dispatches as normal), whoever it is assigned to.
/// - `assigned_only` off: an unassigned backlog issue is eligible too (its
///   start claims it); a teammate's never is.
///
/// A filesystem board ignores both, and so does a local issue on a tracker
/// project (plan `Plans/tracker-per-workflow.md` D13): it is always the
/// user's and follows filesystem-board semantics.
pub fn mechanically_eligible_with(
    tasks: &[shelbi_state::IssueFile],
    demoted: &std::collections::HashSet<String>,
    policy: &StartPolicy,
) -> Vec<String> {
    let columns: std::collections::HashMap<String, Column> = tasks
        .iter()
        .map(|tf| (tf.task.id.clone(), tf.task.column.clone()))
        .collect();

    let in_flight_bodies: Vec<&str> = tasks
        .iter()
        .filter(|tf| tf.task.column == Column::in_progress())
        .map(|tf| tf.body.as_str())
        .collect();

    let mut candidates: Vec<&Issue> = tasks
        .iter()
        .filter(|tf| tf.task.column == Column::backlog())
        .filter(|tf| !tf.task.is_blocked(&columns))
        .filter(|tf| !zen_disabled(&tf.task))
        .filter(|tf| !demoted.contains(&tf.task.id))
        .filter(|tf| !file_overlaps_in_flight(&tf.body, &in_flight_bodies))
        // Start policy: of the issues on an external tracker, only backlog
        // issues assigned to the authenticated user survive (plus unassigned
        // ones with the `assigned_only` rule off; none with `require_review`
        // on, nor when that login is unresolved — `FailClosed`). No-op on the
        // filesystem backend and for a local issue.
        .filter(|tf| policy.zen_may_promote(tf))
        .map(|tf| &tf.task)
        .collect();

    // Stable secondary sort by id so equal-priority ties have a deterministic
    // order — matters for the CLI wrapper that prints one ID per line.
    candidates.sort_by(|a, b| a.priority.cmp(&b.priority).then_with(|| a.id.cmp(&b.id)));
    candidates.into_iter().map(|t| t.id.clone()).collect()
}

/// True iff the task's frontmatter explicitly opts out via `zen.enabled:
/// false`. `None` (no override) and `Some(true)` both count as "follow
/// project default" — which, for this gate, means "eligible".
fn zen_disabled(task: &Issue) -> bool {
    matches!(task.zen.as_ref().and_then(|z| z.enabled), Some(false))
}

/// File-overlap heuristic: extract path-like tokens from `candidate_body`
/// and return true iff any token appears as a substring in any in-flight
/// task body. Asymmetric on purpose — the candidate is the new arrival we
/// might queue behind something already being touched.
fn file_overlaps_in_flight(candidate_body: &str, in_flight_bodies: &[&str]) -> bool {
    let tokens = extract_path_tokens(candidate_body);
    tokens.iter().any(|tok| {
        in_flight_bodies
            .iter()
            .any(|body| body.contains(tok.as_str()))
    })
}

/// Pull out tokens that look like file paths. A "path-like" token is a
/// run of `[A-Za-z0-9._/-]` that contains at least one `/` and ends in a
/// `.<ext>` segment of 1–8 word characters. This catches the common cases
/// the spec calls out (`crates/shelbi-tui/src/app.rs`,
/// `site/components/Footer.tsx`) without dragging in unrelated dotted
/// identifiers like `task.zen.enabled`. Markdown wrappers (backticks,
/// brackets) drop out automatically because they're not in the path
/// alphabet.
pub fn extract_path_tokens(body: &str) -> Vec<String> {
    let mut out = Vec::new();
    for raw in
        body.split(|c: char| !(c.is_alphanumeric() || c == '/' || c == '.' || c == '-' || c == '_'))
    {
        if let Some(tok) = canonical_path_token(raw) {
            out.push(tok);
        }
    }
    out
}

fn canonical_path_token(raw: &str) -> Option<String> {
    // Only trim the *trailing* end. Stripping leading punctuation would
    // eat the slash in tokens like `./foo.rs` and lose the path signal.
    let trimmed = raw.trim_end_matches(['.', '/', '-', '_']);
    if trimmed.is_empty() || !trimmed.contains('/') {
        return None;
    }
    let last_seg = trimmed.rsplit('/').next()?;
    let (_, ext) = last_seg.rsplit_once('.')?;
    if ext.is_empty() || ext.len() > 8 {
        return None;
    }
    if !ext.chars().all(|c| c.is_ascii_alphanumeric()) {
        return None;
    }
    Some(trimmed.to_string())
}

#[cfg(test)]
mod scan_tests {
    use super::*;
    use chrono::Utc;
    use shelbi_core::Column;
    use shelbi_state::IssueFile;
    use std::collections::HashSet;

    fn task(id: &str, column: Column, priority: u32, deps: &[&str]) -> Issue {
        Issue {
            id: id.into(),
            title: id.into(),
            column,
            priority,
            assigned_to: None,
            workflow: None,
            branch: None,
            pr: None,
            depends_on: deps.iter().map(|s| s.to_string()).collect(),
            prefers_machine: None,
            zen: None,
            launch: None,
            created_at: Utc::now(),
            updated_at: Utc::now(),
            params: std::collections::BTreeMap::new(),
        }
    }

    fn tf(task: Issue, body: &str) -> IssueFile {
        IssueFile {
            task,
            body: body.into(),
            tracker_assignees: Vec::new(),
            home: shelbi_state::IssueHome::Local,
        }
    }

    /// An `IssueFile` that lives on an external tracker, carrying its tracker
    /// assignee logins — for the ownership-gate tests.
    fn tf_assigned(task: Issue, body: &str, assignees: &[&str]) -> IssueFile {
        IssueFile {
            task,
            body: body.into(),
            tracker_assignees: assignees.iter().map(|s| s.to_string()).collect(),
            home: shelbi_state::IssueHome::Tracker {
                backend: shelbi_core::IssueTrackerBackend::Github,
                identifier: None,
                url: None,
                rank: None,
            },
        }
    }

    /// An unassigned `IssueFile` that lives on an external tracker.
    fn tf_tracked(task: Issue, body: &str) -> IssueFile {
        tf_assigned(task, body, &[])
    }

    #[test]
    fn empty_backlog_returns_empty() {
        let tasks = vec![
            tf(task("done-a", Column::done(), 0, &[]), ""),
            tf(task("todo-a", Column::todo(), 0, &[]), ""),
        ];
        let got = mechanically_eligible_from(&tasks, &HashSet::new(), &OwnershipGate::Unrestricted);
        assert!(got.is_empty());
    }

    #[test]
    fn returns_eligible_in_priority_order() {
        let tasks = vec![
            tf(task("b", Column::backlog(), 2, &[]), ""),
            tf(task("a", Column::backlog(), 0, &[]), ""),
            tf(task("c", Column::backlog(), 1, &[]), ""),
        ];
        let got = mechanically_eligible_from(&tasks, &HashSet::new(), &OwnershipGate::Unrestricted);
        assert_eq!(got, vec!["a", "c", "b"]);
    }

    #[test]
    fn excludes_blocked_by_unfinished_deps() {
        let tasks = vec![
            tf(task("blocked", Column::backlog(), 0, &["other"]), ""),
            tf(task("other", Column::todo(), 0, &[]), ""),
        ];
        let got = mechanically_eligible_from(&tasks, &HashSet::new(), &OwnershipGate::Unrestricted);
        assert!(got.is_empty(), "{got:?}");
    }

    #[test]
    fn returns_empty_when_every_backlog_task_is_blocked() {
        // Mix of blocked-by-todo and blocked-by-in-progress. None can move.
        let tasks = vec![
            tf(task("a", Column::backlog(), 0, &["x"]), ""),
            tf(task("b", Column::backlog(), 1, &["y"]), ""),
            tf(task("x", Column::todo(), 0, &[]), ""),
            tf(task("y", Column::in_progress(), 0, &[]), ""),
        ];
        let got = mechanically_eligible_from(&tasks, &HashSet::new(), &OwnershipGate::Unrestricted);
        assert!(got.is_empty(), "{got:?}");
    }

    #[test]
    fn done_deps_unblock_a_task() {
        let tasks = vec![
            tf(task("waiting", Column::backlog(), 0, &["dep"]), ""),
            tf(task("dep", Column::done(), 0, &[]), ""),
        ];
        let got = mechanically_eligible_from(&tasks, &HashSet::new(), &OwnershipGate::Unrestricted);
        assert_eq!(got, vec!["waiting"]);
    }

    #[test]
    fn excludes_zen_enabled_false() {
        let mut t = task("opt-out", Column::backlog(), 0, &[]);
        t.zen = Some(shelbi_core::IssueZenConfig {
            enabled: Some(false),
            ..Default::default()
        });
        let tasks = vec![tf(t, "")];
        let got = mechanically_eligible_from(&tasks, &HashSet::new(), &OwnershipGate::Unrestricted);
        assert!(got.is_empty(), "{got:?}");
    }

    #[test]
    fn zen_enabled_true_or_unset_is_eligible() {
        let mut opt_in = task("opt-in", Column::backlog(), 0, &[]);
        opt_in.zen = Some(shelbi_core::IssueZenConfig {
            enabled: Some(true),
            ..Default::default()
        });
        let unset = task("unset", Column::backlog(), 1, &[]);
        let tasks = vec![tf(opt_in, ""), tf(unset, "")];
        let got = mechanically_eligible_from(&tasks, &HashSet::new(), &OwnershipGate::Unrestricted);
        assert_eq!(got, vec!["opt-in", "unset"]);
    }

    #[test]
    fn excludes_previously_user_demoted() {
        let tasks = vec![
            tf(task("demoted", Column::backlog(), 0, &[]), ""),
            tf(task("fresh", Column::backlog(), 1, &[]), ""),
        ];
        let mut demoted = HashSet::new();
        demoted.insert("demoted".to_string());
        let got = mechanically_eligible_from(&tasks, &demoted, &OwnershipGate::Unrestricted);
        assert_eq!(got, vec!["fresh"]);
    }

    #[test]
    fn file_overlap_with_in_progress_excludes_candidate() {
        // Both backlog tasks mention crates/shelbi-cli/src/main.rs; one of
        // those tasks is already in_progress, so the *other* must be
        // skipped (the spec's worked example).
        let body_a = "Refactor `crates/shelbi-cli/src/main.rs` to split the dispatch path.";
        let body_b = "Add tests covering crates/shelbi-cli/src/main.rs error paths.";
        let tasks = vec![
            tf(task("in-flight", Column::in_progress(), 0, &[]), body_a),
            tf(task("candidate", Column::backlog(), 0, &[]), body_b),
        ];
        let got = mechanically_eligible_from(&tasks, &HashSet::new(), &OwnershipGate::Unrestricted);
        assert!(got.is_empty(), "{got:?}");
    }

    #[test]
    fn file_overlap_does_not_trigger_on_unrelated_paths() {
        let in_flight_body = "Working on `crates/shelbi-tui/src/app.rs`.";
        let candidate_body = "Touch `crates/shelbi-state/src/lib.rs` only.";
        let tasks = vec![
            tf(
                task("in-flight", Column::in_progress(), 0, &[]),
                in_flight_body,
            ),
            tf(task("candidate", Column::backlog(), 0, &[]), candidate_body),
        ];
        let got = mechanically_eligible_from(&tasks, &HashSet::new(), &OwnershipGate::Unrestricted);
        assert_eq!(got, vec!["candidate"]);
    }

    #[test]
    fn does_not_cap_result_count() {
        // Ten eligible tasks; we get all ten back. The orchestrator's
        // judgment layer picks how many to actually promote.
        let tasks: Vec<IssueFile> = (0..10)
            .map(|i| tf(task(&format!("t-{i}"), Column::backlog(), i, &[]), ""))
            .collect();
        let got = mechanically_eligible_from(&tasks, &HashSet::new(), &OwnershipGate::Unrestricted);
        assert_eq!(got.len(), 10);
    }

    // --- ownership gate (external-tracker Zen eligibility) --------------

    #[test]
    fn require_assignee_includes_only_issues_assigned_to_the_user() {
        // Three otherwise-eligible backlog issues: assigned to the user, assigned
        // to someone else, and unassigned. On an external tracker only the user's
        // own issue is mechanically eligible.
        let tasks = vec![
            tf_assigned(task("mine", Column::backlog(), 0, &[]), "", &["octocat"]),
            tf_assigned(task("theirs", Column::backlog(), 1, &[]), "", &["someone-else"]),
            tf_tracked(task("nobody", Column::backlog(), 2, &[]), ""),
        ];
        let gate = OwnershipGate::RequireAssignee("octocat".into());
        let got = mechanically_eligible_from(&tasks, &HashSet::new(), &gate);
        assert_eq!(got, vec!["mine"]);
    }

    #[test]
    fn require_assignee_matches_the_login_case_insensitively() {
        // GitHub logins are case-insensitive; a differently-cased assignee still
        // counts as the user's own.
        let tasks = vec![tf_assigned(
            task("mine", Column::backlog(), 0, &[]),
            "",
            &["OctoCat"],
        )];
        let gate = OwnershipGate::RequireAssignee("octocat".into());
        let got = mechanically_eligible_from(&tasks, &HashSet::new(), &gate);
        assert_eq!(got, vec!["mine"]);
    }

    #[test]
    fn fail_closed_makes_nothing_eligible() {
        // When the authenticated login can't be resolved, the gate fails closed:
        // even an assigned backlog issue is withheld rather than promoted blindly.
        let tasks = vec![
            tf_assigned(task("mine", Column::backlog(), 0, &[]), "", &["octocat"]),
            tf_tracked(task("nobody", Column::backlog(), 1, &[]), ""),
        ];
        let got = mechanically_eligible_from(&tasks, &HashSet::new(), &OwnershipGate::FailClosed);
        assert!(got.is_empty(), "fail-closed must promote nothing: {got:?}");
    }

    #[test]
    fn unrestricted_ignores_tracker_assignees() {
        // The filesystem backend has no tracker ownership, so the gate is
        // Unrestricted and assignees are not consulted — every eligible backlog
        // issue qualifies, assigned or not.
        let tasks = vec![
            tf_assigned(task("mine", Column::backlog(), 0, &[]), "", &["octocat"]),
            tf_assigned(task("theirs", Column::backlog(), 1, &[]), "", &["someone-else"]),
            tf_tracked(task("nobody", Column::backlog(), 2, &[]), ""),
        ];
        let got =
            mechanically_eligible_from(&tasks, &HashSet::new(), &OwnershipGate::Unrestricted);
        assert_eq!(got, vec!["mine", "theirs", "nobody"]);
    }

    // --- agent rules (`issue_tracker.agent_rules`) ------------------------

    fn rules(require_review: bool, assigned_only: bool) -> shelbi_core::AgentRules {
        shelbi_core::AgentRules { require_review, assigned_only }
    }

    fn under(gate: &OwnershipGate, rules: shelbi_core::AgentRules) -> StartPolicy {
        StartPolicy { gate: gate.clone(), rules: shelbi_state::StartRules::project_only(rules) }
    }

    fn mixed_backlog() -> Vec<IssueFile> {
        vec![
            tf_assigned(task("mine", Column::backlog(), 0, &[]), "", &["octocat"]),
            tf_assigned(task("theirs", Column::backlog(), 1, &[]), "", &["someone-else"]),
            tf_tracked(task("nobody", Column::backlog(), 2, &[]), ""),
        ]
    }

    #[test]
    fn require_review_makes_no_tracker_issue_eligible_assigned_or_not() {
        let gate = OwnershipGate::RequireAssignee("octocat".into());
        for assigned_only in [true, false] {
            let got = mechanically_eligible_with(
                &mixed_backlog(),
                &HashSet::new(),
                &under(&gate, rules(true, assigned_only)),
            );
            assert!(got.is_empty(), "a human promotes each one: {got:?}");
        }
        // Off, today's behavior.
        let got = mechanically_eligible_with(&mixed_backlog(), &HashSet::new(), &under(&gate, rules(false, true)));
        assert_eq!(got, vec!["mine"]);
    }

    #[test]
    fn assigned_only_off_adds_unassigned_issues_but_never_a_teammates() {
        let gate = OwnershipGate::RequireAssignee("octocat".into());
        let got = mechanically_eligible_with(&mixed_backlog(), &HashSet::new(), &under(&gate, rules(false, false)));
        assert_eq!(got, vec!["mine", "nobody"]);
        // An unknown login still fails closed: nobody to claim it for.
        let got = mechanically_eligible_with(
            &mixed_backlog(),
            &HashSet::new(),
            &under(&OwnershipGate::FailClosed, rules(false, false)),
        );
        assert!(got.is_empty(), "{got:?}");
    }

    /// The rules end to end on a Linear board: the project's YAML, the
    /// daemon-published board index (the viewer is `ada`), and
    /// [`mechanically_eligible`] reading both, as the scan and the digest's
    /// `zen_eligible` do.
    #[test]
    fn the_agent_rules_gate_zen_eligibility_on_a_linear_board() {
        use shelbi_state::linear_client::FakeLinear;
        let _home = crate::test_lock::isolated_home();
        shelbi_state::linear_store::clear_linear_caches_for_test();
        let fake = FakeLinear::new();
        let _guard = fake.install();
        let conn = shelbi_core::LinearConnection::for_team("ENG");
        let mut project = crate::transition::fixture_project();
        project.name = "lin".into();
        std::fs::create_dir_all(shelbi_state::project_dir("lin").unwrap()).unwrap();
        let mut idx = shelbi_state::BoardIndex::fresh(vec![
            tf_assigned(task("eng-1", Column::backlog(), 0, &[]), "", &["ada"]),
            tf_assigned(task("eng-2", Column::backlog(), 1, &[]), "", &["grace"]),
            tf_tracked(task("eng-3", Column::backlog(), 2, &[]), ""),
        ]);
        idx.repo = Some(shelbi_state::board_index::linear_board_repo(&conn));
        idx.viewer_login = Some("ada".into());
        shelbi_state::write_board_index("lin", &idx).unwrap();

        let eligible = |rules: shelbi_core::AgentRules| {
            let mut project = project.clone();
            project.issue_tracker = shelbi_core::IssueTrackerConfig {
                backend: shelbi_core::IssueTrackerBackend::Linear,
                linear: Some(conn.clone()),
                agent_rules: rules,
                ..Default::default()
            };
            shelbi_state::save_project(&project).unwrap();
            mechanically_eligible(&project).unwrap()
        };
        assert_eq!(eligible(rules(false, true)), vec!["eng-1"], "today's behavior");
        assert_eq!(eligible(rules(false, false)), vec!["eng-1", "eng-3"]);
        assert!(eligible(rules(true, true)).is_empty());
        assert!(eligible(rules(true, false)).is_empty());
    }

    /// A tracker project with some issues kept local (plan
    /// `Plans/tracker-per-workflow.md` D13): the local issue is always the
    /// user's, whatever the gate and the agent rules, while the tracker issues
    /// keep the login gate.
    #[test]
    fn a_local_issue_on_a_tracker_board_is_always_eligible() {
        let mut board = mixed_backlog();
        board.push(tf(task("local", Column::backlog(), 3, &[]), ""));
        let gate = OwnershipGate::RequireAssignee("octocat".into());
        let got = mechanically_eligible_from(&board, &HashSet::new(), &gate);
        assert_eq!(got, vec!["mine", "local"], "the local issue and my tracker issue");
        // `require_review` holds back every tracker issue, never a local one.
        let got = mechanically_eligible_with(&board, &HashSet::new(), &under(&gate, rules(true, true)));
        assert_eq!(got, vec!["local"]);
        // An unresolved login fails the tracker issues closed, not local work.
        let got = mechanically_eligible_from(&board, &HashSet::new(), &OwnershipGate::FailClosed);
        assert_eq!(got, vec!["local"]);
    }

    #[test]
    fn the_filesystem_board_ignores_the_agent_rules() {
        for (review, assigned) in [(true, true), (true, false), (false, false)] {
            let got = mechanically_eligible_with(
                &mixed_backlog(),
                &HashSet::new(),
                &under(&OwnershipGate::Unrestricted, rules(review, assigned)),
            );
            assert_eq!(got, vec!["mine", "theirs", "nobody"]);
        }
    }

    // --- helpers --------------------------------------------------------

    #[test]
    fn path_token_extraction_picks_up_typical_paths() {
        let body = "Edit `crates/shelbi-tui/src/app.rs` and \
                    `site/components/Footer.tsx`. Also: bare/path.rs.";
        let toks = extract_path_tokens(body);
        assert!(toks.iter().any(|t| t == "crates/shelbi-tui/src/app.rs"));
        assert!(toks.iter().any(|t| t == "site/components/Footer.tsx"));
        assert!(toks.iter().any(|t| t == "bare/path.rs"));
    }

    #[test]
    fn path_token_extraction_ignores_dotted_identifiers() {
        // `task.zen.enabled` is a config key, not a file path — no slash.
        let toks = extract_path_tokens("Set task.zen.enabled to false.");
        assert!(toks.is_empty(), "{toks:?}");
    }

    #[test]
    fn path_token_extraction_handles_dot_slash_prefix() {
        // `./foo.rs` is uncommon in markdown but still a path — the leading
        // `./` shouldn't disqualify it.
        let toks = extract_path_tokens("Edit ./foo.rs please.");
        assert!(toks.iter().any(|t| t == "./foo.rs"), "{toks:?}");
    }

    #[test]
    fn path_token_extraction_strips_trailing_period() {
        // `bare/path.rs.` at end of a sentence loses the trailing period.
        let toks = extract_path_tokens("Touch bare/path.rs.");
        assert!(toks.iter().any(|t| t == "bare/path.rs"), "{toks:?}");
        assert!(!toks.iter().any(|t| t.ends_with('.')), "{toks:?}");
    }

    #[test]
    fn path_token_extraction_ignores_extensionless_words() {
        // No `.<ext>` segment after the last `/` → drop.
        let toks = extract_path_tokens("See README under crates/shelbi-core directory.");
        assert!(toks.is_empty(), "{toks:?}");
    }

    #[test]
    fn does_not_inspect_body_for_judgment_signals() {
        // Wording the spec explicitly tells us NOT to gate on — task type
        // hints, "recent issue" language, kickoff-context phrases. None of
        // these should keep the task out of the eligible list; the
        // orchestrator decides what to do with the signal.
        let bodies = [
            "Quick docs typo.",
            "Follow-up to the auth incident we just shipped a hotfix for.",
            "Phase 3 of the kickoff John kicked off yesterday.",
        ];
        let tasks: Vec<IssueFile> = bodies
            .iter()
            .enumerate()
            .map(|(i, body)| {
                tf(
                    task(&format!("t-{i}"), Column::backlog(), i as u32, &[]),
                    body,
                )
            })
            .collect();
        let got = mechanically_eligible_from(&tasks, &HashSet::new(), &OwnershipGate::Unrestricted);
        assert_eq!(got, vec!["t-0", "t-1", "t-2"]);
    }
}

// ===========================================================================
// Dry-run preview — what would Zen do, without doing it
// ===========================================================================
//
// `dry_run_tick` runs the same two non-publishing steps Zen Mode runs each loop:
//
// 1. Scan the backlog for mechanically-eligible auto-promotion candidates.
// 2. Probe every task currently in `review` and apply the default mechanical
//    bar (the thresholds documented in the orchestrator prompt template).
//
// It returns one `DryRunDecision` per finding so the CLI can log "would
// have …" without changing durable task, board, PR, or branch state. The
// orchestrator's judgment layer (the auto-promote categories in the prompt)
// is *not* simulated — that requires an LLM. The decisions for backlog
// candidates make this explicit by labelling them `WouldConsiderAutoPromote`
// rather than `WouldAutoPromote`.

/// Default merge-conditions thresholds — mirror the values in the
/// orchestrator prompt template (`default_orchestrator.md.template`,
/// "Merge conditions" section). The prompt is the source of truth for
/// live Zen runs (the user can tune it per project); the dry-run uses
/// these defaults to give an honest preview of what the out-of-the-box
/// policy would do.
pub const DRYRUN_MAX_DIFF_FILES: usize = 30;
pub const DRYRUN_MAX_DIFF_LINES: usize = 2000;

/// One simulated decision the live Zen loop would have taken.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DryRunDecision {
    pub action: DryRunAction,
    pub task_id: String,
    /// Short, single-token reason (whitespace already collapsed) suitable
    /// for the `detail=` field of an events.log line.
    pub detail: String,
    /// Human-readable explanation for stdout + the dedicated log.
    pub explanation: String,
}

impl DryRunDecision {
    /// Stable key for run-local deduplication — same `(action, task_id,
    /// detail)` triple shouldn't be re-logged on every tick.
    pub fn dedup_key(&self) -> String {
        format!("{}|{}|{}", self.action.as_str(), self.task_id, self.detail)
    }

    /// One-line stdout/log shape the spec calls for:
    /// `zen-dryrun: would have <action> <task> because <explanation>`.
    pub fn as_line(&self) -> String {
        format!(
            "zen-dryrun: would have {action} {task} because {why}",
            action = self.action.verb(),
            task = self.task_id,
            why = self.explanation,
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DryRunAction {
    /// Backlog task is mechanically eligible — live Zen would surface it
    /// to the auto-promote judgment layer.
    ConsiderAutoPromote,
    /// In-review task passes every mechanical gate — live Zen would have
    /// kicked off the PR / merge flow.
    Merge,
    /// In-review task fails at least one mechanical gate — live Zen
    /// would have left it for the user with the gate's reason.
    BlockMerge,
}

impl DryRunAction {
    pub fn as_str(self) -> &'static str {
        match self {
            DryRunAction::ConsiderAutoPromote => "consider-auto-promote",
            DryRunAction::Merge => "merge",
            DryRunAction::BlockMerge => "block-merge",
        }
    }

    /// Verb used in the user-facing `would have <verb> <task>` line.
    pub fn verb(self) -> &'static str {
        match self {
            DryRunAction::ConsiderAutoPromote => "considered auto-promoting",
            DryRunAction::Merge => "merged",
            DryRunAction::BlockMerge => "blocked merge of",
        }
    }
}

/// Run one non-publishing Zen pass for `project` and return every decision the
/// live loop would have made. Issue, board, PR, and branch state remain
/// unchanged; probes use transient isolated worktrees for accurate local
/// checks. Probes are best-effort: an error is surfaced as a `BlockMerge`
/// decision labelled `probe-failed` so the user still sees the task, rather
/// than silently dropping it.
///
/// The merge bar is **action-based**: for each task in a `handoff`-
/// category status, we look up the task's workflow and apply the bar
/// only when the workflow declares a `merge` action on an outgoing
/// transition from that status. A workflow with no `transitions:` block
/// at all (e.g., the migrated `default.yaml` on existing projects) falls
/// back to the legacy "Review fires the bar" semantic — see
/// [`Workflow::fires_merge_bar`]. Tasks in workflows whose transitions
/// explicitly *don't* declare merge (a pure-bookkeeping research
/// workflow, say) sit in their handoff status without ever tripping the
/// dry-run preview.
///
/// Iteration is by **category**, not by hardcoded [`Column::review()`]:
/// a custom workflow whose handoff status is named `QA` or
/// `Awaiting Sign-off` (instead of `Review`) trips the same bar.
pub fn dry_run_tick(project: &Project) -> Result<Vec<DryRunDecision>> {
    let mut decisions = Vec::new();

    // 1. Backlog scan — mechanical eligibility only. The orchestrator's
    //    judgment categories aren't simulated; we just surface what live
    //    Zen would *consider*.
    for task_id in mechanically_eligible(project)? {
        decisions.push(DryRunDecision {
            action: DryRunAction::ConsiderAutoPromote,
            task_id,
            detail: "mechanically-eligible".into(),
            explanation: "mechanically eligible (orchestrator judgment still needed)".into(),
        });
    }

    // 2. Handoff-category probes — action-based bar gated by the task's
    //    workflow. Filter is on the resolved workflow status's category
    //    rather than `Column::review()` so custom workflows with renamed
    //    handoff statuses still get probed. Handoff tasks are always open, so
    //    the open-only read is the right, cheap scope.
    for tf in open_board(project)? {
        let workflow = load_task_workflow(&project.name, &tf.task);
        let workflow_ref = workflow.as_ref();
        let status = workflow_ref.and_then(|w| resolve_task_status(&tf.task, w));
        let category = status
            .map(|s| s.category)
            .unwrap_or_else(|| tf.task.column.category());
        if category != StatusCategory::Handoff {
            continue;
        }
        let status_id = status
            .map(|s| s.id.as_str())
            .unwrap_or_else(|| tf.task.column.as_str());
        let fires_bar = workflow_ref
            .map(|w| w.fires_merge_bar(status_id))
            .unwrap_or(true);
        if !fires_bar {
            // Workflow explicitly declares transitions but none from this
            // status fire `merge` — skip silently. The task lives in this
            // workflow for bookkeeping only.
            continue;
        }
        let branch = branch::branch_name_for_task(project, workflow_ref, &tf.task)?;
        // Dry-run never fetches or rewrites the task ref. `AsIs` probes its
        // exact commit in a transient isolated worktree.
        match probe_in_workflow(project, workflow_ref, &tf.task, &branch, RebasePolicy::AsIs) {
            Ok(report) => {
                decisions.push(evaluate_probe(&tf.task.id, &report));
            }
            Err(e) => {
                // Don't let one bad probe silence the rest of the pass.
                // Surface it so the user knows the dry-run couldn't speak
                // to this task.
                decisions.push(DryRunDecision {
                    action: DryRunAction::BlockMerge,
                    task_id: tf.task.id.clone(),
                    detail: "probe-failed".into(),
                    explanation: format!("probe failed: {e}"),
                });
            }
        }
    }

    Ok(decisions)
}

/// Resolve which workflow status `task` currently lives in. Mirrors the
/// TUI's `resolve_task_status` (kanban.rs) so generic code can ask
/// "what status is this task in?" without assuming the task's column
/// is `Review` for a handoff-category resolution.
///
/// Resolution order:
///
/// 1. **Id match** — workflow declares a status whose `id` equals
///    `task.column.as_str()` (`backlog` / `todo` /
///    `in-progress` / `review` / `done`). Covers the default workflow
///    and any custom workflow that reuses the canonical ids.
/// 2. **Category match** — first status in the workflow whose category
///    equals `task.column.category()`. Lets a custom workflow that
///    renamed `Review` to `QA` still resolve to a handoff status.
/// 3. **None** — the workflow declares no compatible status. Callers
///    fall back to column-level metadata.
fn resolve_task_status<'w>(task: &Issue, workflow: &'w Workflow) -> Option<&'w WorkflowStatus> {
    let canonical = task.column.as_str();
    if let Some(s) = workflow.status(canonical) {
        return Some(s);
    }
    let cat = task.column.category();
    workflow.statuses.iter().find(|s| s.category == cat)
}

/// Best-effort load of a task's workflow definition. Returns `None`
/// when the workflow file can't be read or fails validation — the
/// caller should treat that as "fall back to project-level config".
/// Loading is best-effort because the dry-run loop runs against live
/// state, and a transient typo in a workflow YAML shouldn't kill the
/// whole preview pass for unrelated tasks.
fn load_task_workflow(project: &str, task: &Issue) -> Option<Workflow> {
    let project_yaml = shelbi_state::load_project(project).ok()?;
    shelbi_state::load_task_workflow(project, &project_yaml, task).ok()
}

/// Apply the default merge-conditions bar to a probe report. Returns a
/// `Merge` decision if every gate passes, a `BlockMerge` decision tagged
/// with the first failing gate otherwise.
///
/// Gate order matches the prompt template — first failure wins so the
/// user sees the same single reason live Zen would emit.
pub fn evaluate_probe(task_id: &str, report: &ProbeReport) -> DryRunDecision {
    if let Some(failed) = report.local_checks.iter().find(|c| c.exit_code != 0) {
        return DryRunDecision {
            action: DryRunAction::BlockMerge,
            task_id: task_id.to_string(),
            detail: "failed-checks".into(),
            explanation: format!(
                "local check failed: `{}` (exit {})",
                failed.command, failed.exit_code
            ),
        };
    }
    if report.rebase_conflict.conflicts {
        let files = if report.rebase_conflict.files.is_empty() {
            "(unknown files)".to_string()
        } else {
            report.rebase_conflict.files.join(",")
        };
        return DryRunDecision {
            action: DryRunAction::BlockMerge,
            task_id: task_id.to_string(),
            detail: "rebase-conflict".into(),
            explanation: format!("rebase conflict in: {files}"),
        };
    }
    if report.merge_conflict.conflicts {
        let files = if report.merge_conflict.files.is_empty() {
            "(unknown files)".to_string()
        } else {
            report.merge_conflict.files.join(",")
        };
        return DryRunDecision {
            action: DryRunAction::BlockMerge,
            task_id: task_id.to_string(),
            detail: "merge-conflict".into(),
            explanation: format!("merge conflict in: {files}"),
        };
    }
    // A stale-base / already-merged branch shows a small, clean, conflict-free
    // three-dot diff, so it slips past every size and conflict gate above. Its
    // content is already in the base by patch-id, so merging is a redundant
    // no-op (or a revert of already-landed work). Block it before the diff-size
    // gate, which would otherwise wave the misleadingly tiny diff through.
    if report.branch_divergence.already_merged {
        return DryRunDecision {
            action: DryRunAction::BlockMerge,
            task_id: task_id.to_string(),
            detail: "already-merged".into(),
            explanation: format!(
                "branch content already present in base by patch-id ({} of {} commit(s) \
                 already merged, {} behind base); merging would be a no-op or revert",
                report.branch_divergence.ahead_already_in_base,
                report.branch_divergence.ahead,
                report.branch_divergence.behind,
            ),
        };
    }
    let total_lines = report.diff_size.lines_added + report.diff_size.lines_removed;
    if report.diff_size.files > DRYRUN_MAX_DIFF_FILES || total_lines > DRYRUN_MAX_DIFF_LINES {
        return DryRunDecision {
            action: DryRunAction::BlockMerge,
            task_id: task_id.to_string(),
            detail: "diff-too-large".into(),
            explanation: format!(
                "diff too large ({} files / {} lines; max {} files / {} lines)",
                report.diff_size.files, total_lines, DRYRUN_MAX_DIFF_FILES, DRYRUN_MAX_DIFF_LINES,
            ),
        };
    }
    if !report.danger_paths.matched.is_empty() {
        return DryRunDecision {
            action: DryRunAction::BlockMerge,
            task_id: task_id.to_string(),
            detail: "danger-path".into(),
            explanation: format!(
                "danger paths touched: {}",
                report.danger_paths.matched.join(",")
            ),
        };
    }
    DryRunDecision {
        action: DryRunAction::Merge,
        task_id: task_id.to_string(),
        detail: "all-gates-passed".into(),
        explanation: format!(
            "all gates passed (checks ok, no conflict, {} files / {} lines, no danger paths)",
            report.diff_size.files, total_lines
        ),
    }
}

#[cfg(test)]
mod dry_run_tests {
    use super::*;

    fn ok_report() -> ProbeReport {
        ProbeReport {
            on_github: true,
            repository_id: "R_test".into(),
            repository: "github.com/example/repo".into(),
            base_branch: "main".into(),
            base_sha: "basebeef".into(),
            integration_sha: Some("integrationbeef".into()),
            head_sha: "deadbeef".into(),
            published_head_sha: "deadbeef".into(),
            local_checks: vec![LocalCheck {
                command: "cargo test".into(),
                exit_code: 0,
                duration_ms: 100,
                output_tail: String::new(),
            }],
            merge_conflict: ConflictProbe::default(),
            rebase_conflict: ConflictProbe::default(),
            diff_size: DiffSize {
                files: 3,
                lines_added: 40,
                lines_removed: 5,
            },
            branch_divergence: BranchDivergence {
                ahead: 1,
                behind: 0,
                ahead_already_in_base: 0,
                already_merged: false,
            },
            danger_paths: DangerPaths::default(),
        }
    }

    #[test]
    fn clean_probe_yields_merge_decision() {
        let d = evaluate_probe("t", &ok_report());
        assert_eq!(d.action, DryRunAction::Merge);
        assert_eq!(d.task_id, "t");
        assert!(d.explanation.contains("all gates passed"));
    }

    #[test]
    fn failing_check_blocks_merge_with_check_detail() {
        let mut r = ok_report();
        r.local_checks[0].exit_code = 7;
        let d = evaluate_probe("t", &r);
        assert_eq!(d.action, DryRunAction::BlockMerge);
        assert_eq!(d.detail, "failed-checks");
        assert!(d.explanation.contains("cargo test"));
        assert!(d.explanation.contains("exit 7"));
    }

    #[test]
    fn merge_conflict_blocks_merge_with_files() {
        let mut r = ok_report();
        r.merge_conflict = ConflictProbe {
            conflicts: true,
            files: vec!["src/a.rs".into(), "src/b.rs".into()],
        };
        let d = evaluate_probe("t", &r);
        assert_eq!(d.action, DryRunAction::BlockMerge);
        assert_eq!(d.detail, "merge-conflict");
        assert!(d.explanation.contains("src/a.rs"));
        assert!(d.explanation.contains("src/b.rs"));
    }

    #[test]
    fn rebase_conflict_blocks_merge_with_files() {
        let mut r = ok_report();
        r.rebase_conflict = ConflictProbe {
            conflicts: true,
            files: vec!["src/lib.rs".into()],
        };
        let d = evaluate_probe("t", &r);
        assert_eq!(d.action, DryRunAction::BlockMerge);
        assert_eq!(d.detail, "rebase-conflict");
        assert!(d.explanation.contains("src/lib.rs"));
    }

    #[test]
    fn rebase_conflict_outranks_merge_conflict() {
        // A rebase that couldn't even complete is the more fundamental
        // blocker — surface it before the (now meaningless) merge-tree probe.
        let mut r = ok_report();
        r.rebase_conflict.conflicts = true;
        r.merge_conflict.conflicts = true;
        let d = evaluate_probe("t", &r);
        assert_eq!(d.detail, "rebase-conflict");
    }

    #[test]
    fn oversize_diff_blocks_merge() {
        let mut r = ok_report();
        r.diff_size.files = DRYRUN_MAX_DIFF_FILES + 1;
        let d = evaluate_probe("t", &r);
        assert_eq!(d.action, DryRunAction::BlockMerge);
        assert_eq!(d.detail, "diff-too-large");

        let mut r = ok_report();
        r.diff_size.lines_added = DRYRUN_MAX_DIFF_LINES + 1;
        let d = evaluate_probe("t", &r);
        assert_eq!(d.action, DryRunAction::BlockMerge);
        assert_eq!(d.detail, "diff-too-large");
    }

    #[test]
    fn danger_path_match_blocks_merge() {
        let mut r = ok_report();
        r.danger_paths.matched = vec![".github/workflows/ci.yml".into()];
        let d = evaluate_probe("t", &r);
        assert_eq!(d.action, DryRunAction::BlockMerge);
        assert_eq!(d.detail, "danger-path");
        assert!(d.explanation.contains(".github/workflows/ci.yml"));
    }

    #[test]
    fn already_merged_branch_blocks_merge_despite_tiny_clean_diff() {
        // The stale-base signature: a small, conflict-free diff whose content
        // is already in the base by patch-id. It must not merge even though it
        // sails past every size and conflict gate.
        let mut r = ok_report();
        r.diff_size = DiffSize {
            files: 1,
            lines_added: 1,
            lines_removed: 0,
        };
        r.branch_divergence = BranchDivergence {
            ahead: 1,
            behind: 7,
            ahead_already_in_base: 1,
            already_merged: true,
        };
        let d = evaluate_probe("t", &r);
        assert_eq!(d.action, DryRunAction::BlockMerge);
        assert_eq!(d.detail, "already-merged");
        assert!(d.explanation.contains("already present in base"));
    }

    #[test]
    fn already_merged_outranks_diff_size_gate() {
        // A redundant branch that is also oversize must report the redundancy
        // first: "already merged" is the more fundamental reason not to land it.
        let mut r = ok_report();
        r.diff_size.files = DRYRUN_MAX_DIFF_FILES + 1;
        r.branch_divergence.already_merged = true;
        r.branch_divergence.ahead = 1;
        r.branch_divergence.ahead_already_in_base = 1;
        let d = evaluate_probe("t", &r);
        assert_eq!(d.detail, "already-merged");
    }

    #[test]
    fn first_failing_gate_wins() {
        // A report that fails on multiple gates is still labelled with
        // the first failure in prompt order (checks > conflict > diff
        // > danger).
        let mut r = ok_report();
        r.local_checks[0].exit_code = 1;
        r.merge_conflict.conflicts = true;
        r.diff_size.files = DRYRUN_MAX_DIFF_FILES + 1;
        let d = evaluate_probe("t", &r);
        assert_eq!(d.detail, "failed-checks");
    }

    #[test]
    fn decision_line_matches_spec_shape() {
        let d = DryRunDecision {
            action: DryRunAction::ConsiderAutoPromote,
            task_id: "fix-typo".into(),
            detail: "mechanically-eligible".into(),
            explanation: "mechanically eligible".into(),
        };
        assert_eq!(
            d.as_line(),
            "zen-dryrun: would have considered auto-promoting fix-typo because mechanically eligible"
        );
    }

    #[test]
    fn dedup_key_is_stable_across_identical_decisions() {
        let a = DryRunDecision {
            action: DryRunAction::Merge,
            task_id: "x".into(),
            detail: "all-gates-passed".into(),
            explanation: "irrelevant for dedup".into(),
        };
        let b = DryRunDecision {
            action: DryRunAction::Merge,
            task_id: "x".into(),
            detail: "all-gates-passed".into(),
            explanation: "wholly different prose".into(),
        };
        assert_eq!(a.dedup_key(), b.dedup_key());
    }

    fn workflow_with(name: &str, statuses: &[(&str, StatusCategory)]) -> Workflow {
        Workflow {
            name: name.into(),
            description: None,
            produces: None,
            requires: Vec::new(),
            statuses: statuses
                .iter()
                .map(|(n, c)| WorkflowStatus {
                    // Tests pass a single label; collapse it onto both
                    // id and name. resolve_task_status keys off id, so
                    // it has to match `task.column.as_str()`
                    // for the name-match branch — but the inputs here
                    // (`Backlog`, `Design`, `QA`, …) are deliberate
                    // mismatches against the canonical ids, leaving the
                    // category-fallback path as the one under test.
                    id: (*n).into(),
                    name: (*n).into(),
                    category: *c,
                    owner: shelbi_core::Owner::Agent,
                    agent: Some("orchestrator".into()),
                    tags: Vec::new(),
                })
                .collect(),
            initial_status: None,
            transitions: None,
            required_params: Vec::new(),
            git: None,
            zen: None,
            review: None,
            default_estimate: None,
            tracked: true,
        }
    }

    fn task_in_column(id: &str, column: Column) -> Issue {
        let now = chrono::Utc::now();
        Issue {
            id: id.into(),
            title: id.into(),
            column,
            priority: 0,
            assigned_to: None,
            workflow: None,
            branch: None,
            pr: None,
            depends_on: Vec::new(),
            prefers_machine: None,
            zen: None,
            launch: None,
            created_at: now,
            updated_at: now,
            params: std::collections::BTreeMap::new(),
        }
    }

    /// A task in `Column::review()` against the canonical default workflow
    /// resolves to the `Review` status — name match wins. The category
    /// readback is what the dry-run handoff filter keys off.
    #[test]
    fn resolve_status_name_match_picks_default_review() {
        let wf = shelbi_core::default_workflow();
        let t = task_in_column("t", Column::review());
        let s = resolve_task_status(&t, &wf).expect("default workflow declares Review");
        assert_eq!(s.name, "Review");
        assert_eq!(s.category, StatusCategory::Handoff);
    }

    /// A custom workflow that renames the handoff status (here `QA`)
    /// drops the `Review` name match but the category fallback still
    /// resolves a Handoff status — exactly the case the iterate-by-
    /// category change exists for.
    #[test]
    fn resolve_status_category_fallback_picks_renamed_handoff() {
        let wf = workflow_with(
            "design-review",
            &[
                ("Backlog", StatusCategory::Backlog),
                ("Design", StatusCategory::Active),
                ("QA", StatusCategory::Handoff),
                ("Done", StatusCategory::Done),
            ],
        );
        let t = task_in_column("t", Column::review());
        let s = resolve_task_status(&t, &wf).expect("category fallback should find QA");
        assert_eq!(s.name, "QA");
        assert_eq!(s.category, StatusCategory::Handoff);
    }

    /// A workflow that declares neither a `Review`-named status nor any
    /// handoff-category status returns `None`. Dry-run callers then
    /// fall back to `task.column.category()`, which is the legacy
    /// 5-column semantic.
    #[test]
    fn resolve_status_returns_none_when_workflow_has_no_match() {
        let wf = workflow_with(
            "research",
            &[
                ("Inbox", StatusCategory::Backlog),
                ("Reading", StatusCategory::Active),
                ("Shipped", StatusCategory::Done),
            ],
        );
        let t = task_in_column("t", Column::review());
        assert!(resolve_task_status(&t, &wf).is_none());
    }
}

#[cfg(test)]
mod result_probe_tests {
    use std::collections::BTreeMap;

    use shelbi_core::IssueResult;
    use shelbi_state::results::SavedResult;

    use super::*;

    fn issue(status: &str) -> Issue {
        let now = chrono::Utc::now();
        Issue {
            id: "plan-auth".into(),
            title: "Plan auth".into(),
            column: Column::from_status_id(status),
            priority: 0,
            assigned_to: Some("ws1".into()),
            workflow: Some("research".into()),
            branch: None,
            pr: None,
            depends_on: Vec::new(),
            prefers_machine: None,
            zen: None,
            launch: None,
            created_at: now,
            updated_at: now,
            params: BTreeMap::new(),
        }
    }

    fn saved(text: &str) -> SavedResult {
        SavedResult {
            round: 2,
            path: PathBuf::from("/state/results/plan-auth/2.md"),
            result: IssueResult::parse(text).unwrap(),
            workspace: Some("ws1".into()),
            saved_at: chrono::Utc::now(),
        }
    }

    fn workflow(extra: &str) -> Workflow {
        Workflow::from_yaml_str(&format!(
            "name: research\n\
             produces: result\n\
             statuses:\n\
             \x20 - {{ id: todo, category: ready, owner: agent, agent: orchestrator }}\n\
             \x20 - {{ id: in-progress, category: active, owner: agent, agent: developer }}\n\
             \x20 - {{ id: review, category: handoff, owner: user }}\n\
             \x20 - {{ id: done, category: done, owner: user }}\n\
             {extra}"
        ))
        .unwrap()
    }

    const DEPLOY_EDGE: &str = "transitions:\n  - { from: review, to: done, run: [./deploy.sh] }\n";

    #[test]
    fn a_succeeded_result_may_be_accepted_and_serializes_as_kind_result() {
        let r = saved("---\noutcome: succeeded\nlinks: [docs:Plans/auth.md]\n---\nWrote the auth plan.\n\nMore.\n");
        let report = result_probe_report(&workflow(""), &issue("review"), Some(&r));
        assert!(report.zen_may_accept, "{report:?}");
        assert_eq!(report.refusal, None);
        assert_eq!(report.round, Some(2));
        assert_eq!(report.summary.as_deref(), Some("Wrote the auth plan."));
        assert_eq!(report.accept_to.as_deref(), Some("done"));
        assert!(report.accept_run.is_empty());

        let json: serde_json::Value = serde_json::to_value(&report).unwrap();
        assert_eq!(json["kind"], "result");
        assert_eq!(json["outcome"], "succeeded");
        assert_eq!(json["links"][0], "docs:Plans/auth.md");
        assert_eq!(json["path"], "/state/results/plan-auth/2.md");
        assert_eq!(json["refusal"], serde_json::Value::Null);
    }

    #[test]
    fn zen_never_accepts_a_failed_or_partial_result_or_none() {
        let wf = workflow("");
        for (text, code) in [
            ("---\noutcome: failed\n---\nThe deploy failed.\n", "outcome-failed"),
            ("---\noutcome: partial\n---\nHalf the plan.\n", "outcome-partial"),
        ] {
            let r = saved(text);
            let report = result_probe_report(&wf, &issue("review"), Some(&r));
            assert!(!report.zen_may_accept, "{text}");
            assert_eq!(report.refusal.as_ref().map(|r| r.code), Some(code));
        }
        // Even an accept_run workflow never takes a failed result.
        let r = saved("---\noutcome: failed\n---\nNope.\n");
        let wf = workflow(&format!("{DEPLOY_EDGE}zen:\n  accept_run: true\n"));
        let report = result_probe_report(&wf, &issue("review"), Some(&r));
        assert_eq!(report.refusal.map(|r| r.code), Some("outcome-failed"));

        let report = result_probe_report(&workflow(""), &issue("review"), None);
        assert!(!report.zen_may_accept);
        assert_eq!(report.refusal.map(|r| r.code), Some("no-result"));
        assert_eq!(report.outcome, None);
        assert_eq!(report.kind, "result");
    }

    #[test]
    fn a_run_edge_needs_the_workflows_permission() {
        let r = saved("Deploy plan checked.\n");
        let report = result_probe_report(&workflow(DEPLOY_EDGE), &issue("review"), Some(&r));
        assert!(!report.zen_may_accept);
        assert_eq!(report.accept_run, vec!["./deploy.sh".to_string()]);
        let refusal = report.refusal.expect("refusal");
        assert_eq!(refusal.code, "run-not-allowed");
        assert!(refusal.detail.contains("accept_run: true"), "{}", refusal.detail);

        let allowed = workflow(&format!("{DEPLOY_EDGE}zen:\n  accept_run: true\n"));
        let report = result_probe_report(&allowed, &issue("review"), Some(&r));
        assert!(report.zen_may_accept, "{report:?}");
        assert_eq!(report.accept_run, vec!["./deploy.sh".to_string()]);

        // The edge is the issue's own: from another status nothing runs.
        let report = result_probe_report(&workflow(DEPLOY_EDGE), &issue("in-progress"), Some(&r));
        assert!(report.zen_may_accept, "{report:?}");
        assert!(report.accept_run.is_empty());
    }

    #[test]
    fn a_workflow_with_no_done_status_has_nothing_to_accept_into() {
        let wf = Workflow::from_yaml_str(
            "name: research\nproduces: result\nstatuses:\n  - { id: review, category: handoff, owner: user }\n",
        )
        .unwrap();
        let r = saved("Done.\n");
        let report = result_probe_report(&wf, &issue("review"), Some(&r));
        assert_eq!(report.accept_to, None);
        assert_eq!(report.refusal.map(|r| r.code), Some("no-done-status"));
    }
}
