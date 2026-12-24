//! A worker on one of the [`Machines`], started, killed and brought back, for
//! the tests of which conversation it comes back in. Its stand-in agent writes
//! the flags of each launch to `$HOME/launches`.

use std::path::PathBuf;

use super::{exists, ok, wait_for, Machines};

/// `$SHELL` on the hub: `-lc <command>` runs it, and with nothing to run it
/// prints its environment.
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

pub struct Worker {
    pub m: Machines,
    pub workspace: &'static str,
    /// The home on the worker's machine.
    pub home: PathBuf,
    agent: &'static str,
}

impl Worker {
    /// `body` stands in for `agent`, on `workspace` (`alice` on the hub, `charlie`
    /// on the other machine), whose home is `home`. The poller looks every `secs`:
    /// it relaunches a worker that died on this machine, and an hour leaves that
    /// to the test.
    pub fn new(tag: &str, (agent, body): (&'static str, &str), workspace: &'static str, home: &str, secs: u32) -> Self {
        let mut m = Machines::new(tag, false);
        shelbi_state::test_support::write_executable(m.root.join("bin/login-shell"), LOGIN_SHELL);
        let rest = format!(
            "workspace_poll_interval_secs: {secs}\n\
             workspaces:\n  - {{ name: alice, machine: hub }}\n  - {{ name: charlie, machine: box }}\n"
        );
        m.dispatchable(agent, body, &rest);
        m.start_daemon("l1.sock");
        let home = m.root.join(home);
        Worker { m, workspace, home, agent }
    }

    pub fn issue(&self, args: &[&str]) {
        ok(&self.m.on_hub(&["-p", "demo", "issue"]).args(args).output().unwrap());
    }

    pub fn start(&self, task: &str) -> Vec<String> {
        self.issue(&["add", &format!("Try {task}"), "--id", task, "--status", "todo"]);
        self.launch(&["start", task, "--workspace", self.workspace])
    }

    pub fn resume(&self, task: &str) -> Vec<String> {
        self.launch(&["resume", task, "--workspace", self.workspace])
    }

    /// Run a command that launches the agent once, and the flags it launched
    /// with.
    pub fn launch(&self, args: &[&str]) -> Vec<String> {
        let before = self.launches().len();
        self.issue(args);
        self.launched(before + 1).pop().unwrap()
    }

    /// The flags of every launch so far.
    pub fn launches(&self) -> Vec<Vec<String>> {
        let all = std::fs::read_to_string(self.home.join("launches")).unwrap_or_default();
        all.lines().map(|l| l.split_whitespace().map(str::to_string).collect()).collect()
    }

    /// The flags of every launch once there have been `count`, and no more.
    pub fn launched(&self, count: usize) -> Vec<Vec<String>> {
        let now = wait_for("the agent", || Some(self.launches()).filter(|l| l.len() >= count));
        assert_eq!(now.len(), count, "{now:?}");
        now
    }

    /// Wait until the poller has seen the worker up, or a crash isn't its to
    /// mend.
    pub fn seen_up(&self) {
        let status = self.kept("status.yaml");
        let _ = std::fs::remove_file(&status);
        wait_for("the poller to see the worker", || exists(&status));
    }

    /// Kill the worker's session process outright.
    pub fn kill(&self) {
        let sessions = self.home.join("sessions");
        let alive = || {
            shelbi_client::list(&sessions)
                .unwrap_or_default()
                .into_iter()
                .find(|s| s.alive && s.meta.pid > 1 && s.meta.name.contains(self.workspace))
        };
        let pid = alive().expect("a running worker").meta.pid;
        unsafe { libc::kill(pid as libc::pid_t, libc::SIGKILL) };
        wait_for("the session to die", || alive().is_none().then_some(()));
    }

    /// The last `session` line on `events.log`, from `task=` on.
    pub fn event(&self) -> String {
        let events = self.m.events();
        let line = events.lines().rfind(|l| l.contains(" session project=demo ")).expect("a session line");
        line.split_once("project=demo ").unwrap().1.to_string()
    }

    pub fn assert_event(&self, task: &str, how: &str) {
        assert_eq!(self.event(), format!("task={task} workspace={} runner={} {how}", self.workspace, self.agent));
    }

    /// `file` among what the hub keeps about the workspace.
    pub fn kept(&self, file: &str) -> PathBuf {
        self.m.root.join("hub/projects/demo/workspaces").join(self.workspace).join(file)
    }

    pub fn worktree(&self) -> PathBuf {
        self.m.root.join("work/.shelbi/wt").join(self.workspace)
    }

    /// The pane's report of its conversation, in its worktree.
    pub fn report(&self) -> PathBuf {
        self.worktree().join(".shelbi/agent-session")
    }
}
