//! Two machines for the tests of what a worker on another machine asks of its
//! hub: each a Shelbi home of its own under one temp directory, the hub's with a
//! real `shelbi daemon`. Only `ssh` is stubbed: it runs the remote command
//! locally, in the worker's home, so the hub's relay, its look at the worker's
//! session and its prompt to it are the real ones. The worker's commands get the
//! environment a dispatch gives them, with the hub's socket for an address.
//!
//! Nothing reaches the real `~/.shelbi`, the real hub, or a real host.

// Each test binary uses part of this.
#![allow(dead_code)]

pub mod worker;

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

const BIN: &str = env!("CARGO_BIN_EXE_shelbi");

/// Long enough for a loaded machine; a test only waits this long to fail.
const SETTLE: Duration = Duration::from_secs(90);

/// The network: the remote command, in the worker's home. A forwarded socket is
/// a link to the hub's, put in place whole: the daemon's polls each make it again
/// while a worker's command may be connecting. `-O` asks after a master
/// connection, which there never is.
const STUB_SSH: &str = r#"#!/bin/sh
while [ $# -gt 0 ]; do
  case "$1" in
    -O) exit 255 ;;
    -R)
      case "$2" in /*) at="${2%%:*}"; ln -sf "${2#*:}" "$at.$$" && mv -f "$at.$$" "$at" ;; esac
      shift 2 ;;
    -o|-L|-S|-p|-l|-F|-i) shift 2 ;;
    --) shift; break ;;
    -*) shift ;;
    *) shift; break ;;
  esac
done
[ "$1" = -- ] && shift
exec /usr/bin/env -i HOME="$FAR_HOME" SHELBI_HOME="$FAR_HOME" SHELL=/bin/sh PATH="$PATH" TMPDIR="$TMPDIR" /bin/sh -c "$*"
"#;

/// `$SHELL` on the hub: `-lc <command>` runs it, and with nothing to run it
/// prints its environment.
pub const LOGIN_SHELL: &str = r#"#!/bin/sh
while [ $# -gt 0 ]; do
  case "$1" in
    -*c) exec /bin/sh -c "$2" ;;
    -*) shift ;;
    *) break ;;
  esac
done
exec env
"#;

const STATUSES: &str = "statuses:\n\
    \x20 - { id: backlog, name: Backlog, category: backlog }\n\
    \x20 - { id: todo, name: Todo, category: ready }\n\
    \x20 - { id: in-progress, name: InProgress, category: active }\n\
    \x20 - { id: review, name: Review, category: handoff }\n\
    \x20 - { id: done, name: Done, category: done }\n";

const WORKFLOW: &str = "name: task\nstatuses:\n\
    \x20 - { id: backlog, owner: user }\n\
    \x20 - { id: todo, owner: agent, agent: orchestrator }\n\
    \x20 - { id: in-progress, owner: agent, agent: developer }\n\
    \x20 - { id: review, owner: user }\n\
    \x20 - { id: done, owner: user }\n";

/// `scp <options> <file> box:<path>`, which is this machine too.
const STUB_SCP: &str = "#!/bin/sh\nfor a; do from=$to; to=$a; done\neval \"exec cp '$from' ${to#*:}\"\n";

pub struct Machines {
    pub root: PathBuf,
    daemon: Option<Child>,
    /// Where the daemon's socket is forwarded to on the worker's machine.
    pub landing: PathBuf,
}

impl Machines {
    /// `registered` gives the worker's machine a project of the same name of
    /// its own, left over from an old setup.
    pub fn new(tag: &str, registered: bool) -> Self {
        // Short, so a session socket's path fits.
        let root = PathBuf::from(format!("/tmp/sjr-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for dir in ["hub/projects/demo", "far/projects", "bin", "work", "t"] {
            std::fs::create_dir_all(root.join(dir)).unwrap();
        }
        shelbi_state::test_support::write_executable(root.join("bin/ssh"), STUB_SSH);
        std::os::unix::fs::symlink(BIN, root.join("bin/shelbi")).unwrap();
        // The daemon takes its PATH from a login shell, and a real one may put
        // the system's `ssh` ahead of the stub. This one reports what it got.
        // Only the hub has it: the two machines share this one's files, so on
        // the worker's it fails as a missing one would.
        shelbi_state::test_support::write_executable(
            root.join("bin/login-shell"),
            format!("#!/bin/sh\n[ \"$HOME\" = '{}' ] || exit 127\nexec env\n", root.join("hub").display()),
        );
        let work = root.join("work");
        let config = |machine: &str| {
            format!(
                "name: demo\nrepo: {w}\ndefault_branch: main\n\
                 orchestrator:\n  runner: claude\n\
                 agent_runners:\n  claude:\n    command: claude\n    flags: []\n\
                 machines:\n  - {{ {machine}, work_dir: {w} }}\n\
                 workspaces:\n  - {{ name: charlie, machine: box, runner: claude }}\n",
                w = work.display()
            )
        };
        std::fs::write(root.join("hub/projects/demo.yaml"), config("name: box, kind: ssh, host: box")).unwrap();
        // Keep the daemon up: the idle monitor exits when no project is open.
        std::fs::write(root.join("hub/projects/demo/state.json"), br#"{"open":true}"#).unwrap();
        if registered {
            std::fs::create_dir_all(root.join("far/projects/demo")).unwrap();
            std::fs::write(root.join("far/projects/demo.yaml"), config("name: box, kind: local")).unwrap();
        }
        Self { landing: root.join("far/l0.sock"), root, daemon: None }
    }

    pub fn with_daemon(mut self) -> Self {
        self.start_daemon("l1.sock");
        self
    }

    /// The hub's daemon, its socket forwarded to the worker's machine as
    /// `landing`: every daemon has a name of its own there.
    pub fn start_daemon(&mut self, landing: &str) {
        self.landing = self.root.join("far").join(landing);
        let log = std::fs::File::create(self.root.join("daemon.log")).unwrap();
        let child = self
            .on_hub(&["daemon", "run"])
            .env("SHELL", self.root.join("bin/login-shell"))
            .env("SHELBI_REMOTE_HUB_SOCK", &self.landing)
            .stdout(log.try_clone().unwrap())
            .stderr(log)
            .spawn()
            .unwrap();
        self.daemon = Some(child);
        wait_for("the daemon's forward", || std::os::unix::net::UnixStream::connect(&self.landing).ok());
    }

    /// What a real dispatch needs: a repo to cut branches from, a workflow, a
    /// recorded `shelbi` on the worker's machine, and `body` in `bin/<agent>` for
    /// the agent. `rest` ends the project's file with its workspaces.
    pub fn dispatchable(&self, agent: &str, body: &str, rest: &str) {
        let work = self.root.join("work");
        let git = |args: &[&str]| {
            let out = Command::new("git")
                .args(["-c", "user.name=T", "-c", "user.email=t@example.com"])
                .args(args)
                .current_dir(&work)
                .output()
                .unwrap();
            ok(&out);
        };
        let origin = self.root.join("origin.git");
        git(&["init", "-q", "--bare", &origin.display().to_string()]);
        git(&["init", "-q", "-b", "main", "."]);
        git(&["commit", "-q", "--allow-empty", "-m", "init"]);
        git(&["remote", "add", "origin", &origin.display().to_string()]);
        git(&["push", "-q", "-u", "origin", "main"]);

        for (name, body) in [("scp", STUB_SCP), ("gh", "#!/bin/sh\nexit 1\n"), (agent, body)] {
            shelbi_state::test_support::write_executable(self.root.join("bin").join(name), body);
        }
        let (w, root) = (work.display(), self.root.display());
        std::fs::write(
            self.root.join("hub/projects/demo.yaml"),
            format!(
                "name: demo\nrepo: {w}\ndefault_branch: main\n\
                 orchestrator:\n  runner: claude\n\
                 agent_runners:\n  claude:\n    command: {root}/bin/{agent}\n    flags: []\n\
                 machines:\n  - {{ name: hub, kind: local, work_dir: {w} }}\n  - {{ name: box, kind: ssh, host: box, work_dir: {w} }}\n\
                 {rest}",
            ),
        )
        .unwrap();
        let project = self.root.join("hub/projects/demo");
        for agent in ["developer", "orchestrator"] {
            std::fs::create_dir_all(project.join("agents").join(agent)).unwrap();
            std::fs::write(project.join("agents").join(agent).join("instructions.md"), "Stand in.\n").unwrap();
        }
        std::fs::create_dir_all(project.join("workflows")).unwrap();
        std::fs::write(project.join("workflows/statuses.yaml"), STATUSES).unwrap();
        std::fs::write(project.join("workflows/task.yaml"), WORKFLOW).unwrap();
        let record = serde_json::json!({"box": {
            "path": self.root.join("bin/shelbi"), "version": env!("CARGO_PKG_VERSION"), "compatible": true,
            "source": "path", "checked_at": "2026-12-16T00:00:00Z", "host": "box",
        }});
        std::fs::write(self.root.join("hub/machines.json"), record.to_string()).unwrap();
    }

    pub fn stop_daemon(&mut self) {
        if let Some(mut daemon) = self.daemon.take() {
            let _ = daemon.kill();
            let _ = daemon.wait();
        }
        // The forward goes with the connection. A directory in its place keeps
        // an `ssh` the daemon left running from putting it back.
        let _ = std::fs::remove_file(&self.landing);
        let _ = std::fs::create_dir(&self.landing);
    }

    /// `shelbi <args>` with nothing of the test's own environment.
    pub fn shelbi(&self, home: &str, args: &[&str]) -> Command {
        let mut cmd = Command::new(BIN);
        cmd.args(args)
            .current_dir(self.root.join("work"))
            .env_clear()
            .env("PATH", format!("{}:/usr/bin:/bin:/usr/sbin:/sbin", self.root.join("bin").display()))
            .env("HOME", self.root.join(home))
            .env("SHELBI_HOME", self.root.join(home))
            .env("TMPDIR", self.root.join("t"))
            .env("SHELL", "/bin/sh")
            .env("USER", "tester")
            .env("FAR_HOME", self.root.join("far"))
            .env("SHELBI_NO_RETIRE_UNITS", "1")
            .env("SHELBI_ASKPASS", "never")
            .stdin(Stdio::null());
        cmd
    }

    pub fn on_hub(&self, args: &[&str]) -> Command {
        self.shelbi("hub", args)
    }

    /// `shelbi <args>` in the worker's session on its own machine.
    pub fn worker(&self, args: &[&str]) -> Command {
        let mut cmd = self.shelbi("far", args);
        cmd.env("SHELBI_HUB_ADDR", format!("unix:{}", self.landing.display()))
            .env("SHELBI_HUB_SOCK", &self.landing)
            .env("SHELBI_MANAGED_CONTEXT", "1")
            .env("SHELBI_PROJECT", "demo")
            .env("PROJECT", "demo")
            .env("TASK_ID", "t1")
            .env("SHELBI_WORKSPACE", "charlie")
            .env("SHELBI_AGENT", "developer");
        cmd
    }

    /// The worker's agent session, writing down what is typed at it.
    pub fn start_agent(&self) -> PathBuf {
        let heard = self.root.join("heard");
        ok(&self
            .shelbi(
                "far",
                &["session", "new", "--name", "w-charlie/ws/agent", "--cwd", "/tmp", "--task", "t1", "--", "/bin/sh", "-c"],
            )
            .arg(format!("exec cat > '{}'", heard.display()))
            .output()
            .unwrap());
        heard
    }

    pub fn events(&self) -> String {
        std::fs::read_to_string(self.root.join("hub/events.log")).unwrap_or_default()
    }

    pub fn hub_jobs(&self) -> Vec<serde_json::Value> {
        let text = ok(&self.on_hub(&["-p", "demo", "job", "list", "--all", "--json"]).output().unwrap());
        serde_json::from_str::<Vec<serde_json::Value>>(&text).unwrap()
    }

    /// The hub's history record of job `id`, once it has one.
    pub fn finished(&self, id: &str) -> serde_json::Value {
        wait_for(&format!("job {id} to finish on the hub"), || {
            self.hub_jobs().into_iter().find(|j| j["id"] == id && j["status"] != "running")
        })
    }

    /// The worker's machine filed nothing under a project of its own.
    pub fn assert_far_kept_nothing(&self) {
        let far = self.root.join("far/projects/demo");
        assert!(!far.join("awareness.json").exists() && !far.join("jobs").exists(), "the job was filed on the worker's machine");
    }
}

impl Drop for Machines {
    fn drop(&mut self) {
        // Only what this test started: its own child, then the sessions its two
        // homes' records name.
        self.stop_daemon();
        for home in ["hub", "far"] {
            for s in shelbi_client::list(&self.root.join(home).join("sessions")).unwrap_or_default() {
                if s.alive && s.meta.pid > 1 {
                    unsafe {
                        libc::kill(s.meta.pid as libc::pid_t, libc::SIGTERM);
                    }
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

pub fn ok(out: &Output) -> String {
    assert!(out.status.success(), "{}{}", text(&out.stdout), text(&out.stderr));
    text(&out.stdout)
}

pub fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

pub fn wait_for<T>(what: &str, mut f: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + SETTLE;
    loop {
        if let Some(v) = f() {
            return v;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

pub fn exists(path: &Path) -> Option<()> {
    path.exists().then_some(())
}
