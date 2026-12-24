//! Whether the worker a process's environment names is the one whose directory
//! it runs in.
//!
//! A worker's launch puts its project, workspace and task in the environment,
//! and every `shelbi` command it runs acts on those. That holds only while the
//! agent CLI runs commands in the pane's own environment. Codex's shared
//! background server doesn't: it gives every session's commands the environment
//! of whichever session started it, so one project's workers filed their jobs
//! under another project's worker (`codex-wrong-project`). Shelbi launches Codex
//! workers without that server, but a worker started before it did, or another
//! CLI with a server of its own, can still hand a command someone else's
//! identity. The directory the command runs in is what gives it away.

use std::path::{Component, Path, PathBuf};

use crate::resolve::{registered_local_work_dirs, resolve_project_for_cwd};
use crate::WORKSPACE_ENV;

/// The worker an environment names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkerEnv {
    pub project: String,
    pub workspace: String,
    pub task: Option<String>,
}

impl WorkerEnv {
    /// The worker this process's environment names. See [`WorkerEnv::from`].
    pub fn current() -> Option<Self> {
        Self::from(|key| std::env::var(key).ok())
    }

    /// The worker `env` names: `None` for an orchestrator, a pane's shell or a
    /// plain one, none of which has a workspace, and for a command given
    /// another project on purpose (`SHELBI_PROJECT=other shelbi ...`: a worker's
    /// launch sets `SHELBI_PROJECT` and `PROJECT` alike).
    pub fn from(env: impl Fn(&str) -> Option<String>) -> Option<Self> {
        let env = |key: &str| env(key).map(|v| v.trim().to_string()).filter(|v| !v.is_empty());
        let workspace = env(WORKSPACE_ENV)?;
        let project = match (env("PROJECT"), env("SHELBI_PROJECT")) {
            (Some(own), Some(now)) if own != now => return None,
            (own, now) => own.or(now)?,
        };
        Some(Self { project, workspace, task: env("TASK_ID") })
    }
}

/// An environment naming one worker, in a directory that is another's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IdentityConflict {
    pub env: WorkerEnv,
    /// The project the directory belongs to, when this machine knows it (a
    /// remote machine has no registrations to tell from).
    pub project: Option<String>,
    /// The workspace whose directory it is; `None` in a project's own folder.
    pub workspace: Option<String>,
}

impl std::fmt::Display for IdentityConflict {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let WorkerEnv { project, workspace, task } = &self.env;
        write!(f, "this command's environment says it is workspace `{workspace}` of project `{project}`")?;
        if let Some(task) = task {
            write!(f, " (issue `{task}`)")?;
        }
        write!(f, ", but it is running in ")?;
        match (&self.workspace, &self.project) {
            (Some(ws), Some(p)) => write!(f, "the directory of workspace `{ws}` of project `{p}`"),
            (Some(ws), None) => write!(f, "the directory of workspace `{ws}`"),
            (None, Some(p)) => write!(f, "the folder of project `{p}`"),
            (None, None) => write!(f, "another workspace's directory"),
        }
    }
}

/// The conflict between this process's environment and its working directory,
/// if there is one. A directory that can't be read, or that is nobody's, is no
/// conflict.
pub fn identity_conflict() -> Option<IdentityConflict> {
    identity_conflict_in(WorkerEnv::current()?, &std::env::current_dir().ok()?)
}

/// [`identity_conflict`] for the worker `env` names, running in `cwd`.
pub fn identity_conflict_in(env: WorkerEnv, cwd: &Path) -> Option<IdentityConflict> {
    let cwd = shelbi_core::platform::canonicalize(cwd).unwrap_or_else(|_| cwd.to_path_buf());
    let own = enclosing_root(&env.project, &cwd);
    let owner = resolve_project_for_cwd(&cwd).ok().flatten().filter(|p| *p != env.project);
    let other = owner.and_then(|p| Some((enclosing_root(&p, &cwd)?, p)));
    match (own, other) {
        // Two projects can share a folder, or nest: the innermost has it, and
        // the worker's own wins a tie.
        (own, Some((root, project))) if own.as_ref().is_none_or(|o| depth(o) < depth(&root)) => {
            Some(IdentityConflict { env, workspace: workspace_dir(&root, &cwd), project: Some(project) })
        }
        (Some(root), _) => {
            let here = workspace_dir(&root, &cwd).filter(|ws| *ws != env.workspace)?;
            // Only a directory that is some other worker's: Shelbi keeps
            // worktrees of its own there too.
            let config = crate::load_project(&env.project).ok()?;
            config.workspaces.iter().any(|w| w.name == here).then(|| IdentityConflict {
                project: Some(env.project.clone()),
                workspace: Some(here),
                env,
            })
        }
        // Not this machine's project: a worker on a remote machine. Its
        // directory still ends in its workspace's name.
        (None, _) if registered_local_work_dirs(&env.project).is_ok_and(|dirs| dirs.is_empty()) => {
            let here = innermost_workspace_dir(&cwd).filter(|ws| *ws != env.workspace)?;
            Some(IdentityConflict { env, project: None, workspace: Some(here) })
        }
        (None, _) => None,
    }
}

/// The deepest folder `project` is registered at on this machine that holds
/// `cwd`.
fn enclosing_root(project: &str, cwd: &Path) -> Option<PathBuf> {
    let dirs = registered_local_work_dirs(project).ok()?;
    dirs.into_iter().filter(|dir| cwd.starts_with(dir)).max_by_key(|dir| depth(dir))
}

fn depth(path: &Path) -> usize {
    path.components().count()
}

/// The workspace whose directory (`<root>/.shelbi/wt/<name>`) holds `cwd`.
fn workspace_dir(root: &Path, cwd: &Path) -> Option<String> {
    let rest = cwd.strip_prefix(root.join(".shelbi").join("wt")).ok()?;
    match rest.components().next()? {
        Component::Normal(name) => Some(name.to_string_lossy().into_owned()),
        _ => None,
    }
}

/// The name after the last `.shelbi/wt/` in `cwd`.
fn innermost_workspace_dir(cwd: &Path) -> Option<String> {
    let names: Vec<_> = cwd.components().map(|c| c.as_os_str()).collect();
    names.windows(3).rev().find(|w| w[0] == ".shelbi" && w[1] == "wt").map(|w| w[2].to_string_lossy().into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(project: &str, workspace: &str) -> WorkerEnv {
        WorkerEnv { project: project.into(), workspace: workspace.into(), task: Some("t1".into()) }
    }

    /// A Shelbi home of the test's own, under the shared env lock.
    struct Home {
        dir: PathBuf,
        prev: Option<std::ffi::OsString>,
        _lock: std::sync::MutexGuard<'static, ()>,
    }

    impl Home {
        fn new() -> Self {
            let lock = crate::test_lock::LOCK.lock().unwrap_or_else(|p| p.into_inner());
            static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
            let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!("shelbi-worker-identity-{}-{n}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            let prev = std::env::var_os("SHELBI_HOME");
            std::env::set_var("SHELBI_HOME", &dir);
            Self { dir, prev, _lock: lock }
        }
    }

    impl Drop for Home {
        fn drop(&mut self) {
            match &self.prev {
                Some(v) => std::env::set_var("SHELBI_HOME", v),
                None => std::env::remove_var("SHELBI_HOME"),
            }
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    /// A home with projects `a` (workspaces alpha, bravo) and `b` (charlie),
    /// each in a folder of its own, and their workspace directories.
    fn home() -> (Home, PathBuf) {
        let home = Home::new();
        let base = shelbi_core::platform::canonicalize(&home.dir).unwrap();
        for (project, workspaces) in [("a", vec!["alpha", "bravo"]), ("b", vec!["charlie"])] {
            let work = base.join("work").join(project);
            for ws in &workspaces {
                std::fs::create_dir_all(work.join(".shelbi/wt").join(ws).join("src")).unwrap();
            }
            std::fs::create_dir_all(work.join(".shelbi/wt/_zen-trial")).unwrap();
            register(project, &work, &workspaces);
        }
        (home, base.join("work"))
    }

    fn register(project: &str, work: &Path, workspaces: &[&str]) {
        let dir = crate::projects_dir().unwrap();
        std::fs::create_dir_all(&dir).unwrap();
        let rows: String = workspaces.iter().map(|w| format!("  - {{ name: {w}, machine: hub }}\n")).collect();
        std::fs::write(
            dir.join(format!("{project}.yaml")),
            format!(
                "name: {project}\nrepo: '{w}'\nmachines:\n  - {{ name: hub, kind: local, work_dir: '{w}' }}\n\
                 orchestrator: {{ runner: claude }}\nagent_runners:\n  claude: {{ command: claude }}\nworkspaces:\n{rows}",
                w = work.display()
            ),
        )
        .unwrap();
    }

    fn place(c: Option<IdentityConflict>) -> Option<(Option<String>, Option<String>)> {
        c.map(|c| (c.project, c.workspace))
    }

    #[test]
    fn a_worker_in_its_own_directory_or_nobodys_agrees() {
        let (_home, work) = home();
        for cwd in ["a/.shelbi/wt/alpha", "a/.shelbi/wt/alpha/src", "a", "a/.shelbi/wt/_zen-trial", "."] {
            assert_eq!(identity_conflict_in(env("a", "alpha"), &work.join(cwd)), None, "{cwd}");
        }
    }

    #[test]
    fn another_projects_worker_is_a_conflict() {
        let (_home, work) = home();
        let got = identity_conflict_in(env("a", "alpha"), &work.join("b/.shelbi/wt/charlie/src")).unwrap();
        assert_eq!((got.project.as_deref(), got.workspace.as_deref()), (Some("b"), Some("charlie")));
        assert_eq!(
            got.to_string(),
            "this command's environment says it is workspace `alpha` of project `a` (issue `t1`), but it is \
             running in the directory of workspace `charlie` of project `b`"
        );
        // A project without Git runs its workers in its own folder.
        assert_eq!(place(identity_conflict_in(env("a", "alpha"), &work.join("b"))), Some((Some("b".into()), None)));
    }

    #[test]
    fn a_sibling_workspace_is_a_conflict_too() {
        let (_home, work) = home();
        assert_eq!(
            place(identity_conflict_in(env("a", "alpha"), &work.join("a/.shelbi/wt/bravo"))),
            Some((Some("a".into()), Some("bravo".into())))
        );
    }

    #[test]
    fn projects_sharing_a_folder_or_nested_go_by_the_innermost() {
        let (_home, work) = home();
        register("twin", &work.join("a"), &["alpha"]);
        for project in ["a", "twin"] {
            assert_eq!(identity_conflict_in(env(project, "alpha"), &work.join("a")), None, "{project}");
        }
        register("outer", &work, &["delta"]);
        assert_eq!(identity_conflict_in(env("a", "alpha"), &work.join("a/.shelbi/wt/alpha")), None);
        let inner = identity_conflict_in(env("outer", "delta"), &work.join("b"));
        assert_eq!(place(inner), Some((Some("b".into()), None)));
    }

    #[test]
    fn on_a_remote_machine_the_directory_name_tells() {
        let (_home, work) = home();
        let far = work.join("far/.shelbi/wt/echo");
        std::fs::create_dir_all(&far).unwrap();
        assert_eq!(identity_conflict_in(env("elsewhere", "echo"), &far), None);
        assert_eq!(identity_conflict_in(env("elsewhere", "echo"), &work.join("far")), None);
        assert_eq!(
            place(identity_conflict_in(env("elsewhere", "foxtrot"), &far)),
            Some((None, Some("echo".into())))
        );
    }

    #[test]
    fn only_a_worker_has_an_identity_to_disagree_with() {
        let of = |pairs: &'static [(&'static str, &'static str)]| {
            WorkerEnv::from(move |key| pairs.iter().find(|(k, _)| *k == key).map(|(_, v)| v.to_string()))
        };
        let worker = [("PROJECT", "a"), ("SHELBI_PROJECT", "a"), ("SHELBI_WORKSPACE", "alpha"), ("TASK_ID", "t1")];
        assert_eq!(WorkerEnv::from(|k| worker.iter().find(|(n, _)| *n == k).map(|(_, v)| v.to_string())), Some(env("a", "alpha")));
        // An orchestrator, or a pane's shell.
        assert_eq!(of(&[("SHELBI_PROJECT", "a"), ("SHELBI_MANAGED_CONTEXT", "1")]), None);
        assert_eq!(of(&[]), None);
        // `SHELBI_PROJECT=b shelbi ...` typed by project a's worker.
        assert_eq!(of(&[("PROJECT", "a"), ("SHELBI_PROJECT", "b"), ("SHELBI_WORKSPACE", "alpha")]), None);
    }
}
