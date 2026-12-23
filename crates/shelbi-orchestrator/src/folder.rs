//! Workspaces in a project with No Git (`git.host: none`).
//!
//! One workspace, the folder workspace ([`Project::folder_workspace`]), works
//! directly in the project's folder and takes every issue that changes files.
//! The others work in scratch directories of their own
//! (`<folder>/.shelbi/wt/<name>`) and take `produces: result` issues, which
//! hand off a written result and change nothing. There is no way to sync a
//! plain folder to another machine, so every workspace is local.
//!
//! The folder is the user's. Nothing here deletes, cleans, resets or
//! overwrites it: what Shelbi adds to it for the agent (its hooks in
//! `.claude/settings.local.json`, mounted skills) is recorded in the folder's
//! [footprint](footprint) and taken out again, exactly, when the workspace is
//! removed.

use std::path::Path;

use shelbi_core::pool::{ShelbiDir, WorkspaceDir};
use shelbi_core::{Error, Host, Produces, Project, Result, WorkspaceSpec};

pub(crate) mod footprint;

/// What a project with No Git says when something asks for another machine.
pub const NO_GIT_REMOTE: &str = "This project has no Git repository, so other machines can't get its files.";

/// Whether `task_id`'s workflow says `produces: result`, so it can run in any
/// workspace of a project with No Git. An issue or workflow that can't be
/// read counts as one that changes files, which only the folder workspace
/// takes.
fn hands_off_a_result(project: &Project, task_id: &str) -> bool {
    let Some(tf) = shelbi_state::issue_store_for_project(project)
        .ok()
        .and_then(|store| store.get(task_id).ok().flatten())
    else {
        return false;
    };
    shelbi_state::load_task_workflow(&project.name, project, &tf.task)
        .is_ok_and(|w| w.produces == Some(Produces::Result))
}

/// Refuse to start `task_id` on `workspace` when, in a project with No Git,
/// that workspace can't take it: it's on another machine, or the issue
/// changes files and the workspace isn't the folder workspace. A second issue
/// that changes files waits for the folder workspace the way any issue waits
/// for a busy workspace. Projects with Git are never refused here.
pub(crate) fn require_admission(project: &Project, workspace: &WorkspaceSpec, task_id: &str) -> Result<()> {
    if !project.no_git() {
        return Ok(());
    }
    let local = project
        .machine(&workspace.machine)
        .is_some_and(|m| m.host().is_local());
    if !local {
        return Err(Error::Other(format!(
            "can't start `{task_id}` on `{}`: it's on machine `{}`. {NO_GIT_REMOTE}",
            workspace.name, workspace.machine
        )));
    }
    if hands_off_a_result(project, task_id) {
        return Ok(());
    }
    match project.folder_workspace() {
        Some(f) if f.name == workspace.name => Ok(()),
        Some(f) => Err(Error::Other(format!(
            "can't start `{task_id}` on `{ws}`: it changes files, and project `{p}` has no Git, so \
             only workspace `{f}` works in its folder. Start it on `{f}`, which takes one issue at \
             a time. Issues whose workflow says `produces: result` run on any workspace.",
            ws = workspace.name,
            p = project.name,
            f = f.name,
        ))),
        None => Err(Error::Other(format!(
            "can't start `{task_id}`: project `{}` has no Git, and none of its workspaces can work \
             in its folder. Add a workspace on this machine, then start it there.",
            project.name
        ))),
    }
}

/// [`require_admission`] for a load onto `workspace` (a review slot or an
/// agent-owned gate). A review slot serves a branch, and with No Git there is
/// none: the changes are already in the folder.
pub(crate) fn require_load(project: &Project, workspace: &WorkspaceSpec, task_id: &str) -> Result<()> {
    if project.no_git() && project.effective_tags(workspace).contains(shelbi_core::pool::REVIEW_TAG) {
        return Err(Error::Other(format!(
            "can't load `{task_id}` onto review workspace `{}`: project `{}` has no Git, so there's \
             no branch to serve. Its changes are already in the project's folder.",
            workspace.name, project.name
        )));
    }
    require_admission(project, workspace, task_id)
}

/// Make `dir` (a scratch directory, or the folder workspace's) exist. A No Git
/// workspace has nothing to check out: this is the whole of its sync.
pub(crate) fn ensure_scratch(host: &Host, dir: &ShelbiDir) -> Result<()> {
    let path = dir.path().to_string_lossy().into_owned();
    let out = shelbi_ssh::run(host, ["mkdir", "-p", &path]).map_err(Error::Io)?;
    if !out.status.success() {
        return Err(Error::Command {
            cmd: format!("mkdir -p {path}"),
            status: out.status.to_string(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        });
    }
    Ok(())
}

/// Delete a workspace directory Shelbi made. Takes only a [`ShelbiDir`], so a
/// project's folder can't be passed to it. Best-effort, like the `rm -rf` it
/// replaces: callers that need the directory gone check afterwards.
pub(crate) fn remove_shelbi_dir(host: &Host, dir: &ShelbiDir) {
    let path = dir.path().to_string_lossy().into_owned();
    let _ = shelbi_ssh::run(host, ["rm", "-rf", &path]);
}

/// [`remove_shelbi_dir`] over a connection of its own, for the callers that
/// clear a worktree while a shared SSH master may be wedged.
pub(crate) fn remove_shelbi_dir_no_multiplex(host: &Host, dir: &ShelbiDir) {
    let path = dir.path().to_string_lossy().into_owned();
    let _ = shelbi_ssh::run_no_multiplex(host, ["rm", "-rf", &path]);
}

/// Take what Shelbi added to `machine`'s folder back out of it
/// ([`footprint::remove`]), now that `workspace` is being removed. The folder
/// itself is never deleted.
///
/// This doesn't depend on the project still having No Git: the Code host can
/// be changed while the footprint is there, and the hooks in the user's
/// settings have to come out all the same. It stays only while another
/// workspace is the folder workspace of that folder.
pub(crate) fn clear_folder(
    project: &Project,
    machine: &shelbi_core::Machine,
    workspace: &WorkspaceSpec,
) -> Result<()> {
    let folder = &machine.work_dir;
    let is_folder_workspace = shelbi_core::pool::workspace_dir(project, machine, workspace).folder().is_some();
    if !machine.host().is_local() || !(is_folder_workspace || footprint::exists(folder)) {
        return Ok(());
    }
    let still_used = project
        .folder_workspace()
        .filter(|w| w.name != workspace.name)
        .and_then(|w| project.machine(&w.machine))
        .is_some_and(|m| m.work_dir == *folder);
    if still_used {
        return Ok(());
    }
    footprint::remove(folder)?;
    remove_empty_shelbi_dirs(folder);
    Ok(())
}

/// Remove a No Git workspace: take Shelbi's additions back out of the folder
/// ([`clear_folder`]), then delete the workspace's own directory.
pub(crate) fn remove_workspace(
    project: &Project,
    machine: &shelbi_core::Machine,
    workspace: &WorkspaceSpec,
) -> Result<()> {
    let host = machine.host();
    clear_folder(project, machine, workspace)?;
    remove_shelbi_dir(&host, &ShelbiDir::of(machine, workspace));
    if host.is_local() {
        remove_empty_shelbi_dirs(&machine.work_dir);
    }
    Ok(())
}

/// Remove the folder's `.shelbi/wt/` and `.shelbi/` when nothing is in them:
/// they were made for the workspaces. A project's own config keeps `.shelbi/`.
fn remove_empty_shelbi_dirs(folder: &Path) {
    let shelbi = folder.join(".shelbi");
    let _ = std::fs::remove_dir(shelbi.join("wt"));
    let _ = std::fs::remove_dir(shelbi);
}

/// List what the folder holds as `task_id` starts or is handed off, when
/// `workspace` is the folder workspace (`shelbi_state::folder_listing`). The
/// review shows what differs ([`review`]). Shelbi's own additions to the folder
/// aren't listed. Best-effort: a listing that can't be saved never holds up the
/// issue.
pub(crate) fn record_listing(
    project: &Project,
    workspace: &WorkspaceSpec,
    machine: &shelbi_core::Machine,
    task_id: &str,
    moment: shelbi_state::folder_listing::Moment,
) {
    use shelbi_state::folder_listing::{self as listing, Moment};
    if project.folder_workspace().is_none_or(|f| f.name != workspace.name) || !machine.host().is_local() {
        return;
    }
    let folder = &machine.work_dir;
    let scan = || {
        let ours: Vec<String> = footprint::recorded(folder).into_iter().filter(|r| !r.ends_with('/')).collect();
        let skip = |path: &str| {
            path == crate::workspace::WORKTREE_SETTINGS_LOCAL_REL
                || ours.iter().any(|r| path == r || path.strip_prefix(r.as_str()).is_some_and(|rest| rest.starts_with('/')))
        };
        let taken = listing::scan(folder, &skip);
        if taken.gave_up {
            tracing::info!(project = %project.name, task = task_id, "the folder has more than {} files, so it isn't listed", listing::MAX_FILES);
        }
        taken
    };
    let saved = match moment {
        Moment::Start => listing::begin(&project.name, task_id, scan),
        Moment::Handoff => listing::finish(&project.name, task_id, scan),
    };
    if let Err(e) = saved {
        tracing::warn!(project = %project.name, task = task_id, error = %e, "saving the folder listing failed");
    }
}

/// What `task_id` had changed in the folder at its latest handoff. `None` when
/// nothing was recorded, or what was can't be read.
pub(crate) fn changes(project: &Project, task_id: &str) -> Option<shelbi_state::folder_listing::FolderChanges> {
    shelbi_state::folder_listing::load_changes(&project.name, task_id).unwrap_or_else(|e| {
        tracing::warn!(project = %project.name, task = task_id, error = %e, "couldn't read what the issue changed in the folder");
        None
    })
}

/// The changed files the review of `task_id` shows, in a project with No Git.
/// An issue that hands off a result isn't meant to change any, so its review
/// has them only when it did, or when the folder was too big to tell
/// (`expected` is false).
pub(crate) fn review(project: &Project, task_id: &str, expected: bool) -> Option<shelbi_app::source::FolderReview> {
    if !project.no_git() {
        return None;
    }
    // The folder workspace may have been removed since: the folder is there.
    let machine = project
        .folder_workspace()
        .and_then(|w| project.machine(&w.machine))
        .or_else(|| project.machines.iter().find(|m| m.host().is_local()))?;
    let changes = changes(project, task_id);
    if !expected && !changes.as_ref().is_some_and(|c| c.total > 0 || c.gave_up) {
        return None;
    }
    Some(shelbi_app::source::FolderReview {
        path: machine.work_dir.to_string_lossy().into_owned(),
        label: shelbi_app::settings::summary::display_path(&machine.work_dir),
        changes,
    })
}

/// The directory an agent works in, by who owns what is in it. Everything that
/// deploys into one (hook wiring, mounted skills) takes this instead of a path,
/// so it can't treat the user's folder as a worktree.
///
/// Which one it is comes from the project and the workspace
/// ([`AgentDir::of`]), never from what is on disk: a No Git project's folder
/// can hold a `.git` (the user chose No Git for a repository, or ran `git
/// init` in it later) and is the user's all the same.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AgentDir<'a> {
    /// A worktree of a project with Git, on any machine. Git says what is the
    /// user's: what it tracks.
    Checkout(&'a Path),
    /// A No Git project's own folder, always on this machine. Everything in it
    /// is the user's, except what the [footprint] says Shelbi made and is still
    /// as Shelbi made it. No git runs in it.
    Folder(&'a Path),
    /// A directory of Shelbi's with no Git to ask: a No Git project's scratch
    /// directory, or its orchestrator's directory. Nothing in it is the user's,
    /// and no git runs in it, since git would answer for a repository around it.
    Scratch(&'a Path),
}

impl<'a> AgentDir<'a> {
    /// Where the agent of the workspace at `dir` works.
    pub(crate) fn of(project: &Project, dir: &'a WorkspaceDir) -> Self {
        match dir {
            WorkspaceDir::Folder { folder, .. } => AgentDir::Folder(folder),
            WorkspaceDir::Worktree(own) if project.no_git() => AgentDir::Scratch(own.path()),
            WorkspaceDir::Worktree(own) => AgentDir::Checkout(own.path()),
        }
    }

    /// `workdir`, where project `name`'s orchestrator runs. A project that
    /// can't be read counts as one with Git.
    pub(crate) fn orchestrators(name: &str, workdir: &'a Path) -> Self {
        if shelbi_state::load_project(name).is_ok_and(|p| p.no_git()) {
            AgentDir::Scratch(workdir)
        } else {
            AgentDir::Checkout(workdir)
        }
    }

    pub(crate) fn path(&self) -> &'a Path {
        match *self {
            AgentDir::Checkout(p) | AgentDir::Folder(p) | AgentDir::Scratch(p) => p,
        }
    }

    /// Whether the entry at `rel` is the user's, so Shelbi must leave it as it
    /// is.
    pub(crate) fn is_users(&self, host: &Host, rel: &str) -> bool {
        match *self {
            AgentDir::Checkout(dir) => crate::workspace::git_tracks_path(host, dir, rel),
            AgentDir::Folder(dir) => footprint::is_users(dir, rel),
            AgentDir::Scratch(_) => false,
        }
    }

    /// Record that Shelbi just made the entry at `rel`, as it is now.
    pub(crate) fn record(&self, rel: &str) -> Result<()> {
        match *self {
            AgentDir::Folder(dir) => footprint::record(dir, rel),
            AgentDir::Checkout(_) | AgentDir::Scratch(_) => Ok(()),
        }
    }

    /// Record that the entry at `rel` isn't Shelbi's any more: it was removed,
    /// or the user has put their own there.
    pub(crate) fn forget(&self, rel: &str) -> Result<()> {
        match *self {
            AgentDir::Folder(dir) => footprint::forget(dir, rel),
            AgentDir::Checkout(_) | AgentDir::Scratch(_) => Ok(()),
        }
    }

    /// About to make directory `rel` (and its parents): record the ones that
    /// aren't there yet.
    pub(crate) fn note_dirs(&self, rel: &str) -> Result<()> {
        match *self {
            AgentDir::Folder(dir) => footprint::note_dirs(dir, rel),
            AgentDir::Checkout(_) | AgentDir::Scratch(_) => Ok(()),
        }
    }

    /// About to write Shelbi's hooks into `.claude/settings.local.json`: keep
    /// the user's own file so it can be put back.
    pub(crate) fn keep_users_settings(&self) -> Result<()> {
        match *self {
            AgentDir::Folder(dir) => footprint::keep_users_settings(dir),
            AgentDir::Checkout(_) | AgentDir::Scratch(_) => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests;
