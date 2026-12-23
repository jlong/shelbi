//! The same workflow files in every kind of project: a plain folder, a local
//! repository and a GitHub project. In each, over the real binary, `shelbi init`
//! makes the project, a real `shelbi daemon` watches it, and a stub agent takes
//! six issues: one goes all the way through a workflow that lists every built-in
//! action and a `run:`, one is canceled on the shipped `task`, one finishes on the
//! shipped `subtask`, one is accepted on an edge whose `run:` fails, one is
//! answered on the shipped `research`, and one is on a workflow that needs GitHub
//! (`Plans/standalone-project-workflows.md`, issue B9). Another, never started, is
//! what the commands that act on a branch are asked about.
//!
//! Runs on macOS, Linux and Windows. GitHub is a stand-in: `gh` is a script that
//! keeps one pull request in files, and `git@github.com:acme/widgets.git` reaches
//! a bare repository on disk through `core.sshCommand`. Everything lives under one
//! temp directory; nothing reaches the network, the real `~/.shelbi` or a live hub.

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use shelbi_app::activity;
use shelbi_core::platform::{ipc::UnixStream, send_signal, signal};
use shelbi_state::test_support::write_executable;

mod common;
use common::tmp_dir;

const BIN: &str = env!("CARGO_BIN_EXE_shelbi");

/// Long enough for a loaded machine; a test only waits this long to fail.
const SETTLE: Duration = Duration::from_secs(120);

/// The one workflow file. `run:` reads the file the issue changed, by its path in
/// the project.
const SHIP: &str = "\
name: ship
statuses:
  - { id: todo, owner: agent, agent: orchestrator }
  - { id: in-progress, owner: agent, agent: developer }
  - { id: review, owner: user }
  - { id: done, owner: user }
transitions:
  - { from: in-progress, to: review, actions: [push_branch, open_pr] }
  - from: review
    to: done
    actions: [push_branch, merge, delete_branch]
    run: ['cp docs/page.md \"$SHELBI_WORKTREE/.shelbi/shipped.md\"']
git:
  base_branch: main
  branch: ship/{{id}}
";

/// A workflow that can't do without GitHub.
const RELEASE: &str = "\
name: release
requires: [github]
statuses:
  - { id: todo, owner: agent, agent: orchestrator }
  - { id: in-progress, owner: agent, agent: developer }
  - { id: review, owner: user }
  - { id: done, owner: user }
transitions:
  - { from: in-progress, to: review, actions: [push_branch, open_pr] }
  - { from: review, to: done, actions: [merge] }
";

/// An accept whose `run:` fails after its merge.
const DEPLOY: &str = "\
name: deploy
statuses:
  - { id: todo, owner: agent, agent: orchestrator }
  - { id: in-progress, owner: agent, agent: developer }
  - { id: review, owner: user }
  - { id: done, owner: user }
transitions:
  - { from: in-progress, to: review, actions: [push_branch, open_pr] }
  - { from: review, to: done, actions: [merge], run: ['echo no deploy key >&2; exit 3'] }
git:
  base_branch: main
  branch: deploy/{{id}}
";

/// The agent. An issue whose workflow hands off a result gets one; any other
/// changes `docs/page.md`, and commits it where there is a branch to commit to.
const AGENT: &str = r#"#!/bin/sh
case "$1" in --version) echo '2.1.0 (Claude Code)'; exit 0 ;; esac
# What `issue start` takes as the agent at work.
printf '\033]0;shelbi:working\007* Working (esc to interrupt)\n'
own=${SHELBI_WORKSPACE_DIR:-.}/.shelbi
mkdir -p "$own"
case "$TASK_ID" in
  answer) printf 'Tuesday.\n\nThe calendar says so.\n' > "$own/result.md" ;;
  *)
    printf '%s\n' "$TASK_ID" > docs/page.md
    if git symbolic-ref -q HEAD > /dev/null 2>&1; then
      git add docs/page.md && git commit -q -m "docs: $TASK_ID"
    fi ;;
esac
printf '%s\n' "$TASK_ID" > "$own/shelbi-ready.tmp"
mv "$own/shelbi-ready.tmp" "$own/shelbi-ready"
exec sleep 600
"#;

/// `gh` with one pull request, #7, kept in files. It merges by moving the base in
/// the bare repository, as GitHub does.
const GH: &str = r#"#!/bin/sh
cd '@ROOT@/gh' || exit 1
printf '%s\n' "$*" >> calls
repo='@ROOT@/origin/acme/widgets.git'
opt() { want=$1; shift; while [ $# -gt 1 ]; do [ "$1" = "$want" ] && { printf '%s\n' "$2"; return; }; shift; done; }
is() { [ "$(cat state 2>/dev/null)" = "$1" ] && [ "$(opt --head "$@")" = "$(cat head)" ]; }
[ ! -e signed-out ] || { echo 'To get started with GitHub CLI, please run:  gh auth login' >&2; exit 4; }
case "$1 $2 $*" in
  "api user "*) echo tester ;;
  "repo view "*) printf 'R_1\nacme/widgets\nhttps://github.com/acme/widgets\n' ;;
  "pr create "*)
    opt --head "$@" > head; opt --base "$@" > base; opt --title "$@" > title
    echo OPEN > state; echo https://github.com/acme/widgets/pull/7 ;;
  "pr list "*"--state open"*) ! is OPEN "$@" || echo 7 ;;
  "pr list "*"--state merged"*) ! is MERGED "$@" || echo "7 $(cat sha) $(cat sha) 2026-01-01T00:00:00Z $(cat base)" ;;
  "pr list "*) echo '[]' ;;
  "pr view "*changedFiles*) echo 1 ;;
  "pr view "*baseRefName*) cat base ;;
  "pr view "*mergeCommit*) echo "$(cat state) $(cat sha 2>/dev/null)" ;;
  "pr view "*title*) cat title ;;
  "pr view "*url*) echo https://github.com/acme/widgets/pull/7 ;;
  "pr merge "*)
    head=$(cat head); base=$(cat base)
    git -C "$repo" merge-base --is-ancestor "$base" "$head" || { echo 'not mergeable' >&2; exit 1; }
    git -C "$repo" commit-tree "$head^{tree}" -p "$base" -m "$(opt --subject "$@")" > sha || exit 1
    git -C "$repo" update-ref "refs/heads/$base" "$(cat sha)"; echo MERGED > state ;;
  "pr close "*) echo CLOSED > state ;;
  *) echo "no stand-in for: gh $*" >&2; exit 1 ;;
esac
"#;

/// `ssh git@github.com "git-upload-pack 'acme/widgets.git'"`, without the network.
const SSH: &str = "#!/bin/sh\nfor command; do :; done\ncd '@ROOT@/origin' && eval \"$command\"\n";

/// A login shell that keeps the `PATH` it was given: the system's profile would
/// put a real `gh` before the stand-in.
#[cfg(unix)]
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

#[derive(Clone, Copy, PartialEq, Debug)]
enum Kind {
    /// No Git at all.
    Folder,
    /// A repository with no remote.
    Local,
    /// A repository whose `origin` is on GitHub.
    Github,
}

struct Hub {
    kind: Kind,
    root: PathBuf,
    daemon: Option<Child>,
}

impl Hub {
    fn new(kind: Kind) -> Hub {
        // One directory a hub, and short, so a session socket's path fits.
        static HUBS: AtomicU32 = AtomicU32::new(0);
        let n = HUBS.fetch_add(1, Ordering::Relaxed);
        let root = tmp_dir().join(format!("swp{n}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for dir in ["home", "bin", "t", "gh", "work/docs", "origin/acme"] {
            std::fs::create_dir_all(root.join(dir)).unwrap();
        }
        let hub = Hub { kind, root, daemon: None };
        let at_root = |script: &str| script.replace("@ROOT@", &slashes(&hub.root));
        write_executable(hub.root.join("bin/gh"), at_root(GH));
        write_executable(hub.root.join("bin/claude"), AGENT);
        write_executable(hub.root.join("ssh"), at_root(SSH));
        // `init` looks for a program by its extension there. The config names the
        // script itself, which Git's `sh` runs.
        #[cfg(windows)]
        write_executable(hub.root.join("bin/claude.cmd"), "@echo 2.1.0 (Claude Code)\r\n");
        #[cfg(unix)]
        {
            write_executable(hub.root.join("bin/login-shell"), LOGIN_SHELL);
            std::os::unix::fs::symlink(BIN, hub.root.join("bin/shelbi")).unwrap();
        }

        std::fs::write(hub.work().join("README.md"), "The team handbook.\n").unwrap();
        std::fs::write(hub.work().join("docs/page.md"), "one\n").unwrap();
        if kind != Kind::Folder {
            hub.git(&["init", "-q", "-b", "main"]);
            hub.git(&["add", "-A"]);
            hub.git(&["commit", "-q", "-m", "one"]);
        }
        if kind == Kind::Github {
            hub.git(&["init", "-q", "--bare", "-b", "main", &slashes(&hub.origin())]);
            hub.git(&["config", "core.sshCommand", &format!("sh '{}'", slashes(&hub.root.join("ssh")))]);
            hub.git(&["remote", "add", "origin", "git@github.com:acme/widgets.git"]);
            hub.git(&["push", "-q", "-u", "origin", "main"]);
        }

        let mut init = vec!["init", "-y", "--project", "demo", "--mode", "global", "--issue-tracker", "file-system"];
        if kind == Kind::Folder {
            init.push("--no-git");
        }
        let said = ok(&init, &hub.command(BIN, &init).output().unwrap());
        if kind == Kind::Folder {
            assert!(!said.to_lowercase().contains("merg"), "there is nothing to merge: {said}");
        }
        // The login shell a worker starts in may put another `claude` first.
        let config = hub.root.join("home/projects/demo.yaml");
        let text = std::fs::read_to_string(&config).unwrap();
        let named = text.replacen("command: claude", &format!("command: {}", slashes(&hub.root.join("bin/claude"))), 1);
        assert_ne!(named, text, "{text}");
        std::fs::write(&config, named).unwrap();
        std::fs::write(hub.workflow("ship"), SHIP).unwrap();
        std::fs::write(hub.workflow("release"), RELEASE).unwrap();
        std::fs::write(hub.workflow("deploy"), DEPLOY).unwrap();
        if kind != Kind::Folder {
            hub.shelbi(&["workspace", "add", "dev"]);
        }
        hub
    }

    fn work(&self) -> PathBuf {
        self.root.join("work")
    }

    fn origin(&self) -> PathBuf {
        self.root.join("origin/acme/widgets.git")
    }

    fn workflow(&self, name: &str) -> PathBuf {
        self.root.join(format!("home/projects/demo/workflows/{name}.yaml"))
    }

    /// `program` in the project's folder, with nothing of the test's own
    /// environment but what Windows can't run without.
    fn command(&self, program: &str, args: &[&str]) -> Command {
        let mut path = vec![self.root.join("bin")];
        let mut cmd = Command::new(program);
        cmd.env_clear();
        #[cfg(unix)]
        {
            path.extend(["/usr/bin", "/bin", "/usr/sbin", "/sbin"].map(PathBuf::from));
            cmd.env("SHELL", self.root.join("bin/login-shell"));
        }
        #[cfg(windows)]
        {
            // The caller's own PATH, less a real `gh`.
            let own = std::env::var_os("PATH").unwrap_or_default();
            path.extend(std::env::split_paths(&own).filter(|dir| !dir.join("gh.exe").is_file()));
            for key in ["SystemRoot", "SystemDrive", "windir", "ComSpec", "PATHEXT", "COMPUTERNAME", "ProgramFiles"] {
                if let Some(value) = std::env::var_os(key) {
                    cmd.env(key, value);
                }
            }
            for key in ["USERPROFILE", "APPDATA", "LOCALAPPDATA"] {
                cmd.env(key, self.root.join("home"));
            }
            for key in ["TEMP", "TMP"] {
                cmd.env(key, self.root.join("t"));
            }
        }
        cmd.args(args)
            .current_dir(self.work())
            .env("PATH", std::env::join_paths(path).unwrap())
            .env("HOME", self.root.join("home"))
            .env("SHELBI_HOME", self.root.join("home"))
            .env("TMPDIR", self.root.join("t"))
            .env("USER", "tester")
            .env("USERNAME", "tester")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_NAME", "T")
            .env("GIT_AUTHOR_EMAIL", "t@example.com")
            .env("GIT_COMMITTER_NAME", "T")
            .env("GIT_COMMITTER_EMAIL", "t@example.com")
            .env("SHELBI_NO_RETIRE_UNITS", "1")
            .stdin(Stdio::null());
        cmd
    }

    fn try_shelbi(&self, args: &[&str]) -> Output {
        let args: Vec<&str> = ["-p", "demo"].iter().chain(args).copied().collect();
        self.command(BIN, &args).output().unwrap()
    }

    fn shelbi(&self, args: &[&str]) -> String {
        ok(args, &self.try_shelbi(args))
    }

    fn git(&self, args: &[&str]) -> String {
        ok(args, &self.command("git", args).output().unwrap())
    }

    fn start_daemon(&mut self) {
        // Keep the daemon up: the idle monitor exits when no project is open.
        std::fs::write(self.root.join("home/projects/demo/state.json"), br#"{"open":true}"#).unwrap();
        let log = std::fs::File::create(self.root.join("daemon.log")).unwrap();
        let child = self
            .command(BIN, &["daemon", "run"])
            .stdout(log.try_clone().unwrap())
            .stderr(log)
            .spawn()
            .unwrap();
        self.daemon = Some(child);
        let sock = self.root.join("home/hub.sock");
        wait_for("the daemon", || UnixStream::connect(&sock).ok());
    }

    /// File `id` on `workflow` and start it.
    fn try_start(&self, id: &str, workflow: &str) -> Output {
        self.shelbi(&["issue", "add", id, "--id", id, "--workflow", workflow, "--status", "todo"]);
        self.try_shelbi(&["issue", "start", id, "--workspace", "dev"])
    }

    /// File `id` on `workflow`, start it, and wait for its agent's handoff.
    fn hand_off(&self, id: &str, workflow: &str) {
        ok(&["issue", "start", id], &self.try_start(id, workflow));
        wait_for("the handoff", || (self.field(id, "column").as_deref() == Some("review")).then_some(()));
    }

    /// `key`'s value in the issue's file.
    fn field(&self, id: &str, key: &str) -> Option<String> {
        let dir = self.root.join("home/projects/demo");
        let text = std::fs::read_to_string(dir.join(format!("issues/{id}.md")))
            .or_else(|_| std::fs::read_to_string(dir.join(format!("tasks/{id}.md"))))
            .expect("the issue's file");
        text.lines().find_map(|l| l.strip_prefix(&format!("{key}: "))).map(|v| v.trim().to_string())
    }

    /// Move `id` and say where it is.
    fn accept(&self, id: &str, to: &str) {
        self.shelbi(&["issue", "move", id, "--to", to]);
        assert_eq!(self.field(id, "column").as_deref(), Some(to));
    }

    /// What `id`'s edges skipped, an entry an edge.
    fn skipped(&self, id: &str) -> Vec<String> {
        let events = std::fs::read_to_string(self.root.join("home/events.log")).unwrap_or_default();
        events
            .lines()
            .filter(|l| l.contains(&format!(" actions-skipped task={id} ")))
            .map(|l| l.split_once(" skipped=").unwrap().1.to_string())
            .collect()
    }

    /// What Activity says about `id`, a "verb title" a row, oldest first.
    fn activity(&self, id: &str) -> Vec<String> {
        let events = std::fs::read_to_string(self.root.join("home/events.log")).unwrap_or_default();
        let about = [format!(" task={id} "), format!(" task_transition id={id} ")];
        let events: Vec<_> = events
            .lines()
            .filter(|l| about.iter().any(|a| l.contains(a.as_str())))
            .map(activity::parse_event_line)
            .collect();
        let feed = activity::build_feed(&events, &Default::default(), &Default::default(), chrono::Utc::now());
        let mut rows: Vec<String> = feed.rows().map(|r| format!("{} {}", r.verb, r.title)).collect();
        rows.reverse();
        rows
    }

    /// Everything `gh` was asked, its reads included.
    fn gh_calls(&self) -> String {
        std::fs::read_to_string(self.root.join("gh/calls")).unwrap_or_default()
    }

    /// The pull requests' life so far: what `gh` was told to do, less its reads.
    fn pull_request(&self) -> Vec<String> {
        let calls = self.gh_calls();
        let done = |l: &str| ["pr create", "pr merge", "pr close"].into_iter().find(|verb| l.starts_with(verb));
        calls.lines().filter_map(done).map(str::to_string).collect()
    }

    fn branches(&self) -> Vec<String> {
        let all = self.git(&["for-each-ref", "--format=%(refname:short)", "refs/heads"]);
        all.lines().map(str::to_string).collect()
    }

    /// `docs/page.md` as the project has it now: in its folder, or on `main`.
    fn page(&self) -> String {
        match self.kind {
            Kind::Folder => std::fs::read_to_string(self.work().join("docs/page.md")).unwrap(),
            Kind::Local => self.git(&["show", "main:docs/page.md"]),
            Kind::Github => self.git(&["-C", &slashes(&self.origin()), "show", "main:docs/page.md"]),
        }
    }
}

impl Drop for Hub {
    fn drop(&mut self) {
        // Only what this test started: its own child, then the sessions its home
        // names.
        if let Some(mut daemon) = self.daemon.take() {
            let _ = daemon.kill();
            let _ = daemon.wait();
        }
        for s in shelbi_client::list(&self.root.join("home/sessions")).unwrap_or_default() {
            if s.alive && s.meta.pid > 1 {
                let _ = send_signal(s.meta.pid, signal::SIGTERM);
            }
        }
        if std::thread::panicking() {
            for log in ["daemon.log", "home/events.log", "gh/calls"] {
                eprintln!("{log}:\n{}", std::fs::read_to_string(self.root.join(log)).unwrap_or_default());
            }
        }
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

/// `path` as a shell script and git take it on every system.
fn slashes(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

fn ok(args: &[&str], out: &Output) -> String {
    let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
    assert!(out.status.success(), "{args:?}: {}{}", text(&out.stdout), text(&out.stderr));
    text(&out.stdout)
}

fn wait_for<T>(what: &str, mut f: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + SETTLE;
    loop {
        if let Some(v) = f() {
            return v;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[test]
fn the_same_workflow_files_run_in_a_plain_folder() {
    runs_every_workflow(Hub::new(Kind::Folder));
}

#[test]
fn the_same_workflow_files_run_in_a_local_repository() {
    runs_every_workflow(Hub::new(Kind::Local));
}

#[test]
fn the_same_workflow_files_run_in_a_github_project() {
    runs_every_workflow(Hub::new(Kind::Github));
}

fn runs_every_workflow(mut hub: Hub) {
    let kind = hub.kind;
    // One value for each kind of project.
    fn by<T>(kind: Kind, folder: T, local: T, github: T) -> T {
        match kind {
            Kind::Folder => folder,
            Kind::Local => local,
            Kind::Github => github,
        }
    }
    hub.start_daemon();

    // Every action, and a `run:` after them.
    hub.hand_off("change", "ship");
    assert_eq!(hub.page(), by(kind, "change\n", "one\n", "one\n"), "a folder has the change at once");
    hub.accept("change", "done");
    assert_eq!(hub.page(), "change\n");
    let own = by(kind, ".shelbi/shipped.md", ".shelbi/wt/dev/.shelbi/shipped.md", ".shelbi/wt/dev/.shelbi/shipped.md");
    let shipped = std::fs::read_to_string(hub.work().join(own));
    assert_eq!(shipped.unwrap(), "change\n", "`run:` ran where the change is");
    assert_eq!(
        hub.skipped("change"),
        by(
            kind,
            vec!["push_branch:no-git,open_pr:no-git", "push_branch:no-git,merge:no-git,delete_branch:no-git"],
            vec!["push_branch:no-remote,open_pr:not-on-github", "push_branch:no-remote"],
            vec![],
        )
    );
    assert_eq!(hub.field("change", "branch").as_deref(), by(kind, None, Some("ship/change"), Some("ship/change")));
    assert_eq!(hub.pull_request(), by(kind, vec![], vec![], vec!["pr create", "pr merge"]));

    // The shipped `task`, canceled at its review.
    hub.hand_off("drop", "task");
    hub.accept("drop", "canceled");
    assert_eq!(hub.page(), by(kind, "drop\n", "change\n", "change\n"), "only a folder can't leave a change out");
    assert_eq!(
        hub.skipped("drop"),
        by(
            kind,
            vec!["push_branch:no-git,open_pr:no-git", "close_pr:no-git,delete_branch:no-git"],
            vec!["push_branch:no-remote,open_pr:not-on-github", "close_pr:not-on-github"],
            vec![],
        )
    );
    assert_eq!(hub.pull_request().len(), by(kind, 0, 0, 4), "opened, and closed: {:?}", hub.pull_request());

    // The shipped `subtask`, done with no review. Activity says it merged only
    // where it did.
    match kind {
        Kind::Folder => {}
        Kind::Local => drop(hub.git(&["branch", "task/parent", "main"])),
        Kind::Github => drop(hub.git(&["push", "-q", "origin", "origin/main:refs/heads/task/parent"])),
    }
    let piece = ["issue", "add", "piece", "--id", "piece", "--workflow", "subtask", "--status", "todo"];
    hub.shelbi(&piece);
    hub.shelbi(&["issue", "edit", "piece", "--param", "task=parent"]);
    hub.shelbi(&["issue", "start", "piece", "--workspace", "dev"]);
    wait_for("the subtask to finish", || (hub.field("piece", "column").as_deref() == Some("done")).then_some(()));
    assert_eq!(
        hub.skipped("piece"),
        by(kind, vec!["push_branch:no-git,merge:no-git"], vec!["push_branch:no-remote"], vec![])
    );
    let said = hub.activity("piece");
    let says = |what: &str| said.iter().any(|row| row.to_lowercase().contains(what));
    assert_eq!(says("merged"), by(kind, false, true, true), "{said:?}");
    assert_eq!(says("skipped"), by(kind, true, true, false), "{said:?}");

    // An accept whose `run:` fails: the issue is done, and the warning names the
    // command, and a merge only where there was one.
    hub.hand_off("ship-it", "deploy");
    let accepted = hub.try_shelbi(&["issue", "move", "ship-it", "--to", "done"]);
    let warned = String::from_utf8_lossy(&accepted.stderr);
    assert!(accepted.status.success(), "{warned}");
    assert_eq!(hub.field("ship-it", "column").as_deref(), Some("done"));
    assert!(warned.contains("echo no deploy key >&2; exit 3"), "it names the command: {warned}");
    match kind {
        Kind::Folder => {
            assert!(warned.contains("`ship-it` moved to `done`, but the `review -> done` edge's command failed"), "{warned}");
            assert!(!warned.contains("merge"), "{warned}");
        }
        _ => assert!(warned.contains("post-merge cleanup for `ship-it` failed (merge already landed)"), "{warned}"),
    }

    // The commands that act on a branch, on an issue that has none.
    hub.shelbi(&["issue", "add", "idle", "--id", "idle", "--workflow", "task", "--status", "todo"]);
    let asked = hub.gh_calls();
    let refusal = |args: &[&str]| {
        let out = hub.try_shelbi(args);
        assert!(!out.status.success(), "{args:?}");
        String::from_utf8_lossy(&out.stderr).into_owned()
    };
    let no_git = "project `demo` has no Git";
    let no_branch = "task `idle` has no branch";
    let merge = refusal(&["action", "merge", "idle"]);
    assert!(merge.contains(by(kind, no_git, no_branch, no_branch)), "{merge}");
    match kind {
        // Off GitHub there is no pull request to open, branch or not.
        Kind::Local => assert_eq!(hub.shelbi(&["action", "open-pr", "idle"]).trim(), "skipped:not-on-github"),
        _ => {
            let open = refusal(&["action", "open-pr", "idle"]);
            assert!(open.contains(by(kind, no_git, "", no_branch)), "{open}");
        }
    }
    if kind == Kind::Folder {
        let probe = refusal(&["zen", "probe", "idle"]);
        assert!(probe.starts_with(&format!("zen probe: {no_git}")), "nothing comes before it: {probe}");
        assert_eq!(hub.gh_calls(), asked, "GitHub isn't asked");
        assert_eq!(asked, "", "nor was it for anything else");
    }

    // The shipped `research`: a written result, and nothing else.
    let branches = || if kind == Kind::Folder { Vec::new() } else { hub.branches() };
    let before = (hub.page(), branches(), hub.pull_request());
    hub.hand_off("answer", "research");
    let result = hub.shelbi(&["issue", "result", "answer"]);
    assert!(result.contains("succeeded") && result.contains("Tuesday."), "{result}");
    hub.accept("answer", "done");
    assert_eq!((hub.page(), branches(), hub.pull_request()), before, "no branch, commit or pull request");
    assert_eq!((hub.field("answer", "branch"), hub.skipped("answer")), (None, vec![]));

    // A workflow that needs GitHub starts only where there is one.
    let started = hub.try_start("release", "release");
    let said = String::from_utf8_lossy(&started.stderr);
    let refused = by(kind, Some("this project has no Git repository"), Some("this project isn't on GitHub"), None);
    match refused {
        Some(why) => {
            assert!(!started.status.success());
            assert!(said.contains("needs GitHub") && said.contains(why), "{said}");
            assert!(said.contains("shelbi issue edit release --workflow task"), "{said}");
            assert_eq!(hub.field("release", "column").as_deref(), Some("todo"));
        }
        None => assert!(started.status.success(), "{said}"),
    }
    if kind == Kind::Folder {
        assert!(!hub.work().join(".git").exists());
    }
}

/// `gh` signed out is a failure, never a skip: the issue stays where it is, says
/// why, and lands once `gh` works again.
#[test]
fn a_github_project_that_is_signed_out_waits_and_says_why() {
    let mut hub = Hub::new(Kind::Github);
    hub.start_daemon();
    hub.hand_off("change", "ship");
    let signed_out = hub.root.join("gh/signed-out");
    std::fs::write(&signed_out, "").unwrap();
    let refused = hub.try_shelbi(&["issue", "move", "change", "--to", "done"]);
    let said = String::from_utf8_lossy(&refused.stderr);
    assert!(!refused.status.success() && said.contains("gh auth login"), "{said}");
    assert_eq!((hub.field("change", "column").as_deref(), hub.page().as_str()), (Some("review"), "one\n"));
    assert_eq!(hub.skipped("change"), [""; 0]);

    std::fs::remove_file(&signed_out).unwrap();
    hub.accept("change", "done");
    assert_eq!(hub.page(), "change\n");
}
