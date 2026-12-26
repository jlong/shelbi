//! A No Git project's workspaces: the folder workspace works in the user's
//! folder, the others in scratch directories, and adding, dispatching onto,
//! renaming, repairing and removing them leaves the user's files as they were.
//!
//! Every folder here is a temp directory of the test's own, and each test runs
//! on two of them ([`in_each_folder`]): a plain one, and one that is a
//! repository all the same, as when the user picks No Git for a repository or
//! runs `git init` later.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use shelbi_core::pool::{ShelbiDir, WorkspaceDir};
use shelbi_core::{Column, Host, Issue, MachineKind, Project};

use crate::folder::AgentDir;
use crate::pool_admin::{LiveOps, PoolOps};

const PROJECT: &str = "handbook";

/// A runner command no machine has, so a start goes as far as checking for it
/// and no further: no test here launches an agent.
const NO_RUNNER: &str = "shelbi-test-no-such-runner";

struct Fixture {
    _home: crate::test_lock::IsolatedHome,
    _tmp: tempfile::TempDir,
    folder: PathBuf,
}

fn write(dir: &Path, rel: &str, body: &str) {
    let path = dir.join(rel);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, body).unwrap();
}

/// The user's own settings, as they wrote them (not as serde would).
const USERS_SETTINGS: &str = "{\n    \"permissions\": { \"allow\": [\"Bash(ls)\"] }\n}\n";

/// What an older Shelbi wrote to a worktree's `.claude/settings.json`: only
/// its hooks. In the user's folder it's a file of theirs like any other.
const LOOKS_LIKE_SHELBIS: &str = "{ \"hooks\": { \"Stop\": [ { \"hooks\": [ { \"type\": \"command\", \"command\": \".shelbi/hooks/stop.sh\" } ] } ] } }\n";

/// Run `test` on a plain folder, then on one that is a repository. No Git means
/// no git either way: none may run in the folder.
fn in_each_folder(test: impl Fn(&Fixture)) {
    for repository in [false, true] {
        eprintln!("the folder is {}", if repository { "a repository" } else { "a plain folder" });
        let f = Fixture::new();
        if repository {
            f.make_repository();
        }
        let calls = GitCalls::watch(&f);
        test(&f);
        calls.none();
    }
}

/// Every `git` run in a fixture's folder or naming it, by any means: a `git`
/// first on this process's `PATH` writes each call down, then runs the real
/// one, so tests on other threads never notice. A call made through a login
/// shell, which can put its own `PATH` first, is recorded by
/// `crate::git::record_git_invocations` instead.
struct GitCalls {
    folder: String,
    /// How many there were already: the fixture's own.
    before: usize,
}

impl GitCalls {
    #[cfg(unix)]
    fn log() -> &'static Path {
        static LOG: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
        LOG.get_or_init(|| {
            let dir = tempfile::tempdir().unwrap().keep();
            let path = std::env::var_os("PATH").unwrap_or_default();
            let git = std::env::split_paths(&path).map(|d| d.join("git")).find(|g| g.is_file()).expect("git on PATH");
            let log = dir.join("calls.log");
            shelbi_state::test_support::write_executable(
                dir.join("git"),
                format!("#!/bin/sh\nprintf '%s\\n' \"$PWD: git $*\" >> '{}'\nexec '{}' \"$@\"\n", log.display(), git.display()),
            );
            let dirs = std::iter::once(dir).chain(std::env::split_paths(&path));
            std::env::set_var("PATH", std::env::join_paths(dirs).unwrap());
            log
        })
    }

    /// The fixture holds the lock every test that changes the environment takes.
    fn watch(f: &Fixture) -> GitCalls {
        #[cfg(unix)]
        GitCalls::log();
        crate::git::record_git_invocations();
        // The temp directory's own name, which is the same through a link.
        let folder = f._tmp.path().file_name().unwrap().to_string_lossy().into_owned();
        let mut calls = GitCalls { folder, before: 0 };
        calls.before = calls.seen().len();
        calls
    }

    fn seen(&self) -> Vec<String> {
        #[cfg(unix)]
        let log = std::fs::read_to_string(GitCalls::log()).unwrap_or_default();
        #[cfg(not(unix))]
        let log = String::new();
        log.lines().filter(|l| l.contains(&self.folder)).map(str::to_string).collect()
    }

    fn none(&self) {
        let mut ran = self.seen().split_off(self.before);
        let by_login_shell = crate::git::take_git_invocations();
        ran.extend(by_login_shell.iter().filter(|argv| matches!(argv[0].as_str(), "git" | "gh")).map(|argv| argv.join(" ")));
        assert_eq!(ran, Vec::<String>::new(), "no git runs in a No Git project's folder");
    }
}

impl Fixture {
    /// A folder with the user's files in it, among them a `.claude/` with
    /// settings and skills of their own (one named as an agent's skill is, one
    /// as Shelbi's own docs skill), and project `handbook` set to No
    /// Git working in it, with workspaces `dev` (the folder workspace),
    /// `side`, a review slot `look`, and `far` on another machine.
    fn new() -> Fixture {
        let home = crate::test_lock::isolated_home();
        let tmp = tempfile::tempdir().unwrap();
        let folder = tmp.path().join("handbook");
        write(&folder, "onboarding/checklist.md", "- [ ] laptop\n");
        write(&folder, "onboarding/old-checklist.md", "old\n");
        write(&folder, ".claude/settings.local.json", USERS_SETTINGS);
        write(&folder, ".claude/skills/mine/SKILL.md", "my skill\n");
        write(&folder, ".claude/skills/shelbi-docs/SKILL.md", "my notes on Shelbi's docs\n");
        write(&folder, ".agents/skills/shelbi-docs/SKILL.md", "the same, for Codex\n");
        write(&folder, ".claude/settings.json", LOOKS_LIKE_SHELBIS);
        write(&folder, ".opencode/plugins/shelbi.js", "// Shelbi's OpenCode plugin. My copy.\n");
        write(&folder, ".env", "TOKEN=mine\n");
        write_project(&folder, Some("none"));
        for (name, rest) in [("task", ""), ("plan", "produces: result\n")] {
            let dir = shelbi_state::workflows_dir(PROJECT).unwrap();
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(
                dir.join(format!("{name}.yaml")),
                format!(
                    "name: {name}\n{rest}statuses:\n\
                     - {{ id: todo, owner: agent, agent: orchestrator }}\n\
                     - {{ id: in-progress, owner: agent, agent: developer }}\n\
                     - {{ id: review, owner: user }}\n\
                     - {{ id: done, owner: user }}\n"
                ),
            )
            .unwrap();
        }
        Fixture { _home: home, _tmp: tmp, folder }
    }

    /// Make the folder a repository with one commit, which holds the user's
    /// notes and none of their `.claude/`, `.agents/` or `.opencode/`. Git's
    /// automatic maintenance is off in it: that runs on in the background after
    /// a git command returns, and its files would show up in a [`snapshot`].
    fn make_repository(&self) {
        for args in [
            &["init", "-q", "-b", "main", "."][..],
            &["config", "maintenance.auto", "false"],
            // The same for a git older than `maintenance.auto`.
            &["config", "gc.auto", "0"],
            &["add", "onboarding"],
            &["-c", "user.email=t@example.com", "-c", "user.name=T", "-c", "commit.gpgsign=false", "commit", "-q", "-m", "notes"],
        ] {
            let out = std::process::Command::new("git").current_dir(&self.folder).args(args).output().unwrap();
            assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        }
    }

    /// The folder without the user's own docs skills, so Shelbi's gets mounted.
    fn without_docs_skills(&self) {
        std::fs::remove_dir_all(self.folder.join(".claude/skills/shelbi-docs")).unwrap();
        std::fs::remove_dir_all(self.folder.join(".agents")).unwrap();
    }

    fn project(&self) -> Project {
        shelbi_state::load_project(PROJECT).unwrap()
    }

    /// Everything in the folder: each file's contents, each link's target,
    /// each directory.
    fn everything(&self) -> BTreeMap<String, String> {
        snapshot(&self.folder)
    }

    /// [`Fixture::everything`] outside Shelbi's `.shelbi/`.
    fn users(&self) -> BTreeMap<String, String> {
        self.everything().into_iter().filter(|(k, _)| !k.starts_with(".shelbi")).collect()
    }
}

fn write_project(folder: &Path, host: Option<&str>) {
    let projects = shelbi_state::projects_dir().unwrap();
    std::fs::create_dir_all(&projects).unwrap();
    let git = host.map(|h| format!("git:\n  host: {h}\n")).unwrap_or_default();
    std::fs::write(
        projects.join(format!("{PROJECT}.yaml")),
        format!(
            "name: {PROJECT}\nrepo: {dir}\n{git}\
             orchestrator:\n  runner: claude\n\
             agent_runners:\n  claude:\n    command: {NO_RUNNER}\n    flags: []\n\
             machines:\n  - name: local\n    kind: local\n    work_dir: {dir}\n  \
             - {{ name: box, kind: ssh, host: box, work_dir: /srv/handbook }}\n\
             workspaces:\n  - {{ name: dev, machine: local }}\n  - {{ name: side, machine: local }}\n  \
             - {{ name: look, machine: local, tags: [review] }}\n  - {{ name: far, machine: box }}\n",
            dir = folder.display()
        ),
    )
    .unwrap();
}

fn snapshot(dir: &Path) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let mut stack = vec![PathBuf::new()];
    while let Some(rel) = stack.pop() {
        let Ok(read) = std::fs::read_dir(dir.join(&rel)) else { continue };
        for e in read.flatten() {
            let rel = rel.join(e.file_name());
            let key = rel.to_string_lossy().replace('\\', "/");
            let meta = e.path().symlink_metadata().unwrap();
            if meta.file_type().is_symlink() {
                out.insert(key, format!("link {}", std::fs::read_link(e.path()).unwrap().display()));
            } else if meta.is_dir() {
                out.insert(key, "dir".into());
                stack.push(rel);
            } else {
                out.insert(key, contents(&e.path()));
            }
        }
    }
    out
}

/// The file at `path` as text, or every byte of one that isn't (git's index).
fn contents(path: &Path) -> String {
    String::from_utf8(std::fs::read(path).unwrap()).unwrap_or_else(|e| format!("{:?}", e.as_bytes()))
}

fn issue(id: &str, workflow: &str) -> Issue {
    let now = chrono::Utc::now();
    Issue {
        id: id.into(),
        title: id.into(),
        column: Column::todo(),
        priority: 0,
        assigned_to: None,
        workflow: Some(workflow.into()),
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

/// What a dispatch onto `workspace` deploys into the directory its agent works
/// in, for a Claude or a Codex agent: the hook scripts, the hooks in
/// `settings.local.json`, and the agent's skills (`mine`, which the user has
/// too, and `extra`) with Shelbi's own.
fn deploy_like_a_dispatch(project: &Project, workspace: &str) {
    let workspace = project.workspace(workspace).unwrap();
    let dir = shelbi_core::pool::workspace_dir(project, project.machine(&workspace.machine).unwrap(), workspace);
    let agent_dir = AgentDir::of(project, &dir);
    agents_skills();
    crate::workspace::deploy_runner_hooks(&Host::Local, agent_dir.path()).unwrap();
    let block = crate::workspace::render_workspace_settings_preferring_agent(project, None).unwrap();
    crate::workspace::wire_settings_local(&Host::Local, agent_dir, &workspace.name, &block).unwrap();
    crate::workspace::compose_and_mount_agent_context(&Host::Local, agent_dir, PROJECT, "developer").unwrap();
}

/// The developer agent: its instructions, and the skills `mine` and `extra`.
fn agents_skills() {
    let skills = shelbi_state::agent_skills_dir(PROJECT, "developer").unwrap();
    write(&skills, "mine/SKILL.md", "Shelbi's skill of the same name\n");
    write(&skills, "extra/SKILL.md", "an agent skill\n");
    write(skills.parent().unwrap(), "instructions.md", "Do the task.\n");
}

/// Shelbi's skill `extra` is mounted in the folder: a link to the agent's own,
/// or on Windows a copy of it.
fn assert_extra_is_mounted(f: &Fixture) {
    let extra = f.folder.join(".claude/skills/extra");
    assert_eq!(std::fs::read_to_string(extra.join("SKILL.md")).unwrap(), "an agent skill\n");
    assert_eq!(extra.symlink_metadata().unwrap().file_type().is_symlink(), cfg!(unix));
}

/// Delete the skill at `path` as the user would, whether it's a link or a copy.
fn delete_skill(path: &Path) {
    if path.symlink_metadata().unwrap().file_type().is_symlink() {
        std::fs::remove_file(path).unwrap();
    } else {
        std::fs::remove_dir_all(path).unwrap();
    }
}

#[test]
fn the_folder_workspace_works_in_the_folder_and_keeps_its_own_files_beside_it() {
    in_each_folder(|f| {
        let p = f.project();
        let local = p.machine("local").unwrap();
        let scratch = |name: &str| f.folder.join(".shelbi/wt").join(name);
        match shelbi_core::pool::workspace_dir(&p, local, p.workspace("dev").unwrap()) {
            WorkspaceDir::Folder { folder, scratch: own } => {
                assert_eq!(folder, f.folder);
                assert_eq!(own.path(), scratch("dev"));
            }
            other => panic!("dev works in the folder: {other:?}"),
        }
        for name in ["side", "look"] {
            let dir = shelbi_core::pool::workspace_dir(&p, local, p.workspace(name).unwrap());
            assert_eq!(dir, WorkspaceDir::Worktree(ShelbiDir::of(local, p.workspace(name).unwrap())));
            assert_eq!(dir.cwd(), scratch(name));
        }
        assert!(ShelbiDir::within(local, &f.folder).is_none(), "the folder is never a workspace directory");
        assert!(ShelbiDir::within(local, &f.folder.join(".shelbi/wt")).is_none());
        assert!(ShelbiDir::within(local, &scratch("dev").join("x")).is_none());

        // With Git, every workspace is a worktree of its own.
        write_project(&f.folder, None);
        let p = f.project();
        assert_eq!(p.folder_workspace(), None);
        let dev = shelbi_core::pool::workspace_dir(&p, p.machine("local").unwrap(), p.workspace("dev").unwrap());
        assert_eq!(dev.cwd(), scratch("dev"));
    });
}

#[test]
fn only_the_folder_workspace_takes_changes_and_every_local_one_takes_results() {
    in_each_folder(|f| {
        let p = f.project();
        for (id, workflow) in [("edit", "task"), ("look-up", "plan")] {
            shelbi_state::save_task(PROJECT, &issue(id, workflow), "body").unwrap();
        }
        let admit = |ws: &str, id: &str| crate::folder::require_admission(&p, p.workspace(ws).unwrap(), id);

        admit("dev", "edit").unwrap();
        let why = admit("side", "edit").unwrap_err().to_string();
        assert!(why.contains("only workspace `dev` works in its folder") && why.contains("Start it on `dev`"), "{why}");
        admit("dev", "look-up").unwrap();
        admit("side", "look-up").unwrap();
        for id in ["edit", "look-up"] {
            let why = admit("far", id).unwrap_err().to_string();
            assert!(why.ends_with(crate::folder::NO_GIT_REMOTE), "{why}");
        }
        let why = crate::folder::require_load(&p, p.workspace("look").unwrap(), "edit").unwrap_err().to_string();
        assert!(why.contains("no branch to serve"), "{why}");

        // A project with Git admits anything anywhere, as before.
        write_project(&f.folder, None);
        let p = f.project();
        crate::folder::require_admission(&p, p.workspace("far").unwrap(), "edit").unwrap();
    });
}

#[test]
fn another_machine_is_refused() {
    in_each_folder(|f| {
        let p = f.project();
        let fields = crate::pool_admin::MachineFields {
            name: "other".into(),
            kind: MachineKind::Ssh,
            host: Some("other".into()),
            work_dir: "/srv/handbook".into(),
            tags: Vec::new(),
        };
        let why = crate::pool_admin::plan_machine(&p, &fields, None).unwrap_err().to_string();
        assert!(why.contains(crate::folder::NO_GIT_REMOTE), "{why}");
        // A path on this machine, which `/srv/handbook` isn't on Windows.
        let work_dir = f._tmp.path().join("elsewhere").to_string_lossy().into_owned();
        let local = crate::pool_admin::MachineFields { kind: MachineKind::Local, host: None, work_dir, ..fields };
        crate::pool_admin::plan_machine(&p, &local, None).unwrap();
    });
}

#[test]
fn adding_dispatching_and_removing_the_folder_workspace_twice_leaves_the_users_files_as_they_were() {
    in_each_folder(|f| {
        let before = f.everything();
        let p = f.project();
        let (local, dev) = (p.machine("local").unwrap(), p.workspace("dev").unwrap());

        for round in 0..2 {
            LiveOps.materialize(&p, local, dev).unwrap();
            LiveOps.wire_hooks(&p, local, dev).unwrap();
            deploy_like_a_dispatch(&p, "dev");

            let mine = f.folder.join(".claude/skills/mine");
            assert!(!mine.symlink_metadata().unwrap().file_type().is_symlink(), "round {round}: the user's skill stays");
            assert_eq!(std::fs::read_to_string(mine.join("SKILL.md")).unwrap(), "my skill\n");
            assert_extra_is_mounted(f);
            let settings = std::fs::read_to_string(f.folder.join(".claude/settings.local.json")).unwrap();
            assert!(settings.contains("Bash(ls)") && settings.contains(".shelbi/hooks/"), "{settings}");
            assert!(f.folder.join(".shelbi/wt/dev").is_dir());
            for (rel, theirs) in [
                (".claude/skills/shelbi-docs/SKILL.md", "my notes on Shelbi's docs\n"),
                (".agents/skills/shelbi-docs/SKILL.md", "the same, for Codex\n"),
                (".claude/settings.json", LOOKS_LIKE_SHELBIS),
            ] {
                assert_eq!(std::fs::read_to_string(f.folder.join(rel)).unwrap(), theirs, "round {round}: {rel}");
            }

            LiveOps.remove_worktree(&p, local, dev).unwrap();
            assert_eq!(f.everything(), before, "round {round}");
        }
    });
}

#[test]
fn a_folder_with_no_claude_settings_gets_none_back() {
    in_each_folder(|f| {
        std::fs::remove_dir_all(f.folder.join(".claude")).unwrap();
        let before = f.everything();
        let p = f.project();
        let (local, dev) = (p.machine("local").unwrap(), p.workspace("dev").unwrap());
        LiveOps.materialize(&p, local, dev).unwrap();
        deploy_like_a_dispatch(&p, "dev");
        assert!(f.folder.join(".claude/settings.local.json").is_file());
        LiveOps.remove_worktree(&p, local, dev).unwrap();
        assert_eq!(f.everything(), before);
    });
}

#[test]
fn an_edit_the_user_made_to_their_settings_meanwhile_stays() {
    in_each_folder(|f| {
        let p = f.project();
        let (local, dev) = (p.machine("local").unwrap(), p.workspace("dev").unwrap());
        LiveOps.materialize(&p, local, dev).unwrap();
        deploy_like_a_dispatch(&p, "dev");
        let path = f.folder.join(".claude/settings.local.json");
        let mut now: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        now["model"] = "opus".into();
        std::fs::write(&path, serde_json::to_string(&now).unwrap()).unwrap();

        LiveOps.remove_worktree(&p, local, dev).unwrap();
        let after: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(after, serde_json::json!({ "permissions": { "allow": ["Bash(ls)"] }, "model": "opus" }));
    });
}

#[test]
fn renaming_the_folder_workspace_moves_only_its_own_directory() {
    in_each_folder(|f| {
        let p = f.project();
        let local = p.machine("local").unwrap();
        let dev = p.workspace("dev").unwrap().clone();
        LiveOps.materialize(&p, local, &dev).unwrap();
        write(&f.folder, ".shelbi/wt/dev/.shelbi/messages/t.log", "hi\n");
        let users = f.users();
        let renamed = shelbi_core::WorkspaceSpec { name: "writer".into(), ..dev.clone() };

        LiveOps.move_worktree(&p, local, &dev, &renamed).unwrap();
        assert_eq!(f.users(), users);
        assert!(!f.folder.join(".shelbi/wt/dev").exists());
        assert_eq!(std::fs::read_to_string(f.folder.join(".shelbi/wt/writer/.shelbi/messages/t.log")).unwrap(), "hi\n");
    });
}

#[test]
fn a_start_makes_the_missing_directory_again_lists_the_folder_and_runs_no_git() {
    in_each_folder(|f| {
        let p = f.project();
        shelbi_state::save_task(PROJECT, &issue("edit", "task"), "Update the checklist.").unwrap();
        let users = f.users();
        let dev = p.workspace("dev").unwrap();
        assert!(!f.folder.join(".shelbi/wt/dev").exists());

        let refused = crate::workspace::start_workspace_on_task(crate::workspace::StartSpec {
            project: &p,
            workspace: dev,
            task_id: "edit",
            checkout: &crate::branch::checkout_for_task(&p, &shelbi_core::default_workflow(), &issue("edit", "task"))
                .unwrap(),
            task_body: "Update the checklist.",
            agent: None,
            launch_override: None,
            fresh_dispatch: true,
            started_by: crate::offline::StartedBy::User,
        })
        .unwrap_err()
        .to_string();
        assert!(refused.contains(NO_RUNNER), "it got as far as the runner: {refused}");
        assert!(f.folder.join(".shelbi/wt/dev").is_dir(), "its own directory is made again");
        assert_eq!(f.users(), users);
        let listed = shelbi_state::folder_listing::load(PROJECT, "edit", shelbi_state::folder_listing::Moment::Start)
            .unwrap()
            .expect("the folder is listed as the issue starts");
        let paths: Vec<&str> = listed.files.keys().map(String::as_str).collect();
        assert_eq!(
            paths,
            [
                ".agents/skills/shelbi-docs/SKILL.md",
                ".claude/settings.json",
                ".claude/skills/mine/SKILL.md",
                ".claude/skills/shelbi-docs/SKILL.md",
                ".env",
                ".opencode/plugins/shelbi.js",
                "onboarding/checklist.md",
                "onboarding/old-checklist.md",
            ]
        );
    });
}

#[test]
fn removing_a_scratch_workspace_leaves_the_folder_workspace_and_the_folder() {
    in_each_folder(|f| {
        let p = f.project();
        let local = p.machine("local").unwrap();
        for name in ["dev", "side"] {
            LiveOps.materialize(&p, local, p.workspace(name).unwrap()).unwrap();
        }
        deploy_like_a_dispatch(&p, "dev");
        write(&f.folder, ".shelbi/wt/side/notes.md", "the worker's own notes\n");
        let users = f.users();

        assert_eq!(LiveOps.worktree(local, p.workspace("dev").unwrap()), crate::pool_admin::WorktreeState::Clean);
        LiveOps.remove_worktree(&p, local, p.workspace("side").unwrap()).unwrap();
        assert!(!f.folder.join(".shelbi/wt/side").exists());
        assert!(f.folder.join(".shelbi/wt/dev").is_dir());
        assert_eq!(f.users(), users, "the folder workspace's hooks and skills stay too");
    });
}

#[test]
fn shelbis_hooks_come_out_of_settings_and_nothing_else_does() {
    let settings = serde_json::json!({
        "permissions": { "allow": ["Bash(ls)"] },
        "hooks": {
            "Stop": [
                { "hooks": [{ "type": "command", "command": "\"$CLAUDE_PROJECT_DIR/.shelbi/hooks/stop.sh\"" }] },
                { "hooks": [{ "type": "command", "command": "say done" }] }
            ],
            "SessionStart": [
                { "hooks": [{ "type": "command", "command": "\"$CLAUDE_PROJECT_DIR/.shelbi/hooks/session-start.sh\"" }] }
            ]
        }
    });
    let out = crate::folder::footprint::without_shelbi_hooks(&settings);
    assert_eq!(
        out,
        serde_json::json!({
            "permissions": { "allow": ["Bash(ls)"] },
            "hooks": { "Stop": [{ "hooks": [{ "type": "command", "command": "say done" }] }] }
        })
    );
    let only = serde_json::json!({ "hooks": { "SessionStart": settings["hooks"]["SessionStart"].clone() } });
    assert_eq!(crate::folder::footprint::without_shelbi_hooks(&only), serde_json::json!({}));
}

#[test]
fn a_footprint_that_names_the_folder_or_climbs_out_of_it_is_never_acted_on() {
    in_each_folder(|f| {
        let outside = f._tmp.path().join("outside.md");
        std::fs::write(&outside, "not the folder's\n").unwrap();
        let users = f.users();
        // Every path here would delete something of the user's if it were acted on.
        let outside_line = outside.to_string_lossy().into_owned();
        let paths = ["", ".", "..", "/", "./", "../outside.md", &outside_line, "onboarding/../..", ".shelbi", ".shelbi/wt"];
        let line = |path: &str| format!("{}\n", serde_json::json!({ "path": path }));
        let mut body: String = paths.iter().map(|p| line(p)).collect();
        body.push_str("onboarding\nnot a line at all\n");
        body.extend(["onboarding", "onboarding/", ".claude", ".env"].map(line));
        write(&f.folder, crate::folder::footprint::FOOTPRINT_REL, &body);
        assert_eq!(crate::folder::footprint::recorded(&f.folder), ["onboarding", "onboarding/", ".claude", ".env"]);

        let p = f.project();
        LiveOps.remove_worktree(&p, p.machine("local").unwrap(), p.workspace("dev").unwrap()).unwrap();
        assert_eq!(f.users(), users, "a recorded entry that doesn't say what Shelbi made stays");
        assert_eq!(std::fs::read_to_string(&outside).unwrap(), "not the folder's\n");
        assert!(crate::folder::footprint::record(&f.folder, "../outside.md").is_err());
    });
}

#[test]
fn a_skill_the_user_puts_where_shelbis_was_is_theirs() {
    in_each_folder(|f| {
        let mut before = f.users();
        let p = f.project();
        let (local, dev) = (p.machine("local").unwrap(), p.workspace("dev").unwrap());
        LiveOps.materialize(&p, local, dev).unwrap();
        deploy_like_a_dispatch(&p, "dev");
        let extra = f.folder.join(".claude/skills/extra");
        assert_extra_is_mounted(f);
        delete_skill(&extra);
        write(&f.folder, ".claude/skills/extra/SKILL.md", "now mine\n");
        before.insert(".claude/skills/extra".into(), "dir".into());
        before.insert(".claude/skills/extra/SKILL.md".into(), "now mine\n".into());

        // Another dispatch leaves it be, and so does taking the workspace away.
        deploy_like_a_dispatch(&p, "dev");
        assert_eq!(std::fs::read_to_string(extra.join("SKILL.md")).unwrap(), "now mine\n");
        LiveOps.remove_worktree(&p, local, dev).unwrap();
        assert_eq!(std::fs::read_to_string(extra.join("SKILL.md")).unwrap(), "now mine\n");
        assert_eq!(f.users(), before, "only Shelbi's own additions went");
    });
}

/// The footprint says entry `rel` has inode `inode`, everything else about it
/// as Shelbi recorded it: what the record looks like when a file system gives
/// the user's entry the number Shelbi's had.
#[cfg(unix)]
fn reuse_inode(f: &Fixture, rel: &str, was: u64) {
    use std::os::unix::fs::MetadataExt;
    let now = f.folder.join(rel).symlink_metadata().unwrap().ino();
    let path = f.folder.join(crate::folder::footprint::FOOTPRINT_REL);
    let body = std::fs::read_to_string(&path).unwrap();
    assert!(body.contains(&was.to_string()), "{body}");
    std::fs::write(&path, body.replace(&was.to_string(), &now.to_string())).unwrap();
}

/// The number of an inode is used again, often at once, so an entry of the
/// user's can have the very one Shelbi's had. It is still the user's: after
/// another dispatch, and after the workspace is removed.
#[cfg(unix)]
#[test]
fn an_entry_of_the_users_with_the_inode_shelbis_had_stays() {
    use std::os::unix::fs::MetadataExt;
    // What Shelbi made, and what the user put there instead.
    let theirs: [(&str, &str); 4] =
        [("extra", "dir"), ("extra", "link"), ("shelbi-docs", "dir"), ("shelbi-docs", "link")];
    in_each_folder(|f| {
        f.without_docs_skills();
        let p = f.project();
        let (local, dev) = (p.machine("local").unwrap(), p.workspace("dev").unwrap());
        for (name, kind) in theirs {
            for dispatch_again in [false, true] {
                let what = format!("a {kind} in place of `{name}`, dispatched again: {dispatch_again}");
                LiveOps.materialize(&p, local, dev).unwrap();
                deploy_like_a_dispatch(&p, "dev");
                let rel = format!(".claude/skills/{name}");
                let path = f.folder.join(&rel);
                let was = path.symlink_metadata().unwrap();
                delete_skill(&path);
                if kind == "dir" {
                    write(&path, "SKILL.md", "mine now\n");
                } else {
                    std::os::unix::fs::symlink(f.folder.join("onboarding"), &path).unwrap();
                }
                let put = snapshot(&f.folder.join(".claude/skills")).into_iter().filter(|(k, _)| k.starts_with(name));
                let put: BTreeMap<String, String> = put.collect();
                reuse_inode(f, &rel, was.ino());

                if dispatch_again {
                    deploy_like_a_dispatch(&p, "dev");
                }
                LiveOps.remove_worktree(&p, local, dev).unwrap();
                let left: BTreeMap<String, String> =
                    snapshot(&f.folder.join(".claude/skills")).into_iter().filter(|(k, _)| k.starts_with(name)).collect();
                assert_eq!(left, put, "{what}");
                assert!(f.folder.join("onboarding/checklist.md").exists(), "{what}");

                delete_skill(&path);
            }
        }
    });
}

/// Shelbi's own skills are copies, not links, and a user can edit one where it
/// is. From then on it's theirs.
#[test]
fn a_copied_skill_the_user_edited_is_theirs() {
    in_each_folder(|f| {
        f.without_docs_skills();
        let mut want = f.everything();
        let p = f.project();
        let (local, dev) = (p.machine("local").unwrap(), p.workspace("dev").unwrap());
        LiveOps.materialize(&p, local, dev).unwrap();
        deploy_like_a_dispatch(&p, "dev");
        // Edited in place, which keeps the inodes; and a file added to the other.
        let claude = f.folder.join(".claude/skills/shelbi-docs");
        let edited = format!("{}\nAnd one more thing.\n", std::fs::read_to_string(claude.join("SKILL.md")).unwrap());
        std::fs::write(claude.join("SKILL.md"), &edited).unwrap();
        let codex = f.folder.join(".agents/skills/shelbi-docs");
        let shelbis = std::fs::read_to_string(codex.join("SKILL.md")).unwrap();
        write(&codex, "notes.md", "mine\n");

        deploy_like_a_dispatch(&p, "dev");
        assert_eq!(std::fs::read_to_string(claude.join("SKILL.md")).unwrap(), edited);
        assert_eq!(std::fs::read_to_string(codex.join("notes.md")).unwrap(), "mine\n");

        LiveOps.remove_worktree(&p, local, dev).unwrap();
        for dir in [".claude/skills/shelbi-docs", ".agents", ".agents/skills", ".agents/skills/shelbi-docs"] {
            want.insert(dir.into(), "dir".into());
        }
        want.insert(".claude/skills/shelbi-docs/SKILL.md".into(), edited);
        want.insert(".agents/skills/shelbi-docs/SKILL.md".into(), shelbis);
        want.insert(".agents/skills/shelbi-docs/notes.md".into(), "mine\n".into());
        assert_eq!(f.everything(), want);
    });
}

/// Untouched, Shelbi's copies are replaced on each dispatch and all go with the
/// workspace.
#[test]
fn shelbis_own_skills_come_and_go() {
    in_each_folder(|f| {
        f.without_docs_skills();
        let before = f.everything();
        let p = f.project();
        let (local, dev) = (p.machine("local").unwrap(), p.workspace("dev").unwrap());
        LiveOps.materialize(&p, local, dev).unwrap();
        for _ in 0..2 {
            deploy_like_a_dispatch(&p, "dev");
            for rel in [".claude/skills/shelbi-docs/SKILL.md", ".agents/skills/shelbi-docs/SKILL.md"] {
                assert!(f.folder.join(rel).is_file(), "{rel}");
            }
        }
        LiveOps.remove_worktree(&p, local, dev).unwrap();
        assert_eq!(f.everything(), before);
    });
}

/// An OpenCode dispatch after a Claude one takes Shelbi's skills out of
/// `.claude/skills/` and `.agents/skills/`, and nothing of the user's.
#[test]
fn an_opencode_dispatch_leaves_the_users_files_as_they_were() {
    in_each_folder(|f| {
        let mut want = f.everything();
        let p = f.project();
        let (local, dev) = (p.machine("local").unwrap(), p.workspace("dev").unwrap());
        LiveOps.materialize(&p, local, dev).unwrap();
        deploy_like_a_dispatch(&p, "dev");
        let extra = f.folder.join(".claude/skills/extra");
        delete_skill(&extra);
        write(&extra, "SKILL.md", "now mine\n");
        want.insert(".claude/skills/extra".into(), "dir".into());
        want.insert(".claude/skills/extra/SKILL.md".into(), "now mine\n".into());

        let dir = shelbi_core::pool::workspace_dir(&p, local, dev);
        let agent_dir = AgentDir::of(&p, &dir);
        crate::workspace::opencode::compose_and_stage_opencode_context(&Host::Local, agent_dir, PROJECT, "developer").unwrap();
        crate::workspace::opencode::deploy_opencode_layer(crate::workspace::opencode::OpenCodeLayerArgs {
            host: &Host::Local,
            dir: agent_dir,
            runner: &p.agent_runners["claude"],
            agent: None,
            project: PROJECT,
            task_id: "edit",
            workspace: "dev",
        })
        .unwrap();
        LiveOps.remove_worktree(&p, local, dev).unwrap();
        assert_eq!(f.everything(), want);
    });
}

/// The Code host can be changed while Shelbi's hooks and skills are in the
/// folder. Removing any of its workspaces then takes them out, though the
/// project has Git by then.
#[test]
fn what_shelbi_added_comes_out_after_the_code_host_is_changed() {
    for repository in [false, true] {
        for removed in ["dev", "side"] {
            let f = Fixture::new();
            f.without_docs_skills();
            if repository {
                f.make_repository();
            }
            let before = f.users();
            let p = f.project();
            let local = p.machine("local").unwrap();
            for name in ["dev", "side"] {
                LiveOps.materialize(&p, local, p.workspace(name).unwrap()).unwrap();
            }
            deploy_like_a_dispatch(&p, "dev");
            assert_ne!(f.users(), before);

            write_project(&f.folder, None);
            let p = f.project();
            assert!(!p.no_git());
            LiveOps.remove_worktree(&p, p.machine("local").unwrap(), p.workspace(removed).unwrap()).unwrap();
            assert_eq!(f.users(), before, "a repository: {repository}, `{removed}` removed");
            for rel in [crate::folder::footprint::FOOTPRINT_REL, crate::folder::footprint::SETTINGS_KEPT_REL] {
                assert!(!f.folder.join(rel).exists(), "{rel}");
            }
        }
    }
}

/// A project with Git never had a footprint, and removing a workspace of one
/// touches nothing in its folder.
#[test]
fn removing_a_workspace_of_a_project_with_git_leaves_its_folder_alone() {
    let f = Fixture::new();
    f.make_repository();
    write_project(&f.folder, None);
    write(&f.folder, ".shelbi/hooks/mine.sh", "echo mine\n");
    let before = f.everything();
    let p = f.project();
    LiveOps.remove_worktree(&p, p.machine("local").unwrap(), p.workspace("dev").unwrap()).unwrap();
    assert_eq!(f.everything(), before);
}

/// The orchestrator of a project with No Git runs in Shelbi's own directory,
/// where nothing is the user's: its skills are kept current, whatever an older
/// Shelbi left there, and no git runs.
#[test]
fn the_orchestrators_own_directory_isnt_the_users_folder() {
    in_each_folder(|f| {
        // Beside the folder, so a stray git would be seen.
        let workdir = f._tmp.path().join("orchestrator");
        write(&workdir, ".claude/skills/shelbi-docs/SKILL.md", "an older Shelbi's\n");
        agents_skills();
        crate::workspace::deploy_agent_context(
            &Host::Local,
            &workdir,
            PROJECT,
            "developer",
            shelbi_core::AwarenessMode::Heartbeat,
            None,
        )
        .unwrap();
        let skill = std::fs::read_to_string(workdir.join(".claude/skills/shelbi-docs/SKILL.md")).unwrap();
        assert_ne!(skill, "an older Shelbi's\n");
        assert!(!workdir.join(crate::folder::footprint::FOOTPRINT_REL).exists());
    });
}

/// A diff is read, and reverted, by git in the workspace's directory, which
/// would act on a repository in or around the folder: every way to open one is
/// refused, and nothing names that repository's branch as the workspace's.
#[test]
fn no_diff_opens_and_no_branch_is_read() {
    use crate::review_session::{self, ReviewContentRole::Diff};
    use crate::workspace_session;
    in_each_folder(|f| {
        shelbi_state::save_task(PROJECT, &Issue { assigned_to: Some("dev".into()), ..issue("edit", "task") }, "b").unwrap();
        let p = f.project();
        for ws in ["dev", "side"] {
            LiveOps.materialize(&p, p.machine("local").unwrap(), p.workspace(ws).unwrap()).unwrap();
            for refused in [
                workspace_session::ensure_content_session(PROJECT, ws, Diff).unwrap_err(),
                workspace_session::open_in_app(PROJECT, ws, Diff).unwrap_err(),
                crate::tools::open_in_app(Diff, &p, &f.folder).unwrap_err(),
                review_session::ensure_content_session(PROJECT, "edit", Diff).unwrap_err(),
                review_session::diff_ready(PROJECT, "edit").unwrap_err(),
            ] {
                assert!(refused.to_string().contains(shelbi_state::git_host::NO_GIT_DIFF), "{ws}: {refused}");
            }
            assert_eq!(workspace_session::workspace_details(PROJECT, ws).unwrap().branch, None);
            assert_eq!(crate::workspace::resolve_idle_workspace(PROJECT, ws).unwrap().branch, None);
        }
        let moved = shelbi_state::load_task(PROJECT, "edit").unwrap().task;
        crate::workspace::detach_assigned_worktree_on_handoff(&p, &moved);
        crate::poller::publish_branch_for_hand_move(&p, &shelbi_core::default_workflow(), &moved).unwrap();
    });
}

/// An issue in review opens as a card with no review slot, listing what it
/// changed in the folder: none of Shelbi's own files, and nothing another issue
/// changed while this one was in review.
#[test]
fn a_review_lists_what_the_issue_changed_in_the_folder() {
    use shelbi_app::source::ReviewOpenTarget;
    use shelbi_app::view::ReviewState;
    use shelbi_state::folder_listing::{ChangeKind, Moment};
    in_each_folder(|f| {
        let p = f.project();
        let (local, dev) = (p.machine("local").unwrap(), p.workspace("dev").unwrap());
        let in_review = |id: &str, workflow: &str| {
            let issue = Issue { assigned_to: Some("dev".into()), column: Column::review(), ..issue(id, workflow) };
            shelbi_state::save_task(PROJECT, &issue, "body").unwrap();
            issue
        };
        let list = |id: &str, moment| crate::folder::record_listing(&p, dev, local, id, moment);
        let open = |id: &str| match crate::review_session::review_open_target(PROJECT, id).unwrap() {
            ReviewOpenTarget::Result(info) => info,
            other => panic!("a card, not {other:?}"),
        };
        let files = |id: &str| -> Vec<(String, ChangeKind)> {
            let changes = open(id).folder.unwrap().changes.unwrap();
            assert_eq!(changes.total, changes.files.len());
            changes.files.into_iter().map(|c| (c.path, c.kind)).collect()
        };
        let row = |issue: &Issue| {
            let queue = vec![shelbi_state::load_task(PROJECT, &issue.id).unwrap()];
            let row = crate::sidebar_model::split_reviews(PROJECT, queue).remove(0);
            assert_eq!((row.state, row.location), (ReviewState::Serving, None), "it needs no slot");
            row.result.unwrap().line()
        };

        // Moved into review by hand without ever starting: there is no list.
        let edit = in_review("edit", "task");
        let info = open("edit");
        assert!(info.result_optional && info.rounds.is_empty());
        let folder = info.folder.unwrap();
        assert_eq!((folder.path.as_str(), folder.changes), (f.folder.to_str().unwrap(), None));
        assert_eq!(row(&edit), "Changes not listed");

        list("edit", Moment::Start);
        LiveOps.materialize(&p, local, dev).unwrap();
        deploy_like_a_dispatch(&p, "dev");
        // The dispatch above made the project's `agents/`, with only the
        // developer in it. The workflows name this one too.
        let orchestrator = shelbi_state::agent_skills_dir(PROJECT, "orchestrator").unwrap();
        write(orchestrator.parent().unwrap(), "instructions.md", "Hand out the work.\n");
        write(&f.folder, "onboarding/checklist.md", "- [x] laptop\n- [ ] badge\n");
        write(&f.folder, "onboarding/laptop-setup.md", "new\n");
        std::fs::remove_file(f.folder.join("onboarding/old-checklist.md")).unwrap();
        // Moved to review by hand: the move lists the folder, as a ready
        // handoff does.
        crate::poller::publish_branch_for_hand_move(&p, &shelbi_core::default_workflow(), &edit).unwrap();
        let round_one = [
            ("onboarding/checklist.md".to_string(), ChangeKind::Modified),
            ("onboarding/laptop-setup.md".to_string(), ChangeKind::Added),
            ("onboarding/old-checklist.md".to_string(), ChangeKind::Deleted),
        ];
        assert_eq!(files("edit"), round_one);
        assert_eq!(row(&edit), "3 files changed");

        // Another issue takes the folder, then this one is sent back.
        list("other", Moment::Start);
        write(&f.folder, "travel.md", "the other issue's\n");
        list("other", Moment::Handoff);
        list("edit", Moment::Start);
        write(&f.folder, "onboarding/badge.md", "round two\n");
        list("edit", Moment::Handoff);
        let mut both = round_one.to_vec();
        both.insert(0, ("onboarding/badge.md".to_string(), ChangeKind::Added));
        assert_eq!(files("edit"), both);

        // A result the worker wrote takes the row's line.
        let wrote = shelbi_core::IssueResult::parse("Split the checklist.\n").unwrap();
        shelbi_state::save_result(PROJECT, "edit", Some("dev"), &wrote).unwrap();
        assert_eq!(row(&edit), "✓ Split the checklist.");
        assert_eq!(open("edit").rounds.len(), 1);

        // An issue that hands off a result has files to show only if it
        // changed some.
        let look = in_review("look-up", "plan");
        list("look-up", Moment::Start);
        list("look-up", Moment::Handoff);
        let info = open("look-up");
        assert_eq!((info.result_optional, info.folder), (false, None));
        assert_eq!(row(&look), "No result yet");
        write(&f.folder, "stray.md", "oops\n");
        list("look-up", Moment::Handoff);
        assert_eq!(files("look-up"), [("stray.md".to_string(), ChangeKind::Added)]);

        // A workflow that can't be loaded doesn't send it looking for a slot.
        std::fs::remove_dir_all(orchestrator.parent().unwrap()).unwrap();
        shelbi_state::load_workflow(PROJECT, "task").unwrap_err();
        assert_eq!(files("edit"), both);
    });
}
