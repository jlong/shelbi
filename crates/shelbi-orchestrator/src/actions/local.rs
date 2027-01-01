//! The workflow actions for a project with no remote: merging, the rebase
//! guard, and restacking with plain git against the hub checkout's own refs.
//!
//! A project that isn't on GitHub ([`shelbi_state::git_host`]) merges in the
//! hub checkout. With an `origin` (a GitLab remote, a bare repository on a
//! server) that is the hub-side path in the parent module: fetch, merge in a
//! throwaway worktree, push. With no remote at all there is nothing to fetch
//! from or push to, so the branch is read from `refs/heads/<branch>` (the
//! local workspaces share the hub's repository, so their branches are already
//! there) and the result moves `refs/heads/<target>`.
//!
//! The merge itself still runs in a throwaway worktree detached at the
//! target, so two merges at once can't interleave git state. Moving the
//! target afterwards is the one place the local checkouts are touched: when a
//! checkout has the target checked out (the hub's usually has `main`), it is
//! fast-forwarded there with `git merge --ff-only`, which updates its files
//! and refuses rather than overwrite local changes; otherwise the ref moves
//! with a compare-and-swap `git update-ref`, so a concurrent move is refused
//! instead of lost.

use shelbi_core::{validate_branch, Error, Host, Issue, MergeStrategy, Project, Result};

use super::{
    check_reviewed, checked_landing, is_ancestor, merge_into_worktree, reviewed_landing, rev_parse_commit, run_capture_stdout,
    run_in_dir, run_or_command_err, tree_of, unique_temp_worktree_path, workspace_holding_branch,
    worktree_head, HubMerge, RestackOutcome,
};
use crate::git::locate_hub_workdir;
use crate::zen_flow::GitLandingPin;

fn heads(branch: &str) -> String {
    format!("refs/heads/{branch}")
}

/// Squash- or merge-integrate `branch` into `target` using only the hub
/// checkout's local refs: the no-remote counterpart of `merge_hub_side`.
///
/// Same steps and the same outcomes: a branch with nothing beyond the target
/// is [`HubMerge::AlreadyIntegrated`]; a branch cut from the wrong base is
/// rebased onto the target first (or refused with
/// [`Error::RebaseConflict`] when that conflicts); a squash that stages
/// nothing is already integrated; otherwise the merge commit lands on
/// `target` and its SHA comes back.
///
/// Under a `pin` it merges the commit compared with the pin, and a branch that
/// has to be rebased first is rebased only for the merge: its ref stays.
#[allow(clippy::too_many_arguments)]
pub(super) fn merge(
    host: &Host,
    wt: &str,
    branch: &str,
    target: &str,
    strategy: MergeStrategy,
    task_id: &str,
    pin: Option<&GitLandingPin>,
    reviewed: Option<&str>,
) -> Result<HubMerge> {
    let Some(branch_tip) = rev_parse_commit(host, wt, &heads(branch))? else {
        return Err(Error::Other(format!(
            "branch `{branch}` isn't in the hub checkout {wt}. This project has no git \
             remote, so only branches made by its local workspaces can be merged"
        )));
    };
    let Some(target_tip) = rev_parse_commit(host, wt, &heads(target))? else {
        return Err(Error::Other(format!(
            "base branch `{target}` doesn't exist in the hub checkout {wt}"
        )));
    };

    // Held to the reviewed commit: the tip read once above is the one checked
    // and the one merged.
    if let Some(reviewed) = reviewed {
        check_reviewed(branch, &branch_tip, reviewed)?;
    }
    let source = if let Some(pin) = pin {
        match checked_landing(host, wt, branch, &branch_tip, target, &target_tip, task_id, pin)? {
            Some(source) => source,
            None => return Ok(HubMerge::AlreadyIntegrated),
        }
    } else if reviewed.is_some() {
        match reviewed_landing(host, wt, branch, &branch_tip, target, &target_tip, task_id)? {
            Some(source) => source,
            None => return Ok(HubMerge::AlreadyIntegrated),
        }
    } else {
        let ahead = run_capture_stdout(
            host,
            wt,
            &["git", "rev-list", "--count", &format!("{}..{}", heads(target), heads(branch))],
        )?;
        if ahead.trim() == "0" || content_already_in(host, wt, &heads(branch), &target_tip) {
            return Ok(HubMerge::AlreadyIntegrated);
        }
        ensure_branch_descends_from_target(host, wt, branch, target, &target_tip, task_id)?;
        heads(branch)
    };

    let tmp_path = unique_temp_worktree_path("merge", task_id);
    let _ = std::fs::remove_dir_all(&tmp_path);
    let tmp = tmp_path.to_string_lossy().into_owned();
    run_or_command_err(
        host,
        wt,
        &["git", "worktree", "add", "--detach", &tmp, &target_tip],
        || format!("git -C {wt} worktree add --detach {tmp} {target_tip}"),
    )?;

    let merged = merge_into_worktree(host, &tmp, &source, &target_tip, branch, strategy, task_id)
        .and_then(|merged| {
            if let Some(pin) = pin {
                pin.check_result(branch, &tree_of(host, &tmp, "HEAD")?)?;
            }
            merged.then(|| worktree_head(host, &tmp)).transpose()
        });

    let _ = run_in_dir(host, wt, &["git", "worktree", "remove", "--force", &tmp]);
    let _ = std::fs::remove_dir_all(&tmp_path);

    let Some(sha) = merged? else {
        return Ok(HubMerge::AlreadyIntegrated);
    };
    advance_target(host, wt, target, &target_tip, &sha)?;
    Ok(HubMerge::Merged(sha))
}

/// Whether `source`'s changes are already in `target_tip` under other
/// commits (an earlier squash): merging it in changes no file. Checked
/// before the ancestry guard, whose rebase would replay a squashed
/// branch's commits one by one and can conflict on the way to nothing.
/// A git too old for `merge-tree --write-tree` (before 2.38) answers no,
/// and the merge goes on as before.
pub(super) fn content_already_in(host: &Host, wt: &str, source: &str, target_tip: &str) -> bool {
    let Ok(out) = run_in_dir(host, wt, &["git", "merge-tree", "--write-tree", target_tip, source]) else {
        return false;
    };
    let merged = String::from_utf8_lossy(&out.stdout);
    let merged = merged.lines().next().unwrap_or("").trim();
    if !out.status.success() || merged.is_empty() {
        return false;
    }
    tree_of(host, wt, target_tip).is_ok_and(|tree| tree == merged)
}

/// The local twin of the hub-side ancestry guard: a branch that doesn't
/// descend from `target` is rebased onto it before the merge (so a squash
/// can't revert work already on the target), and refused when the rebase
/// conflicts. A branch some checkout has checked out can't be rewritten
/// under it, so it goes back to the worker the same way a conflict does.
fn ensure_branch_descends_from_target(
    host: &Host,
    wt: &str,
    branch: &str,
    target: &str,
    target_tip: &str,
    task_id: &str,
) -> Result<()> {
    if is_ancestor(host, wt, target_tip, &heads(branch))? {
        return Ok(());
    }
    if checked_out_in(host, wt, branch)?.is_some() {
        return Err(rebase_conflict(branch, target, target_tip));
    }
    let Some(old) = rev_parse_commit(host, wt, &heads(branch))? else {
        return Err(Error::Other(format!("branch `{branch}` vanished from {wt} mid-merge")));
    };
    let rebased = rebase_detached(host, wt, branch, &old, target, target_tip, task_id)?;

    update_ref(host, wt, branch, &old, &rebased)?;
    if !is_ancestor(host, wt, target_tip, &heads(branch))? {
        return Err(Error::Other(format!(
            "branch `{branch}` still does not descend from `{target}` after an auto-rebase; \
             refusing to merge it"
        )));
    }
    Ok(())
}

fn rebase_conflict(branch: &str, target: &str, target_tip: &str) -> Error {
    Error::RebaseConflict {
        branch: branch.to_string(),
        target: target.to_string(),
        target_tip: Some(target_tip.to_string()),
    }
}

/// Rebase `branch_tip` onto `target_tip` in a throwaway worktree and return
/// the new commit. No branch moves. [`Error::RebaseConflict`] when it conflicts.
pub(super) fn rebase_detached(
    host: &Host,
    wt: &str,
    branch: &str,
    branch_tip: &str,
    target: &str,
    target_tip: &str,
    task_id: &str,
) -> Result<String> {
    let tmp_path = unique_temp_worktree_path("merge-rebase", task_id);
    let _ = std::fs::remove_dir_all(&tmp_path);
    let tmp = tmp_path.to_string_lossy().into_owned();
    run_or_command_err(
        host,
        wt,
        &["git", "worktree", "add", "--detach", &tmp, branch_tip],
        || format!("git -C {wt} worktree add --detach {tmp} {branch_tip}"),
    )?;
    let rebased = (|| {
        let rebase = run_in_dir(host, &tmp, &["git", "rebase", target_tip])?;
        if !rebase.status.success() {
            let _ = run_in_dir(host, &tmp, &["git", "rebase", "--abort"]);
            return Err(rebase_conflict(branch, target, target_tip));
        }
        worktree_head(host, &tmp)
    })();
    let _ = run_in_dir(host, wt, &["git", "worktree", "remove", "--force", &tmp]);
    let _ = std::fs::remove_dir_all(&tmp_path);
    rebased
}

/// Move `target` from `old` to `new` (a descendant of it). Where a checkout
/// has `target` checked out, fast-forward it there so its files follow;
/// elsewhere, compare-and-swap the ref.
fn advance_target(host: &Host, wt: &str, target: &str, old: &str, new: &str) -> Result<()> {
    let Some(checkout) = checked_out_in(host, wt, target)? else {
        return update_ref(host, wt, target, old, new);
    };
    let out = run_in_dir(host, &checkout, &["git", "merge", "--ff-only", "--quiet", new])?;
    if !out.status.success() {
        return Err(Error::Command {
            cmd: format!("git -C {checkout} merge --ff-only {new}"),
            status: out.status.to_string(),
            stderr: format!(
                "{}\nThe merge commit {new} is ready, but `{target}` is checked out at {checkout} \
                 and couldn't be fast-forwarded to it. Commit or stash the changes there and \
                 move the issue again",
                String::from_utf8_lossy(&out.stderr).trim()
            ),
        });
    }
    Ok(())
}

/// `git update-ref refs/heads/<branch> <new> <old>`: refused if the branch
/// moved since `old` was read.
fn update_ref(host: &Host, wt: &str, branch: &str, old: &str, new: &str) -> Result<()> {
    let name = heads(branch);
    run_or_command_err(host, wt, &["git", "update-ref", &name, new, old], || {
        format!("git -C {wt} update-ref {name} {new} {old}")
    })
}

/// The checkout (the hub's or any linked worktree) that has `branch` checked
/// out, from `git worktree list --porcelain`.
pub(super) fn checked_out_in(host: &Host, wt: &str, branch: &str) -> Result<Option<String>> {
    let listing = run_capture_stdout(host, wt, &["git", "worktree", "list", "--porcelain"])?;
    Ok(checkout_holding(&listing, branch))
}

fn checkout_holding(listing: &str, branch: &str) -> Option<String> {
    let wanted = heads(branch);
    let mut path: Option<&str> = None;
    for line in listing.lines() {
        if let Some(p) = line.strip_prefix("worktree ") {
            path = Some(p);
        } else if line.strip_prefix("branch ") == Some(wanted.as_str()) {
            return path.map(str::to_string);
        }
    }
    None
}

/// [`super::restack`] for a project with no remote: rebase `child_task`'s
/// branch from `from_base` onto `onto` in the hub's own refs. The skips are
/// the remote version's, read locally: no branch, held by a workspace (or
/// checked out anywhere), a ref missing, already on `onto`, nothing beyond
/// `from_base`, a conflict. There is no PR to retarget.
pub(super) fn restack(
    project: &Project,
    child_task: &Issue,
    from_base: &str,
    onto_override: Option<&str>,
) -> Result<RestackOutcome> {
    let task_id = child_task.id.clone();
    let skip = |reason: String| {
        Ok(RestackOutcome::Skipped { task_id: child_task.id.clone(), reason })
    };
    let Some(child_branch) = child_task.branch.clone() else {
        return skip("no-branch".into());
    };
    validate_branch(&child_branch).map_err(|e| Error::Other(format!("task `{task_id}`: {e}")))?;
    if let Some(workspace_name) = workspace_holding_branch(project, &child_branch)? {
        return skip(format!("held-by-{workspace_name}"));
    }
    let onto = onto_override
        .map(str::to_string)
        .unwrap_or_else(|| project.base_branch().to_string());

    let (host, dir) = locate_hub_workdir(project)?;
    let wt = dir.to_string_lossy().into_owned();
    if checked_out_in(&host, &wt, &child_branch)?.is_some() {
        return skip("child-branch-checked-out".into());
    }
    let Some(child_tip) = rev_parse_commit(&host, &wt, &heads(&child_branch))? else {
        return skip("child-branch-not-in-hub".into());
    };
    let Some(from_tip) = rev_parse_commit(&host, &wt, &heads(from_base))? else {
        return skip(format!("from-base-not-in-hub:{from_base}"));
    };
    let Some(onto_tip) = rev_parse_commit(&host, &wt, &heads(&onto))? else {
        return Err(Error::Other(format!(
            "restack: target branch `{onto}` doesn't exist in the hub checkout {wt}"
        )));
    };
    if is_ancestor(&host, &wt, &onto_tip, &child_tip)? {
        return skip("already-restacked".into());
    }
    let ahead = run_capture_stdout(
        &host,
        &wt,
        &["git", "rev-list", "--count", &format!("{from_tip}..{child_tip}")],
    )?;
    if ahead.trim() == "0" {
        return skip("no-commits-beyond-from-base".into());
    }

    let tmp_path = unique_temp_worktree_path("restack", &task_id);
    let _ = std::fs::remove_dir_all(&tmp_path);
    let tmp = tmp_path.to_string_lossy().into_owned();
    run_or_command_err(
        &host,
        &wt,
        &["git", "worktree", "add", "--detach", &tmp, &child_tip],
        || format!("git -C {wt} worktree add --detach {tmp} {child_tip}"),
    )?;
    let rebased = (|| {
        let rebase = run_in_dir(&host, &tmp, &["git", "rebase", "--onto", &onto_tip, &from_tip])?;
        if !rebase.status.success() {
            let _ = run_in_dir(&host, &tmp, &["git", "rebase", "--abort"]);
            return Ok(None);
        }
        worktree_head(&host, &tmp).map(Some)
    })();
    let _ = run_in_dir(&host, &wt, &["git", "worktree", "remove", "--force", &tmp]);
    let _ = std::fs::remove_dir_all(&tmp_path);

    let Some(new_sha) = rebased? else {
        return skip("rebase-conflict".into());
    };
    update_ref(&host, &wt, &child_branch, &child_tip, &new_sha)?;
    Ok(RestackOutcome::Restacked {
        task_id,
        branch: child_branch,
        new_base: onto,
        sha: new_sha,
        retargeted_pr: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checkout_holding_reads_the_porcelain_listing() {
        let listing = "worktree /hub\nHEAD abc\nbranch refs/heads/main\n\n\
                       worktree /hub/.shelbi/wt/alpha\nHEAD def\nbranch refs/heads/me/task\n\n\
                       worktree /tmp/review\nHEAD 123\ndetached\n";
        assert_eq!(checkout_holding(listing, "main").as_deref(), Some("/hub"));
        assert_eq!(checkout_holding(listing, "me/task").as_deref(), Some("/hub/.shelbi/wt/alpha"));
        assert_eq!(checkout_holding(listing, "me"), None);
        assert_eq!(checkout_holding(listing, "other"), None);
    }
}
