//! `shelbi job` from a worker on another machine (`remote-job-run-hub`).
//!
//! Two machines, each a Shelbi home of its own under one temp directory: the
//! hub, with a real `shelbi daemon`, and the worker's. Only `ssh` is stubbed:
//! it runs the remote command locally, in the worker's home, so the hub's
//! relay, its look at the worker's session and its prompt to it are the real
//! ones. The worker's commands get the environment a dispatch gives them, with
//! the hub's socket for an address.
//!
//! Nothing reaches the real `~/.shelbi`, the real hub, or a real host.

#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

const BIN: &str = env!("CARGO_BIN_EXE_shelbi");

/// Long enough for a loaded machine; a test only waits this long to fail.
const SETTLE: Duration = Duration::from_secs(90);

/// The network: the remote command, in the worker's home. A forwarded socket is
/// a link to the hub's. `-O` asks after a master connection, which there never
/// is.
const STUB_SSH: &str = r#"#!/bin/sh
while [ $# -gt 0 ]; do
  case "$1" in
    -O) exit 255 ;;
    -R) case "$2" in /*) ln -sf "${2#*:}" "${2%%:*}" ;; esac; shift 2 ;;
    -o|-L|-S|-p|-l|-F|-i) shift 2 ;;
    --) shift; break ;;
    -*) shift ;;
    *) shift; break ;;
  esac
done
[ "$1" = -- ] && shift
exec /usr/bin/env -i HOME="$FAR_HOME" SHELBI_HOME="$FAR_HOME" SHELL=/bin/sh PATH="$PATH" TMPDIR="$TMPDIR" /bin/sh -c "$*"
"#;

struct Machines {
    root: PathBuf,
    daemon: Option<Child>,
    /// Where the daemon's socket is forwarded to on the worker's machine.
    landing: PathBuf,
}

impl Machines {
    /// `registered` gives the worker's machine a project of the same name of
    /// its own, left over from an old setup.
    fn new(tag: &str, registered: bool) -> Self {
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
        shelbi_state::test_support::write_executable(root.join("bin/login-shell"), "#!/bin/sh\nexec env\n");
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

    fn with_daemon(mut self) -> Self {
        self.start_daemon("l1.sock");
        self
    }

    /// The hub's daemon, its socket forwarded to the worker's machine as
    /// `landing`: every daemon has a name of its own there.
    fn start_daemon(&mut self, landing: &str) {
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

    fn stop_daemon(&mut self) {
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
    fn shelbi(&self, home: &str, args: &[&str]) -> Command {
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

    fn on_hub(&self, args: &[&str]) -> Command {
        self.shelbi("hub", args)
    }

    /// `shelbi <args>` in the worker's session on its own machine.
    fn worker(&self, args: &[&str]) -> Command {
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
    fn start_agent(&self) -> PathBuf {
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

    fn events(&self) -> String {
        std::fs::read_to_string(self.root.join("hub/events.log")).unwrap_or_default()
    }

    fn hub_jobs(&self) -> Vec<serde_json::Value> {
        let text = ok(&self.on_hub(&["-p", "demo", "job", "list", "--all", "--json"]).output().unwrap());
        serde_json::from_str::<Vec<serde_json::Value>>(&text).unwrap()
    }

    /// The hub's history record of job `id`, once it has one.
    fn finished(&self, id: &str) -> serde_json::Value {
        wait_for(&format!("job {id} to finish on the hub"), || {
            self.hub_jobs().into_iter().find(|j| j["id"] == id && j["status"] != "running")
        })
    }

    /// The worker's machine filed nothing under a project of its own.
    fn assert_far_kept_nothing(&self) {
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

fn ok(out: &Output) -> String {
    assert!(out.status.success(), "{}{}", text(&out.stdout), text(&out.stderr));
    text(&out.stdout)
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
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

fn exists(path: &Path) -> Option<()> {
    path.exists().then_some(())
}

/// The devbox case: the worker's machine has no project of that name. Nobody is
/// in the worker's session either, so the hub's feed gets what it would hear.
#[test]
fn a_job_a_remote_worker_starts_is_the_hubs() {
    let m = Machines::new("none", false).with_daemon();
    let go = m.root.join("go");
    let script = format!("echo one; echo \"$JOB_E2E\"; while [ ! -e '{}' ]; do sleep 0.1; done; echo two; exit 3", go.display());
    let started = ok(&m
        .worker(&["job", "run", "--label", "far tests", "--estimate", "1s", "--", "sh", "-c", &script])
        .env("JOB_E2E", "from-the-worker")
        .output()
        .unwrap());
    assert!(started.contains("✓ job j1 started: far tests"), "{started}");
    assert!(started.contains("reports to: charlie"), "{started}");

    // While it runs: on the hub's list as the worker's, its output readable
    // there, and past its estimate on the hub's feed.
    let listed = ok(&m.on_hub(&["-p", "demo", "job", "list"]).output().unwrap());
    assert!(listed.contains("far tests") && listed.trim_end().ends_with("by charlie"), "{listed}");
    assert!(ok(&m.worker(&["job", "list"]).output().unwrap()).contains("by charlie"));
    wait_for("the output on the hub", || {
        let out = m.on_hub(&["-p", "demo", "job", "log", "j1"]).output().unwrap();
        (text(&out.stdout) == "one\nfrom-the-worker\n").then_some(())
    });
    wait_for("the overdue line", || {
        m.events().lines().any(|l| l.contains("project=demo job id=j1 overdue estimate=1s")).then_some(())
    });
    let revised = ok(&m.worker(&["job", "estimate", "j1", "45m"]).output().unwrap());
    assert!(revised.contains("✓ revised estimate for job j1: 45m"), "{revised}");

    // The worker follows it to its end.
    let follow = m.worker(&["job", "log", "j1", "-f"]).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    std::fs::write(&go, "").unwrap();
    let followed = follow.wait_with_output().unwrap();
    assert_eq!(ok(&followed), "one\nfrom-the-worker\ntwo\n");
    assert!(text(&followed.stderr).contains("job j1 finished: failed, exit 3"), "{}", text(&followed.stderr));

    let done = m.finished("j1");
    assert_eq!((&done["status"], &done["exit_code"], &done["detail"]), (&"failed".into(), &3.into(), &"two".into()), "{done}");
    assert_eq!(done["started_by"]["workspace"], "charlie");
    wait_for("the job line", || {
        m.events().lines().any(|l| l.contains("job id=j1 kind=command label=\"far tests\" status=failed exit=3")).then_some(())
    });
    // Finished, it reads the same from either side.
    for mut log in [m.on_hub(&["-p", "demo", "job", "log", "j1", "-n", "1"]), m.worker(&["job", "log", "j1", "-n", "1"])] {
        assert_eq!(ok(&log.output().unwrap()), "two\n");
    }
    m.assert_far_kept_nothing();
}

/// The mac2 case: a project of the same name is registered on the worker's
/// machine. The result comes back to the worker's session as a prompt.
#[test]
fn a_project_registered_on_the_workers_machine_never_takes_the_job() {
    let m = Machines::new("same", true).with_daemon();
    let heard = m.start_agent();
    wait_for("the agent", || exists(&heard));
    ok(&m.worker(&["job", "run", "--label", "far build", "--", "sh", "-c", "echo built"]).output().unwrap());
    let done = m.finished("j1");
    assert_eq!((&done["status"], &done["detail"]), (&"ok".into(), &"built".into()), "{done}");
    m.assert_far_kept_nothing();
    let prompt = wait_for("the prompt in the worker's session", || {
        std::fs::read_to_string(&heard).ok().filter(|t| t.contains("Shelbi job j1"))
    });
    assert!(prompt.contains("\"far build\" finished: ok, exit 0"), "{prompt}");
}

#[test]
fn a_remote_worker_cancels_its_job_and_watches_its_own_pids() {
    let m = Machines::new("stop", false).with_daemon();
    // Canceled through the hub, the command stops where it runs.
    let pid_file = m.root.join("pid");
    let script = format!("echo $$ > '{}'; sleep 300", pid_file.display());
    ok(&m.worker(&["job", "run", "--", "sh", "-c", &script]).output().unwrap());
    let pid: i32 = wait_for("the command", || std::fs::read_to_string(&pid_file).ok()?.trim().parse().ok());
    let canceled = ok(&m.worker(&["job", "cancel", "j1"]).output().unwrap());
    assert!(canceled.contains("✓ canceled job j1"), "{canceled}");
    wait_for("the command to stop", || (unsafe { libc::kill(pid, 0) } != 0).then_some(()));
    assert_eq!(m.finished("j1")["status"], "canceled");

    // A watched pid is one of the worker's machine, so its runner watches it.
    let mut child = Command::new("sleep").arg("300").spawn().unwrap();
    let watched = ok(&m.worker(&["job", "watch", "--pid", &child.id().to_string(), "--label", "server"]).output().unwrap());
    assert!(watched.contains("✓ job j2 watching server"), "{watched}");
    assert_eq!(m.hub_jobs()[0]["status"], "running");
    child.kill().unwrap();
    child.wait().unwrap();
    assert_eq!(m.finished("j2")["status"], "exited");

    // What the hub refuses, the worker hears.
    let refused = m.worker(&["job", "cancel", "j9"]).output().unwrap();
    assert!(!refused.status.success() && text(&refused.stderr).contains("no job `j9`"), "{}", text(&refused.stderr));
    m.assert_far_kept_nothing();
}

/// A restarted daemon forwards its socket under another name, so the address
/// the runner was started with answers nobody.
#[test]
fn a_job_outlives_the_hub_daemon_that_took_it() {
    let mut m = Machines::new("move", false).with_daemon();
    let go = m.root.join("go");
    let script = format!("echo one; while [ ! -e '{}' ]; do sleep 0.1; done; echo two", go.display());
    ok(&m.worker(&["job", "run", "--", "sh", "-c", &script]).output().unwrap());
    m.stop_daemon();
    std::fs::write(&go, "").unwrap();
    m.start_daemon("l2.sock");
    let done = m.finished("j1");
    assert_eq!((&done["status"], &done["detail"]), (&"ok".into(), &"two".into()), "{done}");
    assert_eq!(ok(&m.on_hub(&["-p", "demo", "job", "log", "j1"]).output().unwrap()), "one\ntwo\n");
    let run = std::fs::read_dir(m.root.join("far/hub-jobs")).unwrap().next().unwrap().unwrap();
    let told = std::fs::read_to_string(run.path().join("hub")).unwrap();
    assert_eq!(told, format!("unix:{}", m.landing.display()), "the hub said where it is now");
}

#[test]
fn with_the_hub_out_of_reach_the_job_is_refused_not_filed_here() {
    let m = Machines::new("down", true);
    let ran = m.root.join("ran");
    let out = m.worker(&["job", "run", "--", "touch", ran.to_str().unwrap()]).output().unwrap();
    assert!(!out.status.success());
    let said = text(&out.stderr);
    assert!(said.contains("the hub can't be reached") && said.contains("run the command directly"), "{said}");
    assert!(!ran.exists());
    m.assert_far_kept_nothing();
}
