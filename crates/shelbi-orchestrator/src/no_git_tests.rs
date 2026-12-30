//! A project with no Git (`git.host: none`) whose folder is inside somebody
//! else's repository, where a stray `git` would answer for that one: nothing
//! Shelbi does reads or changes it, and an issue starts in the folder itself.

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
    _home: Box<dyn std::any::Any>,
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
        Folder::in_home(Box::new(crate::test_lock::shared_home()))
    }

    /// For a test that launches an agent, which is done on a thread of its own.
    fn alone() -> Folder {
        Folder::in_home(Box::new(crate::test_lock::isolated_home()))
    }

    fn in_home(home: Box<dyn std::any::Any>) -> Folder {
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

/// A start goes as far as launching the agent (whose instructions aren't
/// there, or on a machine with no `claude` the agent itself, so it stops), and the repository around the folder never hears of
/// it.
#[test]
fn an_issue_starts_in_the_folder_and_the_repository_around_it_is_untouched() {
    let folder = Folder::alone();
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
    let why = run(&start);
    let stopped_at_the_agent =
        ["instructions.md unreadable", "runner command `claude` was not found on the workspace host"];
    assert!(stopped_at_the_agent.iter().any(|s| why.contains(s)), "it got as far as the agent: {why}");
    let after = shelbi_state::load_task("notes", "t").unwrap().task;
    assert_eq!((after.column, after.branch, after.assigned_to), (Column::todo(), None, None), "it stays put for retry");
    assert!(folder.repo.join("notes/.shelbi/wt/dev").is_dir(), "the folder workspace has its own directory");
    assert!(
        shelbi_state::folder_listing::load("notes", "t", shelbi_state::folder_listing::Moment::Start).unwrap().is_some(),
        "the folder is listed as it starts"
    );

    // Moved by hand, it goes, and there's no branch to name.
    let mut sink = RecordingSink::default();
    apply("notes", "t", &by_hand, &mut sink, &mut no_recheck()).unwrap();
    let after = shelbi_state::load_task("notes", "t").unwrap().task;
    assert_eq!((after.column.as_str(), after.branch), ("in-progress", None));
    assert_eq!(folder.around(), before);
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
    // An issue here never has a branch, so a missing one isn't what's wrong.
    task.branch = None;
    says("merge", crate::actions::merge(&project, "notes", &task, None).map(drop));
    says("open", crate::actions::open_pr(&project, "notes", &task, "", None).map(drop));
    says("close", crate::actions::close_pr(&project, &task).map(drop));
    says("delete", crate::actions::delete_branch(&project, &task).map(drop));
    assert_eq!(folder.around(), before);
}

/// Off GitHub there's no pull request to open or close, whether or not the
/// issue has a branch yet; a merge does need one.
#[test]
fn a_local_project_says_it_is_not_on_github_before_asking_for_a_branch() {
    let folder = Folder::new();
    write_project(&folder.repo, None);
    let project = folder.project();
    let task = issue(Column::review());
    assert_eq!(crate::actions::open_pr(&project, "notes", &task, "", None).unwrap(), None);
    assert_eq!(crate::actions::close_pr(&project, &task).unwrap(), None);
    let why = crate::actions::merge(&project, "notes", &task, None).unwrap_err().to_string();
    assert!(why.contains("task `t` has no branch"), "{why}");
}

#[test]
fn the_pool_the_guard_the_docs_and_the_releases_leave_the_repository_around_it_alone() {
    let folder = Folder::new();
    let project = folder.project();
    let before = folder.around();

    let (machine, dev) = (&project.machines[0], &project.workspaces[0]);
    LiveOps.materialize(&project, machine, dev).unwrap();
    let worktree = crate::workspace::workspace_worktree(machine, dev);
    assert!(worktree.is_dir(), "the workspace gets its own directory, and no checkout");
    LiveOps.remove_worktree(&project, machine, dev).unwrap();
    assert!(!worktree.exists());
    assert!(!folder.repo.join("notes/.shelbi").exists(), "nothing of Shelbi's is left in the folder");
    assert!(folder.repo.join("notes").is_dir());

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
    let _home = crate::test_lock::shared_home();
    let tmp = tempfile::tempdir().unwrap();
    for host in [None, Some("github"), Some("local")] {
        write_project(tmp.path(), host);
        let project = shelbi_state::load_project("notes").unwrap();
        let why = crate::lifecycle::cut_branch_on_hub(&project, "t", "main").unwrap_err().to_string();
        assert!(why.contains("No Git repository found in"), "{host:?}: {why}");
        assert!(why.contains("Initialize one, or choose No Git."), "Settings offers it: {why}");
    }
}

/// Statuses with a handoff, done and cancel edge, for a workflow built in
/// memory.
const STATUSES: &str = "statuses:\n\
     - { id: todo, name: Todo, category: ready, owner: agent, agent: orchestrator }\n\
     - { id: in-progress, name: In Progress, category: active, owner: agent, agent: developer }\n\
     - { id: review, name: Review, category: handoff, owner: user }\n\
     - { id: done, name: Done, category: done, owner: user }\n\
     - { id: canceled, name: Canceled, category: archived, owner: user }\n";

/// [`STATUSES`] as a workflow file names them: the shared `statuses.yaml`
/// says what each one is called and its category.
const FILE_STATUSES: &str = "statuses:\n\
     - { id: todo, owner: agent, agent: orchestrator }\n\
     - { id: in-progress, owner: agent, agent: developer }\n\
     - { id: review, owner: user }\n\
     - { id: done, owner: user }\n\
     - { id: canceled, owner: user }\n";

/// Write workflow `name` for project `notes`, with `rest` (more top-level
/// keys) after its statuses.
fn write_workflow(name: &str, rest: &str) {
    let dir = shelbi_state::workflows_dir("notes").unwrap();
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(format!("{name}.yaml")), format!("name: {name}\n{FILE_STATUSES}{rest}")).unwrap();
}

/// The task workflow's edges, as the shipped `task.yaml` has them.
const TASK_EDGES: &str = "transitions:\n\
     - { from: in-progress, to: review, actions: [push_branch, open_pr] }\n\
     - { from: review, to: done, actions: [push_branch, merge] }\n\
     - { from: in-progress, to: canceled, actions: [close_pr, delete_branch] }\n\
     - { from: review, to: canceled, actions: [close_pr, delete_branch] }\n";

/// The `actions-skipped` lines on `events.log`.
fn skip_lines() -> Vec<String> {
    std::fs::read_to_string(shelbi_state::events_log_path().unwrap())
        .unwrap_or_default()
        .lines()
        .filter(|l| l.contains(" actions-skipped "))
        .map(str::to_string)
        .collect()
}

/// Move issue `t` of project `notes` to `to` by hand, with the warnings it
/// gave.
fn move_by_hand(to: &str) -> (crate::transition::MoveOutcome, Vec<String>) {
    let mut warnings = Vec::new();
    let req = crate::transition::MoveRequest {
        project: "notes",
        id: "t",
        to,
        reason: "user:cli",
        workspace_fallback: "cli",
        skip_transition_actions: false,
    };
    let outcome = crate::transition::move_issue(&req, &mut |w| warnings.push(w.to_string())).unwrap();
    (outcome, warnings)
}

/// Found in review: the cancel edge ran `delete_branch` directly and missed
/// the No Git skip, so canceling a card failed its cleanup.
#[test]
fn canceling_a_card_skips_its_cleanup_without_a_warning_or_any_git() {
    let folder = Folder::new();
    write_workflow("task", TASK_EDGES);
    let mut task = issue(Column::review());
    task.workflow = Some("task".into());
    task.branch = Some("t-branch".into());
    shelbi_state::save_task("notes", &task, "body").unwrap();
    let before = folder.around();

    crate::git::record_git_invocations();
    let (outcome, warnings) = move_by_hand("canceled");
    assert_eq!(crate::git::take_git_invocations(), Vec::<Vec<String>>::new());
    assert!(outcome.moved);
    assert_eq!(warnings, Vec::<String>::new());
    assert_eq!(shelbi_state::load_task("notes", "t").unwrap().task.column.as_str(), "canceled");
    let lines = skip_lines();
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(
        lines[0].ends_with(
            " project=notes actions-skipped task=t from=review to=canceled \
             skipped=close_pr:no-git,delete_branch:no-git"
        ),
        "{lines:?}"
    );
    assert_eq!(folder.around(), before);
}

/// An accept runs its edge in two parts, the gated merge and the cleanup after
/// the move: its skips are still one record.
#[test]
fn an_accept_records_its_skips_once_for_the_whole_edge() {
    let _folder = Folder::new();
    write_workflow(
        "accept",
        "transitions:\n  - { from: review, to: done, actions: [push_branch, merge, delete_branch] }\n",
    );
    let mut task = issue(Column::review());
    task.workflow = Some("accept".into());
    task.branch = Some("t-branch".into());
    shelbi_state::save_task("notes", &task, "body").unwrap();

    let (outcome, warnings) = move_by_hand("done");
    assert!(outcome.moved && warnings.is_empty(), "{warnings:?}");
    let lines = skip_lines();
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(lines[0].ends_with("skipped=push_branch:no-git,merge:no-git,delete_branch:no-git"), "{lines:?}");
}

/// An edge's `run:` finds the files the issue changed, in the project's folder
/// and not in the workspace's own directory, and gets no branch name.
#[test]
fn an_edges_run_commands_run_in_the_folder() {
    let folder = Folder::new();
    let before = folder.around();
    let notes = folder.repo.join("notes");
    std::fs::create_dir_all(notes.join(".shelbi/wt/dev")).unwrap();
    std::fs::write(notes.join("page.md"), "changed\n").unwrap();
    write_workflow(
        "publish",
        "transitions:\n  - from: review\n    to: done\n    actions: [merge]\n    \
         run: ['cp page.md published.md', 'echo \"branch=$SHELBI_BRANCH\" >> published.md']\n",
    );
    let mut task = issue(Column::review());
    task.workflow = Some("publish".into());
    task.assigned_to = Some("dev".into());
    shelbi_state::save_task("notes", &task, "body").unwrap();

    let (outcome, warnings) = move_by_hand("done");
    assert!(outcome.moved && warnings.is_empty(), "{warnings:?}");
    assert_eq!(std::fs::read_to_string(notes.join("published.md")).unwrap(), "changed\nbranch=\n");
    assert_eq!(folder.around(), before);
}

/// A `run:` that fails after a skipped merge: the warning names the command
/// and the edge, and nothing says anything merged.
#[test]
fn a_failed_command_after_a_skipped_merge_claims_no_merge() {
    let _folder = Folder::new();
    write_workflow(
        "publish",
        "transitions:\n  - from: review\n    to: done\n    actions: [merge]\n    run: ['exit 3']\n",
    );
    let mut task = issue(Column::review());
    task.workflow = Some("publish".into());
    task.assigned_to = Some("dev".into());
    shelbi_state::save_task("notes", &task, "body").unwrap();

    let (outcome, warnings) = move_by_hand("done");
    assert!(outcome.moved);
    assert!(!outcome.merge.expect("the edge has a merge").merged());
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(
        warnings[0].starts_with(
            "`t` moved to `done`, but the `review -> done` edge's command failed: \
             external command failed: exit 3: "
        ),
        "{warnings:?}"
    );
    assert!(!warnings[0].contains("merge"), "{warnings:?}");
    assert_eq!(skip_lines().len(), 1);
    let log = std::fs::read_to_string(shelbi_state::events_log_path().unwrap()).unwrap();
    assert!(!log.contains(" merge "), "{log}");
}

/// A repository with no remote: the shipped task workflow's handoff skips the
/// push and the PR, says so once, and its accept merges with plain git.
#[test]
fn a_local_project_skips_the_push_and_the_pr_and_merges_with_git() {
    let folder = Folder::new();
    write_project(&folder.repo, None);
    let project = folder.project();
    assert_eq!(
        shelbi_state::git_host::for_project(&project),
        shelbi_state::git_host::Capabilities::LocalGit { origin: false }
    );
    let workflow = Workflow::from_yaml_str(&format!("name: task\n{STATUSES}{TASK_EDGES}")).unwrap();
    let mut task = issue(Column::in_progress());
    task.branch = Some("t-branch".into());
    git(&folder.repo, &["checkout", "-q", "t-branch"]);
    std::fs::write(folder.repo.join("work.md"), "work\n").unwrap();
    git(&folder.repo, &["add", "work.md"]);
    git(&folder.repo, &["commit", "-q", "-m", "work"]);
    git(&folder.repo, &["checkout", "-q", "main"]);

    let ran = crate::transition::execute_transition_reporting(
        &project, "notes", &task, "", &workflow, "in-progress", "review",
    )
    .unwrap();
    let lines: Vec<&str> = ran.iter().map(|o| o.line.as_str()).collect();
    assert_eq!(lines, ["skipped:no-remote", "skipped:not-on-github"]);
    let logged = skip_lines();
    assert_eq!(logged.len(), 1, "{logged:?}");
    assert!(logged[0].ends_with("skipped=push_branch:no-remote,open_pr:not-on-github"), "{logged:?}");

    // The accept: the push is skipped, the merge runs.
    let gate = crate::transition::run_gated_merge(&project, "notes", &task, "", &workflow, "review", "done", "dev")
        .unwrap()
        .expect("the edge merges");
    assert!(!gate.detail.contains("skipped"), "{}", gate.detail);
    assert_eq!(git(&folder.repo, &["show", "main:work.md"]), "work\n", "the branch merged into main");
    let logged = skip_lines();
    assert_eq!(logged.len(), 2, "{logged:?}");
    assert!(logged[1].ends_with("from=review to=done skipped=push_branch:no-remote"), "{logged:?}");
}

/// A failed edge records no skips: they'd be recorded again by its retry.
#[test]
fn an_edge_that_fails_records_nothing() {
    let folder = Folder::new();
    write_project(&folder.repo, None);
    let project = folder.project();
    let workflow = Workflow::from_yaml_str(&format!("name: task\n{STATUSES}{TASK_EDGES}")).unwrap();
    let mut task = issue(Column::review());
    task.branch = Some("no-such-branch".into());
    let failed = crate::transition::execute_transition(&project, "notes", &task, "", &workflow, "review", "done");
    assert!(failed.is_err(), "{failed:?}");
    let gated = crate::transition::run_gated_merge(&project, "notes", &task, "", &workflow, "review", "done", "dev");
    assert!(gated.is_err(), "{gated:?}");
    assert_eq!(skip_lines(), Vec::<String>::new());
}

/// `requires:` is checked when an issue is started, before anything is
/// written, and says what to do instead.
#[test]
fn a_workflow_that_needs_github_refuses_to_start_and_says_what_to_do() {
    let folder = Folder::new();
    write_workflow("release", "requires: [github]\ntransitions: []\n");
    write_workflow("task", TASK_EDGES);
    let mut task = issue(Column::todo());
    task.id = "release-notes".into();
    task.workflow = Some("release".into());
    shelbi_state::save_task("notes", &task, "body").unwrap();
    let start = MutationKind::Start {
        workspace: Some("dev".into()),
        branch: None,
        reason: None,
        force: false,
        take: false,
    };
    let refused = |folder: &Folder| {
        let before = folder.around();
        let mut sink = RecordingSink::default();
        let why = apply("notes", "release-notes", &start, &mut sink, &mut no_recheck())
            .unwrap_err()
            .to_string();
        let after = shelbi_state::load_task("notes", "release-notes").unwrap().task;
        assert_eq!((after.column, after.branch, after.assigned_to), (Column::todo(), None, None));
        assert_eq!(folder.around(), before);
        why
    };

    // The plan's message, word for word.
    assert!(
        refused(&folder).ends_with(
            "Can't start `release-notes`: its workflow `release` needs GitHub, and\n\
             this project has no Git repository.\n\
             \n  Use another workflow:  shelbi issue edit release-notes --workflow task\
             \n  Or connect GitHub:     Settings ▸ Project ▸ Code host"
        ),
        "{}",
        refused(&folder)
    );

    // A repository off GitHub.
    write_project(&folder.repo, None);
    let why = refused(&folder);
    assert!(why.contains("needs GitHub, and\nthis project isn't on GitHub."), "{why}");
}
