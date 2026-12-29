//! A worker whose environment names another project's worker
//! (`codex-wrong-project`).
//!
//! Codex's shared background server ran every session's commands with the
//! environment of the worker that first started it, so project `b`'s workers
//! filed their jobs under project `a`, as `a`'s worker, on an issue it had
//! finished. The real binary runs here in one project's workspace directory
//! with the other worker's variables, as it did from that server.

mod common;

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

/// Two registered projects in one Shelbi root: `a` with worker `alpha`, `b`
/// with worker `bravo`, each worker with its directory.
struct Root {
    path: PathBuf,
}

impl Root {
    fn new(tag: &str) -> Self {
        let path = common::tmp_dir().join(format!("sfi-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        let root = Self { path };
        let projects = shelbi_state::projects_dir_in(&root.path);
        for (project, ws) in [("a", "alpha"), ("b", "bravo")] {
            std::fs::create_dir_all(projects.join(project)).unwrap();
            std::fs::create_dir_all(root.worktree(project, ws)).unwrap();
            let work = root.path.join("work").join(project);
            std::fs::write(
                projects.join(format!("{project}.yaml")),
                format!(
                    "name: {project}\nrepo: '{w}'\ndefault_branch: main\norchestrator:\n  runner: claude\n\
                     agent_runners:\n  claude:\n    command: claude\n    flags: []\n\
                     machines:\n  - {{ name: local, kind: local, work_dir: '{w}' }}\n\
                     workspaces:\n  - {{ name: {ws}, machine: local, runner: claude }}\n",
                    w = work.display()
                ),
            )
            .unwrap();
        }
        root
    }

    fn worktree(&self, project: &str, ws: &str) -> PathBuf {
        self.path.join("work").join(project).join(".shelbi").join("wt").join(ws)
    }

    /// `shelbi <args>` in `cwd` with `env` as its only Shelbi identity.
    fn shelbi(&self, cwd: &Path, env: &[(&str, &str)], args: &[&str]) -> Output {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_shelbi"));
        cmd.args(args)
            .current_dir(cwd)
            .env("SHELBI_ROOT", &self.path)
            .env("CODEX_HOME", self.path.join("codex"))
            .env("SHELL", "/bin/sh")
            .stdin(std::process::Stdio::null());
        for key in ["SHELBI_HOME", "SHELBI_HUB_SOCK", "SHELBI_HUB_ADDR", "SHELBI_CONTROL_SOCK"] {
            cmd.env_remove(key);
        }
        for key in shelbi_core::PROJECT_SCOPED_VARS {
            cmd.env_remove(key);
        }
        cmd.envs(env.iter().copied()).output().unwrap()
    }

    /// The jobs filed under `project`, as JSON.
    fn jobs(&self, project: &str) -> Vec<serde_json::Value> {
        let out = self.shelbi(&self.path, &[], &["--project", project, "job", "list", "--all", "--json"]);
        let list: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap_or_else(|e| panic!("{e}: {out:?}"));
        ["running", "finished", "jobs", "history"]
            .iter()
            .filter_map(|key| list[*key].as_array())
            .chain(list.as_array())
            .flatten()
            .cloned()
            .collect()
    }
}

impl Drop for Root {
    fn drop(&mut self) {
        // Any job session still up, by the pid in this root's own records.
        for s in shelbi_client::list(&self.path.join("sessions")).unwrap_or_default() {
            if s.alive && s.meta.pid > 1 {
                let _ = shelbi_core::platform::send_signal(s.meta.pid, shelbi_core::platform::signal::SIGTERM);
            }
        }
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

/// What a worker's launch puts in its environment.
fn worker<'a>(project: &'a str, ws: &'a str, task: &'a str) -> Vec<(&'a str, &'a str)> {
    vec![
        ("PROJECT", project),
        ("SHELBI_PROJECT", project),
        ("SHELBI_WORKSPACE", ws),
        ("SHELBI_AGENT", "developer"),
        ("SHELBI_MANAGED_CONTEXT", "1"),
        ("TASK_ID", task),
    ]
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

#[test]
fn a_job_with_another_workers_identity_is_refused_and_filed_nowhere() {
    let root = Root::new("job");
    let in_b = root.worktree("b", "bravo");
    let stale = worker("a", "alpha", "old-issue");

    // The `-p` belongs to the job's command, not to `shelbi`.
    let out = root.shelbi(&in_b, &stale, &["job", "run", "--label", "server", "--", "echo", "-p", "b"]);
    assert!(!out.status.success(), "{out:?}");
    let said = stderr(&out);
    for part in ["workspace `alpha` of project `a` (issue `old-issue`)", "workspace `bravo` of project `b`", "--project b"] {
        assert!(said.contains(part), "missing {part:?} in: {said}");
    }
    assert!(root.jobs("a").is_empty() && root.jobs("b").is_empty());

    // Named, it goes ahead there, and isn't put down to the other worker.
    let out = root.shelbi(&in_b, &stale, &["--project", "b", "job", "run", "--label", "server", "--", "echo", "hi"]);
    assert!(out.status.success(), "{out:?}");
    assert!(root.jobs("a").is_empty());
    let jobs = root.jobs("b");
    assert_eq!(jobs.len(), 1, "{jobs:?}");
    assert!(jobs[0]["started_by"].is_null(), "{jobs:?}");
}

#[test]
fn workers_in_their_own_directories_each_file_under_themselves() {
    let root = Root::new("own");
    for (project, ws, task) in [("a", "alpha", "issue-a"), ("b", "bravo", "issue-b")] {
        let env = worker(project, ws, task);
        let out = root.shelbi(&root.worktree(project, ws), &env, &["job", "run", "--label", ws, "--", "echo", "hi"]);
        assert!(out.status.success(), "{out:?}");
    }
    for (project, ws, task) in [("a", "alpha", "issue-a"), ("b", "bravo", "issue-b")] {
        let jobs = root.jobs(project);
        assert_eq!(jobs.len(), 1, "{jobs:?}");
        assert_eq!(jobs[0]["label"], ws);
        assert_eq!(jobs[0]["started_by"]["workspace"], ws);
        assert_eq!(jobs[0]["started_by"]["task"], task);
    }
}

#[test]
fn every_command_that_takes_its_project_from_the_environment_is_refused() {
    let root = Root::new("cmds");
    let in_b = root.worktree("b", "bravo");
    let stale = worker("a", "alpha", "old-issue");
    for args in [
        &["issue", "list"][..],
        &["issue", "add", "Stray"],
        &["docs", "ls"],
        &["changelog", "list"],
        &["status"],
        &["remind", "list"],
        &["question", "list"],
        &["config", "lint"],
        &["config", "check"],
        &["workspace", "list"],
        &["doctor"],
        &[],
    ] {
        let out = root.shelbi(&in_b, &stale, args);
        assert!(!out.status.success(), "{args:?}: {out:?}");
        assert!(stderr(&out).contains("environment says it is workspace `alpha`"), "{args:?}: {}", stderr(&out));
    }
    let out = root.shelbi(&root.path, &[], &["--project", "a", "issue", "list"]);
    assert!(!String::from_utf8_lossy(&out.stdout).contains("Stray"), "{out:?}");
}

#[test]
fn an_orchestrator_a_shell_and_a_project_named_on_purpose_keep_their_project() {
    let root = Root::new("keep");
    let in_b = root.worktree("b", "bravo");
    let add = |env: &[(&str, &str)], pre: &[&str], title: &str| {
        let out = root.shelbi(&in_b, env, &[pre, &["issue", "add", title]].concat());
        assert!(out.status.success(), "{title}: {out:?}");
    };
    add(&[("SHELBI_PROJECT", "a"), ("SHELBI_MANAGED_CONTEXT", "1")], &[], "Orchestrator");
    add(&[], &[], "Shell");
    add(&worker("a", "alpha", "t"), &["-p", "a"], "Flag");
    let mut named = worker("b", "bravo", "t");
    named[1] = ("SHELBI_PROJECT", "a");
    add(&named, &[], "Variable");

    let titles = |project: &str| {
        let out = root.shelbi(&root.path, &[], &["--project", project, "issue", "list"]);
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        ["Orchestrator", "Shell", "Flag", "Variable"].into_iter().filter(|t| text.contains(t)).collect::<Vec<_>>()
    };
    assert_eq!(titles("a"), ["Orchestrator", "Flag", "Variable"]);
    assert_eq!(titles("b"), ["Shell"]);
}

/// A job no worker started records what did: the orchestrator, or the split
/// pane whose agent or shell ran it. One from the user's own shell says neither.
#[test]
fn a_job_from_a_split_pane_is_not_the_orchestrators() {
    let root = Root::new("place");
    let orchestrator = [("SHELBI_PROJECT", "a"), ("SHELBI_SESSION", "shelbi-a"), ("SHELBI_MANAGED_CONTEXT", "1")];
    let shell = [("SHELBI_PROJECT", "a"), ("SHELBI_PANE", "k3v7q2xa")];
    let agent = [&shell[..], &[("SHELBI_AGENT", "developer"), ("SHELBI_MANAGED_CONTEXT", "1")]].concat();
    let pane = serde_json::json!({"pane": "k3v7q2xa"});
    for (label, env, want) in [
        ("orchestrator", &orchestrator[..], serde_json::json!("orchestrator")),
        ("pane shell", &shell[..], pane.clone()),
        ("pane agent", &agent[..], pane),
        ("own shell", &[], serde_json::Value::Null),
    ] {
        let args = ["--project", "a", "job", "run", "--label", label, "--", "echo", "hi"];
        let out = root.shelbi(&root.path, env, &args);
        assert!(out.status.success(), "{label}: {out:?}");
        let jobs = root.jobs("a");
        let job = jobs.iter().find(|j| j["label"] == label).unwrap_or_else(|| panic!("{label}: {jobs:?}"));
        assert_eq!(job["started_in"], want, "{label}: {job}");
        assert!(job["started_by"].is_null(), "{label}: {job}");
    }
}
