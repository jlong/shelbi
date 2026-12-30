//! A project with No Git, end to end: a real `shelbi daemon`, a plain folder
//! and an agent that edits a file in it. The issue goes from todo to done with
//! no `git` or `gh` to run: both are stubs that write down every call and
//! fail. It does so again with a folder that is a repository all the same, where
//! git would have something to answer for, and in a project made by each of
//! `shelbi init --no-git`, the TUI's form and the desktop's wizard.
//!
//! Everything lives under one temp directory. Nothing reaches the real
//! `~/.shelbi`, the real hub, or a real project folder.

#![cfg(unix)]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use shelbi_app::new_project::{FolderCheck, GitSetup, NewProject, Repo};
use shelbi_orchestrator::project_create::{self, Attempt, NullReporter};

const BIN: &str = env!("CARGO_BIN_EXE_shelbi");

/// Long enough for a loaded machine; a test only waits this long to fail.
const SETTLE: Duration = Duration::from_secs(120);

/// `git` and `gh`: write down the call, and fail as a missing tool would.
const STUB_TOOL: &str = "#!/bin/sh\nprintf '%s\\n' \"$0 $*\" >> \"$TOOL_LOG\"\nexit 127\n";

/// The agent: says it's working (the title Shelbi's launch looks for, kept
/// for as long as it runs), edits
/// the checklist in the folder it was started in, writes a result and the
/// ready marker in its workspace's own directory, then waits as an agent does.
/// It notes where it ran and what it was told.
const STUB_AGENT: &str = r#"#!/bin/sh
[ "$1" = --version ] && { echo '2.1.0 (Claude Code)'; exit 0; }
printf '\033]0;shelbi:working\007'
{ pwd; printf 'WS=%s\nDIR=%s\n' "$SHELBI_WORKSPACE" "$SHELBI_WORKSPACE_DIR"; } > "$AGENT_LOG"
printf '%s\n' "$@" > "$AGENT_LOG.prompt"
printf -- '- [x] laptop\n- [ ] badge\n' > onboarding/checklist.md
mkdir -p "$SHELBI_WORKSPACE_DIR/.shelbi"
printf 'Checked the laptop off\n\nAnd added the badge.\n' > "$SHELBI_WORKSPACE_DIR/.shelbi/result.md"
printf '%s\n' "$TASK_ID" > "$SHELBI_WORKSPACE_DIR/.shelbi/shelbi-ready.tmp"
mv "$SHELBI_WORKSPACE_DIR/.shelbi/shelbi-ready.tmp" "$SHELBI_WORKSPACE_DIR/.shelbi/shelbi-ready"
exec sleep 600
"#;

/// `$SHELL`: `-lc <command>` runs it, and with nothing to run it prints its
/// environment.
const LOGIN_SHELL: &str = r#"#!/bin/sh
while [ $# -gt 0 ]; do
  case "$1" in
    -*c) exec /bin/sh -c "$2" ;;
    -*) shift ;;
    *) break ;;
  esac
done
exec env
"#;

struct Hub {
    root: PathBuf,
    daemon: Option<Child>,
    /// The project has a second workspace, which can't change files.
    side: bool,
}

/// Where a project comes from.
#[derive(Clone, Copy, PartialEq)]
enum From {
    /// Written by hand; with `repository`, its folder has a `.git` in it.
    Yaml { repository: bool },
    Init,
    Tui,
    Desktop,
}

impl Hub {
    fn new(from: From) -> Hub {
        let repository = from == From::Yaml { repository: true };
        // Short, so a session socket's path fits.
        let kind = match from {
            From::Yaml { repository: true } => "r",
            From::Yaml { repository: false } => "p",
            From::Init => "i",
            From::Tui => "t",
            From::Desktop => "d",
        };
        let root = PathBuf::from(format!("/tmp/sjf-{kind}{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for dir in ["home/projects/handbook", "bin", "t", "handbook/onboarding"] {
            std::fs::create_dir_all(root.join(dir)).unwrap();
        }
        for tool in ["git", "gh"] {
            shelbi_state::test_support::write_executable(root.join("bin").join(tool), STUB_TOOL);
        }
        shelbi_state::test_support::write_executable(root.join("bin/claude"), STUB_AGENT);
        std::os::unix::fs::symlink(BIN, root.join("bin/shelbi")).unwrap();
        // The daemon takes its PATH from a login shell, and starts the agent
        // in one: this one runs what it's given in `sh`, with the stubs' PATH
        // and nothing else.
        shelbi_state::test_support::write_executable(root.join("bin/login-shell"), LOGIN_SHELL);

        let folder = root.join("handbook");
        std::fs::write(folder.join("onboarding/checklist.md"), "- [ ] laptop\n").unwrap();
        std::fs::write(folder.join("README.md"), "The team handbook.\n").unwrap();
        // The user's own Claude settings, written their way.
        std::fs::create_dir_all(folder.join(".claude")).unwrap();
        std::fs::write(folder.join(".claude/settings.local.json"), "{ \"model\": \"opus\" }\n").unwrap();
        // And files of theirs where Shelbi puts its own in a worktree.
        std::fs::write(
            folder.join(".claude/settings.json"),
            "{ \"hooks\": { \"Stop\": [ { \"hooks\": [ { \"type\": \"command\", \"command\": \".shelbi/hooks/stop.sh\" } ] } ] } }\n",
        )
        .unwrap();
        for skill in [".claude/skills/shelbi-docs", ".agents/skills/shelbi-docs"] {
            std::fs::create_dir_all(folder.join(skill)).unwrap();
            std::fs::write(folder.join(skill).join("SKILL.md"), "my own notes\n").unwrap();
        }
        if repository {
            for args in [
                &["init", "-q", "-b", "main", "."][..],
                // Or the commit starts maintenance that runs on after it, and
                // its lock file shows up in one of the listings compared below.
                &["config", "maintenance.auto", "false"],
                // The same for a git older than `maintenance.auto`.
                &["config", "gc.auto", "0"],
                &["add", "README.md"],
                &["-c", "user.email=t@example.com", "-c", "user.name=T", "-c", "commit.gpgsign=false", "commit", "-q", "-m", "init"],
            ] {
                ok(&Command::new("git").current_dir(&folder).args(args).output().unwrap());
            }
        }
        let hub = Hub { root, daemon: None, side: matches!(from, From::Yaml { .. }) };
        match from {
            From::Yaml { .. } => hub.write_project(),
            From::Init => {
                let out = ok(&hub.shelbi(&["init", "-y", "--no-git", "--root", &folder.to_string_lossy()]).output().unwrap());
                assert!(out.contains("no Git: one issue changes files at a time"), "{out}");
                // The folder check asks Git whether it's a repository (and
                // goes on when there's no Git to ask); nothing else runs.
                let calls = hub.tool_calls();
                assert!(calls.lines().all(|l| l.ends_with("rev-parse --git-dir")), "{calls}");
                let _ = std::fs::remove_file(hub.root.join("tools.log"));
            }
            From::Tui => hub.create(tui_plan(&folder)),
            From::Desktop => hub.create(desktop_plan(&folder)),
        }
        assert!(repository || !folder.join(".git").exists());
        // Keep the daemon up: the idle monitor exits when no project is open.
        std::fs::write(hub.root.join("home/projects/handbook/state.json"), br#"{"open":true}"#).unwrap();
        hub
    }

    /// Create `plan`'s project with the engine the TUI and the desktop app
    /// run in their own process.
    fn create(&self, plan: NewProject) {
        // The home is the process's.
        static ENV: Mutex<()> = Mutex::new(());
        let _env = ENV.lock().unwrap_or_else(PoisonError::into_inner);
        std::env::set_var("SHELBI_HOME", self.root.join("home"));
        let made = project_create::create_project(&plan, Attempt::New, &mut NullReporter);
        std::env::remove_var("SHELBI_HOME");
        assert_eq!(made.unwrap(), "handbook");
    }

    fn write_project(&self) {
        let (root, folder) = (&self.root, self.folder());
        std::fs::write(
            root.join("home/projects/handbook.yaml"),
            format!(
                "name: handbook\nrepo: {f}\ngit:\n  host: none\n\
                 orchestrator:\n  runner: claude\n\
                 agent_runners:\n  claude:\n    command: claude\n    flags: []\n\
                 machines:\n  - {{ name: local, kind: local, work_dir: {f} }}\n\
                 workspaces:\n  - {{ name: dev, machine: local, runner: claude }}\n  \
                 - {{ name: side, machine: local, runner: claude }}\n",
                f = folder.display()
            ),
        )
        .unwrap();
        let instructions = root.join("home/projects/handbook/agents/developer/instructions.md");
        std::fs::create_dir_all(instructions.parent().unwrap()).unwrap();
        std::fs::write(instructions, "Do the task.\n").unwrap();
    }

    fn folder(&self) -> PathBuf {
        self.root.join("handbook")
    }

    fn shelbi(&self, args: &[&str]) -> Command {
        let mut cmd = Command::new(BIN);
        cmd.args(args)
            .current_dir(self.folder())
            .env_clear()
            .env("PATH", format!("{}:/usr/bin:/bin:/usr/sbin:/sbin", self.root.join("bin").display()))
            .env("HOME", self.root.join("home"))
            .env("SHELBI_HOME", self.root.join("home"))
            .env("TMPDIR", self.root.join("t"))
            .env("SHELL", "/bin/sh")
            .env("USER", "tester")
            .env("TOOL_LOG", self.root.join("tools.log"))
            .env("AGENT_LOG", self.root.join("agent.log"))
            .env("SHELBI_NO_RETIRE_UNITS", "1")
            .env("SHELBI_ASKPASS", "never")
            .stdin(Stdio::null());
        cmd
    }

    fn start_daemon(&mut self) {
        let log = std::fs::File::create(self.root.join("daemon.log")).unwrap();
        let child = self
            .shelbi(&["daemon", "run"])
            .env("SHELL", self.root.join("bin/login-shell"))
            .stdout(log.try_clone().unwrap())
            .stderr(log)
            .spawn()
            .unwrap();
        self.daemon = Some(child);
    }

    fn status(&self) -> String {
        let out = ok(&self.shelbi(&["-p", "handbook", "issue", "show", "t"]).output().unwrap());
        out.lines()
            .find_map(|l| l.trim().strip_prefix("column:").or_else(|| l.trim().strip_prefix("status:")))
            .map(|s| s.trim().to_string())
            .unwrap_or_default()
    }

    fn tool_calls(&self) -> String {
        std::fs::read_to_string(self.root.join("tools.log")).unwrap_or_default()
    }
}

impl Drop for Hub {
    fn drop(&mut self) {
        // Only what this test started: its daemon, then the sessions its
        // home's records name.
        if let Some(mut daemon) = self.daemon.take() {
            let _ = daemon.kill();
            let _ = daemon.wait();
        }
        for s in shelbi_client::list(&self.root.join("home/sessions")).unwrap_or_default() {
            if s.alive && s.meta.pid > 1 {
                unsafe {
                    libc::kill(s.meta.pid as libc::pid_t, libc::SIGTERM);
                }
            }
        }
        if std::thread::panicking() {
            eprintln!("daemon log:\n{}", std::fs::read_to_string(self.root.join("daemon.log")).unwrap_or_default());
            eprintln!("events:\n{}", std::fs::read_to_string(self.root.join("home/events.log")).unwrap_or_default());
        }
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn ok(out: &Output) -> String {
    assert!(
        out.status.success(),
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn wait_for<T>(what: &str, mut f: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + SETTLE;
    loop {
        if let Some(v) = f() {
            return v;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// Every file under `dir` but Shelbi's `.shelbi/`, with its contents. A link
/// reads as where it points.
fn files(dir: &Path) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let mut stack = vec![PathBuf::new()];
    while let Some(rel) = stack.pop() {
        for e in std::fs::read_dir(dir.join(&rel)).unwrap().flatten() {
            let rel = rel.join(e.file_name());
            if rel == Path::new(".shelbi") {
                continue;
            }
            let kind = e.file_type().unwrap();
            if kind.is_symlink() {
                out.insert(rel.to_string_lossy().into_owned(), format!("-> {}", std::fs::read_link(e.path()).unwrap().display()));
            } else if kind.is_dir() {
                stack.push(rel);
            } else {
                out.insert(rel.to_string_lossy().into_owned(), String::from_utf8(std::fs::read(e.path()).unwrap()).unwrap_or_else(|e| format!("{:?}", e.as_bytes())));
            }
        }
    }
    out
}

#[test]
fn an_issue_in_a_plain_folder_goes_from_todo_to_done_with_no_git() {
    goes_from_todo_to_done(Hub::new(From::Yaml { repository: false }));
}

#[test]
fn an_issue_in_a_folder_that_is_a_repository_goes_from_todo_to_done_with_no_git() {
    goes_from_todo_to_done(Hub::new(From::Yaml { repository: true }));
}

#[test]
fn an_issue_goes_from_todo_to_done_in_a_project_made_by_init_no_git() {
    goes_from_todo_to_done(Hub::new(From::Init));
}

#[test]
fn an_issue_goes_from_todo_to_done_in_a_project_the_tui_made_without_git() {
    goes_from_todo_to_done(Hub::new(From::Tui));
}

#[test]
fn an_issue_goes_from_todo_to_done_in_a_project_the_desktop_made_without_git() {
    goes_from_todo_to_done(Hub::new(From::Desktop));
}

/// What `check_folder` finds for the project's folder, read as the front ends
/// read it but for the names already taken (a home it must not look in).
fn plain_folder(folder: &Path) -> FolderCheck {
    FolderCheck {
        path: folder.to_path_buf(),
        name: Some("handbook".into()),
        slug: Some("handbook".into()),
        repo: Some(Repo::NotGit),
        problem: None,
        in_repo_dir: folder.join(".shelbi"),
        global_dir: None,
        facts: Default::default(),
    }
}

/// The TUI's form for `folder`: "Use it without Git", then Return to the end.
fn tui_plan(folder: &Path) -> NewProject {
    use shelbi_app::overlay::add_project::{Detected, Form, Step};
    use shelbi_state::keymap::{Key, KeyChord, Mods};
    let press = |form: &mut Form, key| form.handle_key(KeyChord::new(key, Mods::NONE));
    let mut form = Form::new(folder);
    for c in "handbook".chars() {
        press(&mut form, Key::Char(c));
    }
    form.set_detected(&folder.to_string_lossy(), Detected::NotGitRepo);
    assert_eq!(press(&mut form, Key::Enter), Step::Validate);
    form.folder_checked(plain_folder(folder));
    press(&mut form, Key::Down);
    assert_eq!(press(&mut form, Key::Enter), Step::Validate);
    form.folder_checked(plain_folder(folder));
    form.folder_valid();
    press(&mut form, Key::Enter);
    assert_eq!(press(&mut form, Key::Enter), Step::Submit);
    form.plan().unwrap()
}

/// The desktop's wizard for `folder`, the same way.
fn desktop_plan(folder: &Path) -> NewProject {
    use shelbi_app::add_project_wizard::{Action, Focus, Origin, Wizard};
    let mut w = Wizard::new(Origin::Workspace, None);
    w.folder_picked(Some(folder));
    let key = w.check_due().unwrap();
    w.begin_check(key.clone());
    w.finish_check(key, plain_folder(folder));
    w.activate(Focus::Git(GitSetup::Without));
    w.primary();
    w.primary();
    let Action::Create(request) = w.primary() else { panic!("Create Project") };
    request.plan
}

fn goes_from_todo_to_done(mut hub: Hub) {
    hub.start_daemon();
    let before = files(&hub.folder());
    ok(&hub
        .shelbi(&["-p", "handbook", "issue", "add", "Tick the checklist", "--id", "t", "--status", "todo"])
        .output()
        .unwrap());

    // A changes issue only goes to the folder workspace.
    if hub.side {
        let side = hub.shelbi(&["-p", "handbook", "issue", "start", "t", "--workspace", "side"]).output().unwrap();
        assert!(!side.status.success());
        let why = String::from_utf8_lossy(&side.stderr);
        assert!(why.contains("only workspace `dev` works in its folder"), "{why}");
    }

    ok(&hub.shelbi(&["-p", "handbook", "issue", "start", "t", "--workspace", "dev"]).output().unwrap());
    wait_for("the handoff", || (hub.status() == "review").then_some(()));

    let ran = std::fs::read_to_string(hub.root.join("agent.log")).unwrap();
    // `init` records the folder's real path, which `/tmp` isn't on a Mac.
    let real = |path: &str| std::fs::canonicalize(path).unwrap();
    let folder = std::fs::canonicalize(hub.folder()).unwrap();
    let ran: Vec<&str> = ran.lines().collect();
    assert_eq!((real(ran[0]), ran[1]), (folder.clone(), "WS=dev"));
    assert_eq!(real(ran[2].strip_prefix("DIR=").unwrap()), folder.join(".shelbi/wt/dev"));
    let prompt = std::fs::read_to_string(hub.root.join("agent.log.prompt")).unwrap();
    assert!(prompt.contains("This project has no Git") && !prompt.contains("git commit"), "{prompt}");

    ok(&hub.shelbi(&["-p", "handbook", "issue", "move", "t", "--to", "done"]).output().unwrap());
    assert_eq!(hub.status(), "done");

    assert_eq!(hub.tool_calls(), "", "no git or gh ran");
    let edited = |files: BTreeMap<String, String>| {
        let mut want = files;
        want.insert("onboarding/checklist.md".to_string(), "- [x] laptop\n- [ ] badge\n".to_string());
        want
    };
    // Shelbi's hooks and skills are in `.claude/` until the workspace goes.
    let mine = |files: BTreeMap<String, String>| -> BTreeMap<String, String> {
        files.into_iter().filter(|(k, _)| !k.starts_with(".claude/")).collect()
    };
    let theirs = mine(files(&hub.folder()));
    assert_eq!(theirs, edited(mine(before.clone())), "the agent's edit is there, and nothing else of theirs changed");

    let listing = |moment: &str| {
        let path = hub.root.join("home/projects/handbook/folder-listings/t").join(format!("{moment}.json"));
        let json: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        json["files"]["onboarding/checklist.md"]["size"].as_u64().unwrap()
    };
    assert_eq!((listing("start"), listing("handoff")), (13, 25));
    let changes = std::fs::read(hub.root.join("home/projects/handbook/folder-listings/t/changes.json")).unwrap();
    let changes: serde_json::Value = serde_json::from_slice(&changes).unwrap();
    assert_eq!(
        changes,
        serde_json::json!({ "total": 1, "files": [{ "path": "onboarding/checklist.md", "kind": "modified" }] }),
        "the review lists the agent's edit and none of Shelbi's own files"
    );
    let result = ok(&hub.shelbi(&["-p", "handbook", "issue", "result", "t"]).output().unwrap());
    assert!(result.contains("Checked the laptop off"), "{result}");

    // Taking the folder workspace away takes what Shelbi added with it, and
    // nothing of the user's.
    ok(&hub.shelbi(&["-p", "handbook", "workspace", "rm", "dev", "--force"]).output().unwrap());
    assert_eq!(files(&hub.folder()), edited(before));
    assert!(!hub.folder().join(".shelbi").exists());
    assert_eq!(hub.tool_calls(), "", "no git or gh ran");
}
