//! A project with no Git (`git.host: none`) whose folder is inside somebody
//! else's repository, where a stray `git` would answer for that one: nothing
//! Shelbi does reads or changes it, and an issue doesn't start.

use std::path::{Path, PathBuf};
use std::process::Command;

use shelbi_core::pool::REVIEW_TAG;
use shelbi_core::{Column, Issue, Project, TransitionAction, Workflow};
use shelbi_proto::control::MutationKind;

use crate::mutate::{apply, no_recheck, RecordingSink};
use crate::pool_admin::{LiveOps, PoolOps};

/// `repo/notes`, a plain folder in a repository with one commit on `main`, a
/// tag and a branch named as the issue's would be.
struct Folder {
    _home: crate::test_lock::IsolatedHome,
    _tmp: tempfile::TempDir,
    repo: PathBuf,
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .current_dir(dir)
        .args(["-c", "user.email=t@example.com", "-c", "user.name=T"])
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// Write project `notes` working in `dir`, with `git.host: <host>` when given.
fn write_project(dir: &Path, host: Option<&str>) {
    let projects = shelbi_state::projects_dir().unwrap();
    std::fs::create_dir_all(&projects).unwrap();
    let git = host.map(|h| format!("git:\n  host: {h}\n")).unwrap_or_default();
    std::fs::write(
        projects.join("notes.yaml"),
        format!(
            "name: notes\nrepo: {dir}\ndefault_branch: main\n{git}\
             orchestrator:\n  runner: claude\n\
             agent_runners:\n  claude:\n    command: claude\n    flags: []\n\
             machines:\n  - name: local\n    kind: local\n    work_dir: {dir}\n\
             workspaces:\n  - {{ name: dev, machine: local, runner: no-such-runner }}\n  \
             - {{ name: look, machine: local, runner: no-such-runner, tags: [{REVIEW_TAG}] }}\n\
             releases:\n  tags: \"v*\"\n",
            dir = dir.display()
        ),
    )
    .unwrap();
}

impl Folder {
    fn new() -> Folder {
        let home = crate::test_lock::isolated_home();
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().to_path_buf();
        git(&repo, &["init", "-q", "-b", "main", "."]);
        git(&repo, &["commit", "-q", "--allow-empty", "-m", "init"]);
        git(&repo, &["tag", "v1.0.0"]);
        git(&repo, &["branch", "t-branch"]);
        std::fs::create_dir(repo.join("notes")).unwrap();
        write_project(&repo.join("notes"), Some("none"));
        Folder { _home: home, _tmp: tmp, repo }
    }

    fn project(&self) -> Project {
        shelbi_state::load_project("notes").unwrap()
    }

    /// What a stray git command would change in the repository around it.
    fn around(&self) -> (String, String, Vec<PathBuf>) {
        let mut hooks: Vec<PathBuf> = std::fs::read_dir(self.repo.join(".git/hooks"))
            .map(|dir| dir.map(|e| e.unwrap().path()).collect())
            .unwrap_or_default();
        hooks.sort();
        (
            git(&self.repo, &["for-each-ref", "--format=%(refname) %(objectname)"]),
            git(&self.repo, &["worktree", "list", "--porcelain"]),
            hooks,
        )
    }
}

fn issue(column: Column) -> Issue {
    let now = chrono::Utc::now();
    Issue {
        id: "t".into(),
        title: "t".into(),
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
        params: Default::default(),
    }
}

fn run(kind: &MutationKind) -> String {
    let mut sink = RecordingSink::default();
    apply("notes", "t", kind, &mut sink, &mut no_recheck()).unwrap_err().to_string()
}

#[test]
fn an_issue_does_not_start_and_nothing_is_written() {
    let folder = Folder::new();
    shelbi_state::save_task("notes", &issue(Column::todo()), "body").unwrap();
    let before = folder.around();
    let start = MutationKind::Start {
        workspace: Some("dev".into()),
        branch: None,
        reason: None,
        force: false,
        take: false,
    };
    let by_hand = MutationKind::Move {
        to: "in_progress".into(),
        reason: None,
        skip_transition_actions: false,
    };
    for kind in [&start, &by_hand] {
        let why = run(kind);
        assert!(why.contains("project `notes` is set to No Git"), "{kind:?}: {why}");
        assert!(why.contains("git init") && why.contains("Code host"), "it says how to go on: {why}");
        assert!(!why.contains("base `main`"), "{why}");
        let after = shelbi_state::load_task("notes", "t").unwrap().task;
        assert_eq!((after.column, after.branch, after.assigned_to), (Column::todo(), None, None), "{kind:?}");
    }
    assert_eq!(folder.around(), before);
    assert!(!folder.repo.join("notes/.shelbi").exists(), "no worktree was made");
}

#[test]
fn an_edges_git_actions_are_skipped_without_running_git() {
    let folder = Folder::new();
    let project = folder.project();
    let before = folder.around();
    let mut task = issue(Column::review());
    task.branch = Some("t-branch".into());

    let workflow = Workflow::from_yaml_str(
        "name: all\n\
         statuses:\n\
         - { id: review, name: Review, category: handoff, owner: user }\n\
         - { id: done, name: Done, category: done, owner: user }\n\
         transitions:\n\
         - from: review\n  to: done\n  \
           actions: [push_branch, open_pr, merge, close_pr, delete_branch, restack]\n",
    )
    .unwrap();
    crate::git::record_git_invocations();
    let ran = crate::transition::execute_transition(&project, "notes", &task, "", &workflow, "review", "done").unwrap();
    let gate = crate::transition::run_gated_merge(&project, "notes", &task, "", &workflow, "review", "done", "dev")
        .unwrap()
        .expect("the edge has a merge");
    assert_eq!(crate::git::take_git_invocations(), Vec::<Vec<String>>::new());
    assert_eq!(ran.len(), 6);
    assert!(ran.iter().all(|a| a.line == "skipped:no-git"), "{ran:?}");
    assert!(gate.ran.contains(&TransitionAction::Merge));
    let log = std::fs::read_to_string(shelbi_state::events_log_path().unwrap()).unwrap_or_default();
    assert!(!log.contains(" merge "), "nothing merged, so nothing says so: {log}");
    assert_eq!(folder.around(), before);
}

#[test]
fn a_git_action_called_directly_says_there_is_no_git() {
    let folder = Folder::new();
    let project = folder.project();
    let before = folder.around();
    let mut task = issue(Column::review());
    task.branch = Some("t-branch".into());
    let says = |what: &str, result: Result<(), shelbi_core::Error>| {
        let why = result.expect_err(what).to_string();
        assert!(why.contains("has no Git"), "{what}: {why}");
    };
    says("push", crate::actions::push_branch(&project, &task));
    says("merge", crate::actions::merge(&project, "notes", &task, None).map(drop));
    says("delete", crate::actions::delete_branch(&project, &task).map(drop));
    says("cut", crate::lifecycle::cut_branch_on_hub(&project, "x", "main"));
    assert_eq!(folder.around(), before);
}

#[test]
fn the_pool_the_guard_the_docs_and_the_releases_leave_the_repository_around_it_alone() {
    let folder = Folder::new();
    let project = folder.project();
    let before = folder.around();

    let (machine, dev) = (&project.machines[0], &project.workspaces[0]);
    assert!(LiveOps.materialize(&project, machine, dev).unwrap_err().contains("has no Git"));
    let worktree = crate::workspace::workspace_worktree(machine, dev);
    std::fs::create_dir_all(&worktree).unwrap();
    LiveOps.remove_worktree(&project, machine, dev).unwrap();
    assert!(!worktree.exists(), "an empty workspace folder still goes");

    crate::refresh_commit_guard(&project, &machine.work_dir);
    assert!(crate::docs::hub_checkout(&project).unwrap_err().contains("no Git repository"));
    assert!(project.releases.is_some());
    assert_eq!(shelbi_state::changelog::read_releases_of(&project).releases.len(), 0, "v1.0.0 isn't this project's");
    assert_eq!(folder.around(), before);
}

/// A repository that's missing isn't No Git: the start says what's wrong with
/// the folder, not that a branch is missing.
#[test]
fn a_folder_that_should_have_a_repository_says_so_when_a_branch_is_cut() {
    let _home = crate::test_lock::isolated_home();
    let tmp = tempfile::tempdir().unwrap();
    for host in [None, Some("github"), Some("local")] {
        write_project(tmp.path(), host);
        let project = shelbi_state::load_project("notes").unwrap();
        let why = crate::lifecycle::cut_branch_on_hub(&project, "t", "main").unwrap_err().to_string();
        assert!(why.contains("No Git repository found in"), "{host:?}: {why}");
        assert!(!why.contains("choose No Git"), "Settings doesn't offer it yet: {why}");
    }
}
