//! Deploying a revision that already exists, start to done, over the real
//! binary: `shelbi init` creates the project, a real `shelbi daemon` watches it,
//! `shelbi issue start` puts a stub agent in a workspace, its result hands the
//! issue off, and accepting it finishes the issue. No branch or commit is made
//! on the way (`Plans/standalone-project-workflows.md`, issue A7).
//!
//! The workflows and the deploy script are the ones the deployment guide shows
//! (`site/content/docs/guides/understanding-workflows/deployment.mdx`), read out
//! of the page, so what people copy from it is what runs here.
//!
//! Everything lives under one temp directory: its own Shelbi home, `HOME`, repo
//! and origin. Nothing reaches the real `~/.shelbi` or the live hub.

// Unix only: the agent and `gh` are `#!/bin/sh` stubs, and so is the guide's script.
#![cfg(unix)]

use std::path::PathBuf;
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

use shelbi_state::test_support::write_executable;

const BIN: &str = env!("CARGO_BIN_EXE_shelbi");

/// Long enough for a loaded machine; a test only waits this long to fail.
const SETTLE: Duration = Duration::from_secs(90);

/// The guide's fenced block that names `file` in a comment on its first or second
/// line.
fn from_the_guide(file: &str) -> String {
    let page = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../site/content/docs/guides/understanding-workflows/deployment.mdx"
    );
    let page = std::fs::read_to_string(page).unwrap_or_else(|e| panic!("{page}: {e}"));
    let block = page
        .split("```")
        .skip(1)
        .step_by(2)
        .find(|block| block.lines().skip(1).take(2).any(|l| l.starts_with('#') && l.contains(file)))
        .unwrap_or_else(|| panic!("the deployment guide shows no `{file}`"));
    // The fence's own line names the language.
    block.split_once('\n').unwrap().1.to_string()
}

struct Hub {
    root: PathBuf,
    daemon: Option<Child>,
}

impl Hub {
    /// A project made by `shelbi init`, on `main` with `v1.0.0` tagged one commit
    /// behind it, with one workspace whose agent is `script`.
    fn new(tag: &str, script: &str) -> Self {
        // Short, so a session socket's path fits.
        let root = PathBuf::from(format!("/tmp/srd-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for dir in ["home", "bin", "work", "t"] {
            std::fs::create_dir_all(root.join(dir)).unwrap();
        }
        let hub = Hub { root, daemon: None };
        std::os::unix::fs::symlink(BIN, hub.root.join("bin/shelbi")).unwrap();
        write_executable(hub.root.join("bin/gh"), "#!/bin/sh\nexit 1\n");
        // `claude --version` is asked at init; any other start is a dispatch.
        // The busy line is what tells `issue start` the agent took its prompt.
        write_executable(
            hub.root.join("bin/claude"),
            format!(
                "#!/bin/sh\ncase \"$1\" in --version) echo '2.0.0 (Claude Code)'; exit 0 ;; esac\n\
                 set -eu\necho '* Working (esc to interrupt)'\n{script}\n\
                 printf '%s\\n' ship-it > .shelbi/shelbi-ready.tmp\n\
                 mv .shelbi/shelbi-ready.tmp .shelbi/shelbi-ready\nexec sleep 600\n"
            ),
        );

        // The project folder: its deploy command writes down what is live.
        write_executable(
            hub.work().join("deploy.sh"),
            "#!/bin/sh\nset -eu\n[ ! -e \"$DEPLOY_ROOT/down\" ] || { echo 'production is down' >&2; exit 3; }\n\
             git rev-parse \"$2^{commit}\" > \"$DEPLOY_ROOT/live-$1\"\n"
                .replace("$DEPLOY_ROOT", &hub.root.display().to_string()),
        );
        write_executable(hub.work().join("deploy-approved.sh"), from_the_guide("deploy-approved.sh"));
        std::fs::write(hub.work().join("app.txt"), "one\n").unwrap();
        hub.git(&["init", "-q", "-b", "main"]);
        hub.git(&["add", "-A"]);
        hub.git(&["commit", "-q", "-m", "one"]);
        hub.git(&["tag", "v1.0.0"]);
        std::fs::write(hub.work().join("app.txt"), "two\n").unwrap();
        hub.git(&["commit", "-q", "-am", "two"]);
        let origin = hub.root.join("origin.git").display().to_string();
        hub.git(&["init", "-q", "--bare", "-b", "main", &origin]);
        hub.git(&["remote", "add", "origin", &origin]);
        hub.git(&["push", "-q", "-u", "origin", "main", "v1.0.0"]);

        hub.shelbi(&["init", "-y", "--project", "demo", "--mode", "global"]);
        // The login shell a worker starts in may put another `claude` first.
        let config = hub.root.join("home/projects/demo.yaml");
        let text = std::fs::read_to_string(&config).unwrap();
        let stub = format!("command: {}", hub.root.join("bin/claude").display());
        let named = text.replacen("command: claude", &stub, 1);
        assert_ne!(named, text, "{text}");
        std::fs::write(&config, named).unwrap();
        for name in ["deploy", "release"] {
            std::fs::write(hub.workflow(name), from_the_guide(&format!("{name}.yaml"))).unwrap();
        }
        hub.shelbi(&["-p", "demo", "workspace", "add", "alpha"]);
        hub
    }

    fn work(&self) -> PathBuf {
        self.root.join("work")
    }

    fn workflow(&self, name: &str) -> PathBuf {
        self.root.join(format!("home/projects/demo/workflows/{name}.yaml"))
    }

    /// `program` with nothing of the test's own environment.
    fn command(&self, program: &str, args: &[&str]) -> Command {
        let mut cmd = Command::new(program);
        cmd.args(args)
            .current_dir(self.work())
            .env_clear()
            .env("PATH", format!("{}:/usr/bin:/bin:/usr/sbin:/sbin", self.root.join("bin").display()))
            .env("HOME", self.root.join("home"))
            .env("SHELBI_HOME", self.root.join("home"))
            .env("TMPDIR", self.root.join("t"))
            .env("SHELL", "/bin/sh")
            .env("USER", "tester")
            .env("GIT_AUTHOR_NAME", "T")
            .env("GIT_AUTHOR_EMAIL", "t@example.com")
            .env("GIT_COMMITTER_NAME", "T")
            .env("GIT_COMMITTER_EMAIL", "t@example.com")
            .env("SHELBI_NO_RETIRE_UNITS", "1")
            .stdin(Stdio::null());
        cmd
    }

    fn try_shelbi(&self, args: &[&str]) -> Output {
        self.command(BIN, args).output().unwrap()
    }

    fn shelbi(&self, args: &[&str]) -> String {
        ok(args, &self.try_shelbi(args))
    }

    fn git(&self, args: &[&str]) -> String {
        ok(args, &self.command("git", args).output().unwrap())
    }

    fn start_daemon(&mut self) {
        let state = self.root.join("home/projects/demo/state.json");
        // Keep the daemon up: the idle monitor exits when no project is open.
        std::fs::write(state, br#"{"open":true}"#).unwrap();
        let log = std::fs::File::create(self.root.join("daemon.log")).unwrap();
        let child = self
            .command(BIN, &["daemon", "run"])
            .stdout(log.try_clone().unwrap())
            .stderr(log)
            .spawn()
            .unwrap();
        self.daemon = Some(child);
        let sock = self.root.join("home/hub.sock");
        self.wait_for("the daemon", || std::os::unix::net::UnixStream::connect(&sock).ok());
    }

    /// File `ship-it` on `workflow` and start it, then wait for its worker's
    /// result to put it in review.
    fn dispatch(&mut self, workflow: &str) {
        self.start_daemon();
        self.shelbi(&[
            "-p", "demo", "issue", "add", "Ship it", "--id", "ship-it", "--workflow", workflow, "--status", "todo",
        ]);
        self.shelbi(&["-p", "demo", "issue", "start", "ship-it", "--workspace", "alpha"]);
        self.wait_for("the handoff", || (self.status() == "review").then_some(()));
    }

    fn issue(&self) -> String {
        std::fs::read_to_string(self.root.join("home/projects/demo/issues/ship-it.md"))
            .or_else(|_| std::fs::read_to_string(self.root.join("home/projects/demo/tasks/ship-it.md")))
            .expect("the issue's file")
    }

    /// The issue's status id, from its file.
    fn status(&self) -> String {
        let text = self.issue();
        let line = text.lines().find_map(|l| l.strip_prefix("column: ").or_else(|| l.strip_prefix("status: ")));
        line.unwrap_or_else(|| panic!("no status in {text}")).trim().to_string()
    }

    /// The commit live in `environment`, if any deploy reached it.
    fn live(&self, environment: &str) -> Option<String> {
        let text = std::fs::read_to_string(self.root.join(format!("live-{environment}"))).ok()?;
        Some(text.trim().to_string())
    }

    /// Every branch and tag of the project and its origin, and the commits they
    /// hold.
    fn history(&self) -> Vec<String> {
        let origin = self.root.join("origin.git").display().to_string();
        vec![
            self.git(&["for-each-ref", "refs/heads", "refs/tags"]),
            self.git(&["rev-list", "--all"]),
            self.git(&["-C", &origin, "for-each-ref"]),
        ]
    }

    fn events(&self) -> String {
        std::fs::read_to_string(self.root.join("home/events.log")).unwrap_or_default()
    }

    fn wait_for<T>(&self, what: &str, mut f: impl FnMut() -> Option<T>) -> T {
        let deadline = Instant::now() + SETTLE;
        loop {
            if let Some(v) = f() {
                return v;
            }
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(100));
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
                unsafe {
                    libc::kill(s.meta.pid as libc::pid_t, libc::SIGTERM);
                }
            }
        }
        if std::thread::panicking() {
            eprintln!("daemon log:\n{}", std::fs::read_to_string(self.root.join("daemon.log")).unwrap_or_default());
            eprintln!("events:\n{}", self.events());
        }
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn ok(args: &[&str], out: &Output) -> String {
    let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
    assert!(out.status.success(), "{args:?}: {}{}", text(&out.stdout), text(&out.stderr));
    text(&out.stdout)
}

/// Deploy, then confirm: the agent deploys while the issue is in progress and
/// its result is the record.
#[test]
fn a_deployed_revision_is_recorded_reviewed_and_done_with_no_branch_or_commit() {
    let mut hub = Hub::new(
        "confirm",
        "./deploy.sh staging v1.0.0\n\
         printf '%s\\n' 'Deployed v1.0.0 to staging.' > .shelbi/result.md",
    );
    // A new project ships `research`, the other workflow that hands off a result.
    assert!(hub.workflow("research").exists());
    let before = hub.history();
    let revision = hub.git(&["rev-parse", "v1.0.0^{commit}"]).trim().to_string();

    hub.dispatch("deploy");
    assert_eq!(hub.live("staging"), Some(revision), "the agent deployed the tagged revision");
    let result = hub.shelbi(&["-p", "demo", "issue", "result", "ship-it"]);
    assert!(result.contains("succeeded") && result.contains("Deployed v1.0.0 to staging."), "{result}");

    hub.shelbi(&["-p", "demo", "issue", "move", "ship-it", "--to", "done"]);
    assert_eq!(hub.status(), "done");
    assert!(!hub.issue().contains("branch:"), "no branch is saved on the issue: {}", hub.issue());
    assert_eq!(hub.history(), before, "no branch, commit or push");
}

/// Approve, then deploy: the result is a plan, and accepting it runs the deploy.
#[test]
fn accepting_a_plan_deploys_the_revision_it_names_and_a_failed_deploy_stays_in_review() {
    let mut hub = Hub::new(
        "approve",
        "printf '%s\\n' 'v1.0.0 is ready.' '' 'Revision: v1.0.0' > .shelbi/result.md",
    );
    let before = hub.history();
    let revision = hub.git(&["rev-parse", "v1.0.0^{commit}"]).trim().to_string();

    hub.dispatch("release");
    assert_eq!(hub.live("production"), None, "nothing is deployed before the accept");
    // Copying the recipe leaves nothing for the orchestrator to ask about.
    let findings = hub.root.join("home/config-upgrade-findings.json");
    assert!(!findings.exists(), "{}", std::fs::read_to_string(&findings).unwrap_or_default());

    let accept = ["-p", "demo", "issue", "move", "ship-it", "--to", "done"];
    let down = hub.root.join("down");
    std::fs::write(&down, "").unwrap();
    let refused = hub.try_shelbi(&accept);
    let said = String::from_utf8_lossy(&refused.stderr);
    assert!(!refused.status.success() && said.contains("production is down"), "{said}");
    assert_eq!((hub.status().as_str(), hub.live("production")), ("review", None));

    std::fs::remove_file(&down).unwrap();
    hub.shelbi(&accept);
    assert_eq!(hub.status(), "done");
    assert_eq!(hub.live("production"), Some(revision), "the plan's revision, not the newest");
    assert_eq!(hub.history(), before, "no branch, commit or push");
}
