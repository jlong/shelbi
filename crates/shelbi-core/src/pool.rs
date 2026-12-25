//! Planning a workspace pool change, without touching disk: the requests
//! and results the pool's lifecycle operations
//! (`shelbi_orchestrator::pool_admin`) take and return, the errors a form
//! shows, and the checks a form runs on its draft before it sends one.
//!
//! These are pure functions of a loaded [`Project`], so a client's form
//! state (`shelbi_app::workspace_form`, which can't depend on the
//! orchestrator) checks a draft exactly as the operation will; the operation
//! runs the same checks again against the config as it is when it runs.
//!
//! - A workspace's worktree is always `<machine.work_dir>/.shelbi/wt/<name>`
//!   ([`workspace_worktree`]); there's no per-workspace path.
//! - A workspace name is a valid task id, free in the project both exactly
//!   and by slug.
//! - Tags are trimmed, empties dropped, and exact duplicates removed; case is
//!   kept (`GPU` and `gpu` are different tags, as routing compares them). A
//!   tag can't contain whitespace or a comma ([`normalize_tags`]).
//! - An empty slot is `None` (the zero-based declaration-order index among
//!   the machine's workspaces); any `u32`, zero included, is an explicit slot
//!   ([`parse_slot`]).

use std::path::PathBuf;

use crate::{Machine, MachineKind, Project, WorkspaceSpec};

/// The form field a validation error belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum PoolField {
    Name,
    Machine,
    Tags,
    Slot,
    Kind,
    Host,
    WorkDir,
}

/// Why an operation was refused or failed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error, serde::Serialize, serde::Deserialize)]
pub enum PoolError {
    /// The request doesn't validate. `field` is the form field to mark, when
    /// there is one.
    #[error("{message}")]
    Invalid {
        field: Option<PoolField>,
        message: String,
    },
    /// The workspace or machine isn't declared (any more).
    #[error("{0}")]
    NotFound(String),
    /// The entry or the config changed since it was loaded. Nothing changed;
    /// reload and redo the edit.
    #[error("{0}")]
    Conflict(String),
    /// The workspace has an in-progress or review task.
    #[error("workspace `{workspace}` has an active task `{task}` — stop the workspace to release it first")]
    ActiveTask { workspace: String, task: String },
    /// The live state makes the change unsafe (a live session, work in the
    /// worktree a change could lose, a machine that can't be checked). The
    /// message says what to do.
    #[error("{0}")]
    Unsafe(String),
    /// The worktree's `.claude/settings.local.json` is user-authored and
    /// Shelbi won't merge its hooks in; `message` is the merge instruction.
    /// The workspace wasn't added; merge and retry.
    #[error("{message}")]
    HooksMergeRequired { workspace: String, message: String },
    /// Creating, moving or removing a worktree or session failed.
    #[error("{0}")]
    Provisioning(String),
    /// The config couldn't be written.
    #[error("{0}")]
    Persistence(String),
    /// The hub daemon runs a different version.
    #[error("{0}")]
    Version(String),
}

impl PoolError {
    pub fn invalid(field: PoolField, message: impl Into<String>) -> Self {
        PoolError::Invalid {
            field: Some(field),
            message: message.into(),
        }
    }
}

pub type Result<T, E = PoolError> = std::result::Result<T, E>;

// ---------------------------------------------------------------------------
// Requests and results

/// A new workspace. `machine: None` places it on the project's local machine.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct AddWorkspace {
    pub name: String,
    pub machine: Option<String>,
    /// As typed; normalized with [`normalize_tags`].
    pub tags: Vec<String>,
    pub slot: Option<u32>,
}

/// An edit of workspace `name`: every field as it should be afterwards.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct UpdateWorkspace {
    /// The workspace's current name.
    pub name: String,
    /// The workspace as the form loaded it; a different current value is a
    /// [`PoolError::Conflict`]. `None` skips the check.
    pub expected: Option<WorkspaceSpec>,
    pub new_name: String,
    pub machine: String,
    pub tags: Vec<String>,
    pub slot: Option<u32>,
}

/// Removing workspace `name`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct RemoveWorkspace {
    pub name: String,
    pub expected: Option<WorkspaceSpec>,
    /// Remove even with an active task or work at risk in the worktree.
    pub force: bool,
}

/// A machine's editable fields.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct MachineFields {
    pub name: String,
    pub kind: MachineKind,
    /// The SSH host; empty or `None` uses the machine name. Ignored for a
    /// local machine.
    pub host: Option<String>,
    /// The project's directory on the machine.
    pub work_dir: String,
    pub tags: Vec<String>,
}

/// An edit of machine `name`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct UpdateMachine {
    pub name: String,
    pub expected: Option<Machine>,
    pub fields: MachineFields,
}

/// What became of the hook wiring in the workspace's worktree.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum HooksOutcome {
    /// Nothing to wire: the project's runner isn't Claude Code, or the
    /// worktree didn't change.
    Skipped,
    Wired,
    /// Shelbi's hooks were merged into a user-authored
    /// `settings.local.json`, keeping the user's content. Recorded on
    /// `events.log`; callers say so.
    SelfHealed,
}

/// A workspace as now configured.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct WorkspaceChange {
    pub workspace: WorkspaceSpec,
    /// Its name before the change, when it was renamed.
    pub previous_name: Option<String>,
    /// Its machine before the change, when it moved.
    pub previous_machine: Option<String>,
    /// The effective `$SLOT` (the explicit slot, else the fallback index).
    pub slot: u32,
    /// `<machine.work_dir>/.shelbi/wt/<name>` on its machine.
    pub worktree: PathBuf,
    pub hooks: HooksOutcome,
    /// Things done or left that don't fail the change (an old worktree that
    /// couldn't be cleaned up).
    pub warnings: Vec<String>,
}

/// A removed workspace.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct WorkspaceRemoved {
    pub name: String,
    pub machine: String,
    pub warnings: Vec<String>,
}

/// A machine as now configured.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct MachineChange {
    pub machine: Machine,
    pub previous_name: Option<String>,
    /// The workspaces on the machine, in declaration order.
    pub workspaces: Vec<String>,
}


// ---------------------------------------------------------------------------
// Planning


/// Validate and resolve an [`AddWorkspace`] against `p` without touching
/// disk: an invalid name, an exact or slug collision with an existing
/// workspace, an unknown (or undefaultable) machine, and bad tags are
/// refused.
pub fn plan_workspace_add(p: &Project, req: &AddWorkspace) -> Result<WorkspaceSpec> {
    check_workspace_name(p, &req.name, None)?;
    let spec = WorkspaceSpec {
        name: req.name.clone(),
        machine: resolve_add_machine(p, req.machine.as_deref())?,
        tags: normalize_tags(&req.tags)?,
        slot: req.slot,
    };
    let mut all = p.workspaces.clone();
    all.push(spec.clone());
    with_workspaces(p, all)
        .validate_workspaces()
        .map_err(|e| PoolError::invalid(PoolField::Machine, e.to_string()))?;
    Ok(spec)
}

/// The machine for a new workspace: the named one, else the first local
/// machine.
pub fn resolve_add_machine(p: &Project, machine: Option<&str>) -> Result<String> {
    if let Some(name) = machine {
        let m = p
            .machine(name)
            .ok_or_else(|| PoolError::invalid(PoolField::Machine, format!("unknown machine `{name}`")))?;
        return Ok(m.name.clone());
    }
    p.machines
        .iter()
        .find(|m| m.host().is_local())
        .map(|m| m.name.clone())
        .ok_or_else(|| {
            PoolError::invalid(
                PoolField::Machine,
                "project declares no local machine to host the workspace",
            )
        })
}

/// Validate and resolve an [`UpdateWorkspace`] of `current` against `p`
/// without touching disk: an invalid or colliding new name, an unknown
/// machine, and bad tags are refused. A form checks its draft with this
/// before it sends the edit; `pool_admin::update_workspace` runs it again
/// against the config as it is then.
pub fn plan_workspace_update(p: &Project, current: &WorkspaceSpec, req: &UpdateWorkspace) -> Result<WorkspaceSpec> {
    if req.new_name != current.name {
        check_workspace_name(p, &req.new_name, Some(&current.name))?;
    }
    machine_of(p, &req.machine)
        .map_err(|_| PoolError::invalid(PoolField::Machine, format!("unknown machine `{}`", req.machine)))?;
    let spec = WorkspaceSpec {
        name: req.new_name.clone(),
        machine: req.machine.clone(),
        tags: normalize_tags(&req.tags)?,
        slot: req.slot,
    };
    with_replaced(p, &current.name, &spec)
        .validate_workspaces()
        .map_err(|e| PoolError::invalid(PoolField::Machine, e.to_string()))?;
    Ok(spec)
}

/// `p` with workspace `name` replaced by `spec`, in its place.
pub fn with_replaced(p: &Project, name: &str, spec: &WorkspaceSpec) -> Project {
    let replaced = p
        .workspaces
        .iter()
        .map(|w| if w.name == name { spec.clone() } else { w.clone() })
        .collect();
    with_workspaces(p, replaced)
}

// ---------------------------------------------------------------------------
// Field helpers

/// A string `ssh` takes as its destination: no whitespace or control
/// characters, and no leading `-` (which `ssh` would read as an option).
pub fn usable_ssh_host(h: &str) -> bool {
    !h.is_empty() && !h.starts_with('-') && !h.chars().any(|c| c.is_whitespace() || c.is_control())
}

/// Tags as entered → tags as stored: trimmed, empties dropped, exact
/// duplicates removed (first one kept), case unchanged. A tag with
/// whitespace or a comma inside is refused.
pub fn normalize_tags(input: &[String]) -> Result<Vec<String>> {
    let mut out: Vec<String> = Vec::new();
    for tag in input.iter().map(|t| t.trim()).filter(|t| !t.is_empty()) {
        if tag.chars().any(|c| c.is_whitespace() || c == ',' || c.is_control()) {
            return Err(PoolError::invalid(
                PoolField::Tags,
                format!("tag `{tag}` can't contain spaces or commas"),
            ));
        }
        if !out.iter().any(|t| t == tag) {
            out.push(tag.to_string());
        }
    }
    Ok(out)
}

/// A slot as typed: empty is `None` (automatic), otherwise a whole number
/// from 0 to `u32::MAX`.
pub fn parse_slot(input: &str) -> Result<Option<u32>> {
    let s = input.trim();
    if s.is_empty() {
        return Ok(None);
    }
    if !s.chars().all(|c| c.is_ascii_digit()) {
        return Err(PoolError::invalid(
            PoolField::Slot,
            "slot must be a whole number (0 or more), or empty for automatic",
        ));
    }
    s.parse::<u32>().map(Some).map_err(|_| {
        PoolError::invalid(
            PoolField::Slot,
            format!("slot `{s}` is too large (the largest is {})", u32::MAX),
        )
    })
}

/// The tag that marks a workspace as a review slot: excluded from dev
/// dispatch, and where a handed-off branch is loaded for the user to inspect.
pub const REVIEW_TAG: &str = "review";

/// The first dev-server port a review workspace is given when it's added
/// without a slot. A review slot's `slot:` IS its port: the workflow's
/// `review:` recipe substitutes it for `$SLOT` / `$PORT` and the review pane
/// gets it as `PORT`. The positional default
/// ([`Project::workspace_slot`]) is not used there, so a review workspace
/// with no explicit slot can't serve.
pub const REVIEW_PORT_BASE: u32 = 4310;

/// Whether the workspace `req` would add is a review slot: `review` among its
/// own tags or its machine's (the [effective tags](Project::effective_tags)).
pub fn adds_review_workspace(p: &Project, req: &AddWorkspace) -> bool {
    req.tags.iter().any(|t| t.trim() == REVIEW_TAG)
        || resolve_add_machine(p, req.machine.as_deref())
            .ok()
            .and_then(|m| p.machine(&m).map(|m| m.tags.iter().any(|t| t == REVIEW_TAG)))
            .unwrap_or(false)
}

/// The lowest port from [`REVIEW_PORT_BASE`] up that no slot in `taken`
/// already uses.
pub fn free_review_port(taken: &std::collections::BTreeSet<u32>) -> u32 {
    (REVIEW_PORT_BASE..)
        .find(|port| !taken.contains(port))
        .unwrap_or(REVIEW_PORT_BASE)
}

/// `name` is a valid workspace name, free in `p` (ignoring `except`, the
/// workspace being renamed) both exactly and by slug.
fn check_workspace_name(p: &Project, name: &str, except: Option<&str>) -> Result<()> {
    crate::validate_task_id(name)
        .map_err(|e| PoolError::invalid(PoolField::Name, format!("invalid workspace name `{name}`: {e}")))?;
    let slug = crate::normalize_project_name(name).map_err(|_| {
        PoolError::invalid(PoolField::Name, format!("workspace name `{name}` does not reduce to a valid slug"))
    })?;
    for w in p.workspaces.iter().filter(|w| Some(w.name.as_str()) != except) {
        if w.name == name {
            return Err(PoolError::invalid(PoolField::Name, format!("workspace `{name}` already exists")));
        }
        if crate::normalize_project_name(&w.name).is_ok_and(|s| s == slug) {
            return Err(PoolError::invalid(
                PoolField::Name,
                format!("workspace name `{name}` slug-collides with existing workspace `{}`", w.name),
            ));
        }
    }
    Ok(())
}


// ---------------------------------------------------------------------------
// Helpers

/// Where `workspace`'s worktree is on `machine`:
/// `<machine.work_dir>/.shelbi/wt/<name>`.
///
/// Written for the machine it is on: this one's separator here, `/` on one
/// reached over SSH. `Path::join` adds this machine's separator, so a Windows
/// hub would send a macOS or Linux machine `/srv/app\.shelbi\wt\alpha`, a
/// folder it doesn't have.
pub fn workspace_worktree(machine: &Machine, workspace: &WorkspaceSpec) -> PathBuf {
    let parts = [".shelbi", "wt", &workspace.name];
    if machine.host().is_local() {
        return parts.iter().fold(machine.work_dir.clone(), |path, part| path.join(part));
    }
    let mut path = machine.work_dir.clone().into_os_string();
    for part in parts {
        if !path.is_empty() && !path.to_string_lossy().ends_with('/') {
            path.push("/");
        }
        path.push(part);
    }
    path.into()
}

/// A directory Shelbi made for a workspace, and so the only kind of path a
/// workspace's teardown or repair may delete: `<machine.work_dir>/.shelbi/wt/
/// <name>` on the workspace's machine. A Git worktree, or with No Git a
/// scratch directory.
///
/// Its path is private, and the only ways to get one are [`ShelbiDir::of`]
/// and [`ShelbiDir::within`], which both give a path under the machine's
/// `.shelbi/wt/`. A No Git project's folder is the machine's `work_dir`
/// itself, which neither can give, so a function that takes a `ShelbiDir` can
/// never be handed the user's folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShelbiDir(PathBuf);

impl ShelbiDir {
    /// `workspace`'s directory on `machine`.
    pub fn of(machine: &Machine, workspace: &WorkspaceSpec) -> Self {
        ShelbiDir(workspace_worktree(machine, workspace))
    }

    /// `path`, when it is a workspace directory of `machine`: exactly
    /// `<work_dir>/.shelbi/wt/<one name>`. Anything else, the machine's
    /// `work_dir` included, is `None`.
    pub fn within(machine: &Machine, path: &std::path::Path) -> Option<Self> {
        Self::under(&machine.work_dir, path)
    }

    /// [`ShelbiDir::within`] for the machine whose `work_dir` is `work_dir`.
    pub fn under(work_dir: &std::path::Path, path: &std::path::Path) -> Option<Self> {
        use std::path::Component;
        let wt = work_dir.join(".shelbi").join("wt");
        let name = path.strip_prefix(&wt).ok()?;
        let mut parts = name.components();
        match (parts.next(), parts.next()) {
            (Some(Component::Normal(_)), None) => Some(ShelbiDir(path.to_path_buf())),
            _ => None,
        }
    }

    pub fn path(&self) -> &std::path::Path {
        &self.0
    }
}

/// Where a workspace's agent works, and what of that Shelbi owns.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkspaceDir {
    /// The workspace has a directory of its own: a Git worktree of the
    /// project, or in a project with No Git a scratch directory. The agent
    /// works in it, and all of it is Shelbi's.
    Worktree(ShelbiDir),
    /// The folder workspace of a project with No Git
    /// ([`Project::folder_workspace`]): the agent works in the project's
    /// folder, which is the user's and never deleted, cleaned or reset.
    /// Shelbi's own files for the workspace (its ready marker, result and
    /// messages) stay in `scratch`, inside the folder's `.shelbi/`.
    Folder { folder: PathBuf, scratch: ShelbiDir },
}

impl WorkspaceDir {
    /// The directory the agent starts in.
    pub fn cwd(&self) -> &std::path::Path {
        match self {
            WorkspaceDir::Worktree(dir) => dir.path(),
            WorkspaceDir::Folder { folder, .. } => folder,
        }
    }

    /// The workspace's own directory: everything in it is Shelbi's.
    pub fn own(&self) -> &ShelbiDir {
        match self {
            WorkspaceDir::Worktree(dir) => dir,
            WorkspaceDir::Folder { scratch, .. } => scratch,
        }
    }

    /// The project folder the agent works in, for the folder workspace.
    pub fn folder(&self) -> Option<&std::path::Path> {
        match self {
            WorkspaceDir::Worktree(_) => None,
            WorkspaceDir::Folder { folder, .. } => Some(folder),
        }
    }
}

/// Where `workspace` of `p`, on `machine`, works ([`WorkspaceDir`]).
pub fn workspace_dir(p: &Project, machine: &Machine, workspace: &WorkspaceSpec) -> WorkspaceDir {
    let own = ShelbiDir::of(machine, workspace);
    match p.folder_workspace() {
        Some(w) if w.name == workspace.name => WorkspaceDir::Folder {
            folder: machine.work_dir.clone(),
            scratch: own,
        },
        _ => WorkspaceDir::Worktree(own),
    }
}

/// `p` with its workspaces replaced by `workspaces`.
pub fn with_workspaces(p: &Project, workspaces: Vec<WorkspaceSpec>) -> Project {
    let mut c = p.clone();
    c.workspaces = workspaces;
    c
}

/// Machine `name` of `p`; a workspace naming an undeclared one is
/// [`PoolError::NotFound`].
pub fn machine_of<'a>(p: &'a Project, name: &str) -> Result<&'a Machine> {
    p.machine(name)
        .ok_or_else(|| PoolError::NotFound(format!("workspace references unknown machine `{name}`")))
}

#[cfg(test)]
mod shelbi_dir_tests {
    use super::ShelbiDir;
    use std::path::Path;

    /// Only a workspace's own directory, `<work_dir>/.shelbi/wt/<name>`, is
    /// one: never the folder, Shelbi's directory in it, or anything that
    /// reaches out of `wt/`.
    #[test]
    fn a_shelbi_dir_is_one_name_under_wt_and_nothing_else() {
        let work = Path::new("/home/me/handbook");
        let dir = ShelbiDir::under(work, Path::new("/home/me/handbook/.shelbi/wt/dev")).unwrap();
        assert_eq!(dir.path(), Path::new("/home/me/handbook/.shelbi/wt/dev"));
        for path in [
            "/home/me/handbook",
            "/home/me/handbook/",
            "/home/me/handbook/.shelbi",
            "/home/me/handbook/.shelbi/wt",
            "/home/me/handbook/.shelbi/wt/",
            "/home/me/handbook/.shelbi/wt/..",
            "/home/me/handbook/.shelbi/wt/../..",
            "/home/me/handbook/.shelbi/wt/dev/..",
            "/home/me/handbook/.shelbi/wt/dev/notes",
            "/home/me/handbook/notes",
            "/home/me/other/.shelbi/wt/dev",
            "/",
        ] {
            assert!(ShelbiDir::under(work, Path::new(path)).is_none(), "{path}");
        }
    }
}

#[cfg(test)]
mod worktree_tests {
    use super::{workspace_worktree, ShelbiDir};
    use crate::Project;
    use std::path::Path;

    /// Workspace `alpha`'s worktree with the machine working in `work_dir`,
    /// as text: `Path` compares equal whichever separator Windows is given.
    fn worktree(machine: &str, work_dir: &str) -> String {
        let project = Project::from_yaml_str(&format!(
            "name: demo\nrepo: ''\ndefault_branch: main\norchestrator:\n  runner: claude\n\
             agent_runners:\n  claude:\n    command: claude\n    flags: []\n\
             machines:\n  - {{ name: m, {machine}, work_dir: '{work_dir}' }}\n\
             workspaces:\n  - {{ name: alpha, machine: m, runner: claude }}\n"
        ))
        .unwrap();
        let path = workspace_worktree(&project.machines[0], &project.workspaces[0]);
        assert!(ShelbiDir::within(&project.machines[0], &path).is_some(), "{path:?}");
        path.to_str().unwrap().to_string()
    }

    /// Fails on Windows when the path is built with `Path::join`.
    #[test]
    fn a_worktree_on_an_ssh_machine_is_written_with_slashes() {
        let far = |work_dir| worktree("kind: ssh, host: far.local", work_dir);
        assert_eq!(far("/srv/far"), "/srv/far/.shelbi/wt/alpha");
        assert_eq!(far("/srv/far/"), "/srv/far/.shelbi/wt/alpha");
        assert_eq!(far("/"), "/.shelbi/wt/alpha");
        assert_eq!(far(r"/srv/a\b"), r"/srv/a\b/.shelbi/wt/alpha", "a backslash can be part of a name there");
    }

    #[test]
    fn a_worktree_on_this_machine_keeps_its_own_separator() {
        let (work_dir, expected) = match cfg!(windows) {
            true => (r"C:\src\demo", r"C:\src\demo\.shelbi\wt\alpha"),
            false => ("/src/demo", "/src/demo/.shelbi/wt/alpha"),
        };
        assert_eq!(worktree("kind: local", work_dir), expected);
        assert_eq!(Path::new(expected), Path::new(work_dir).join(".shelbi").join("wt").join("alpha"));
    }
}
