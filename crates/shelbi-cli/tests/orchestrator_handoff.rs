//! The orchestrator handoff across real launches and attaches: `shelbi
//! orchestrate` (the bootstrap every client runs) against a genuine `shelbi
//! __session` with a stub runner, in an isolated `SHELBI_HOME`.
//!
//! The failure paths (a launch that doesn't come up restores the handoff) are
//! covered with a stub backend in `shelbi-orchestrator`, where the daemon's
//! supervisor can't race the assertion by claiming the file for its own relaunch.
//!
//! The tests share the process environment (`SHELBI_HOME`), so they run one at
//! a time.

// Unix only: the orchestrator runner is a `#!/bin/sh` stub executable.
#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use shelbi_core::Host;
use shelbi_orchestrator::session_backend::{backend, KillReason, Liveness, SessionBackend, SessionTarget};

/// A stub orchestrator that just stays alive.
const IDLE_RUNNER: &str = "#!/bin/sh\nexec sleep 300\n";

/// A stub orchestrator that answers a handoff request the way the instructions
/// ask: by writing `handoff.md` relative to its workdir.
const HANDOFF_RUNNER: &str = "#!/bin/sh\n\
    while IFS= read -r line; do\n\
      case \"$line\" in\n\
        *'shelbi handoff request'*) printf 'watching: the stub\\n' > handoff.md ;;\n\
      esac\n\
    done\n\
    exec sleep 300\n";

/// [`HANDOFF_RUNNER`], but its first launch runs `on_term` for the SIGTERM a quit
/// ends it with, as an agent with something to finish does. Later launches just
/// end, so a test leaves nothing running.
fn runner_that_outlives_its_quit(on_term: &str) -> String {
    format!(
        "#!/bin/sh\n\
         [ -e \"$0.ran\" ] || trap '{on_term}' TERM\n\
         : > \"$0.ran\"\n\
         while IFS= read -r line; do\n\
           case \"$line\" in\n\
             *'shelbi handoff request'*) printf 'watching: the stub\\n' > handoff.md ;;\n\
           esac\n\
         done\n"
    )
}

static SERIAL: Mutex<()> = Mutex::new(());

struct Sandbox {
    home: PathBuf,
    _serial: MutexGuard<'static, ()>,
}

impl Sandbox {
    /// A project `p` whose orchestrator runner is the stub `runner`.
    fn new(tag: &str, runner: &str) -> Self {
        let serial = SERIAL.lock().unwrap_or_else(|p| p.into_inner());
        // Short and under /tmp: session sockets live under the home, and macOS
        // caps a socket path at 104 bytes.
        let home = tmp_dir().join(format!("shb-oh{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        let agent_dir = home.join("projects/p/agents/orchestrator");
        std::fs::create_dir_all(&agent_dir).unwrap();
        std::fs::write(agent_dir.join("instructions.md"), "# orchestrator\n").unwrap();
        std::fs::create_dir_all(home.join("repo")).unwrap();

        let stub = home.join("stub-runner.sh");
        shelbi_state::test_support::write_executable(&stub, runner);
        std::fs::write(
            home.join("projects/p.yaml"),
            format!(
                "name: p\nrepo: {repo}\ndefault_branch: main\n\
                 orchestrator:\n  runner: stub\n\
                 agent_runners:\n  stub:\n    command: {stub}\n    flags: []\n\
                 machines:\n  - name: local\n    kind: local\n    work_dir: {repo}\n\
                 workspaces: []\n",
                repo = home.join("repo").display(),
                stub = stub.display(),
            ),
        )
        .unwrap();
        // The in-process backend below addresses this home's sessions.
        std::env::set_var("SHELBI_HOME", &home);
        Self { home, _serial: serial }
    }

    fn handoff(&self) -> PathBuf {
        self.home.join("projects/p/handoff.md")
    }

    fn instructions(&self) -> String {
        std::fs::read_to_string(self.home.join("projects/p/.claude/agent-instructions.md"))
            .unwrap()
    }

    fn orchestrate(&self) -> String {
        self.shelbi(&["--project", "p", "orchestrate"])
    }

    /// [`orchestrate`](Self::orchestrate), which must launch a new orchestrator.
    #[track_caller]
    fn orchestrate_starts(&self) {
        let said = self.orchestrate();
        assert!(
            said.contains("orchestrator started"),
            "`shelbi orchestrate` said: {said}\nevents:\n{}",
            self.events()
        );
    }

    fn events(&self) -> String {
        std::fs::read_to_string(self.home.join("events.log")).unwrap_or_default()
    }

    /// Run `shelbi <args>` against this home; it must succeed.
    fn shelbi(&self, args: &[&str]) -> String {
        let output: Output = Command::new(env!("CARGO_BIN_EXE_shelbi"))
            .args(args)
            .env("SHELBI_HOME", &self.home)
            .env("SHELL", "/bin/sh")
            .env("SHELBI_NO_RETIRE_UNITS", "1")
            .env("SHELBI_DAEMON_IDLE_GRACE_MS", "400")
            .env("SHELBI_DAEMON_IDLE_POLL_MS", "200")
            .env_remove("SHELBI_ROOT")
            .env_remove("SHELBI_HUB_SOCK")
            .env_remove("SHELBI_HUB_ADDR")
            .env_remove("SHELBI_CONTROL_SOCK")
            .output()
            .expect("run shelbi");
        assert!(
            output.status.success(),
            "shelbi {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).into_owned()
    }

    fn end_session(&self) {
        let _ = backend().kill(&Host::Local, &target());
        let deadline = Instant::now() + Duration::from_secs(10);
        while backend().probe(&Host::Local, &target(), None) != Liveness::Dead {
            assert!(Instant::now() < deadline, "the orchestrator session should exit");
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        // A failed test can leave an orchestrator that ignores the kill.
        backend().record_kill_reason(&Host::Local, "p/orch", KillReason::Quit);
        let _ = backend().kill(&Host::Local, &target());
        backend().wait_ended(&Host::Local, &target(), Duration::from_secs(5));
        // Closing the project lets this home's daemon idle out by itself.
        let _ = std::fs::write(self.home.join("projects/p/state.json"), br#"{"open":false}"#);
        wait_for_daemon_exit(&self.home.join("hub.sock"));
        let _ = std::fs::remove_dir_all(&self.home);
        std::env::remove_var("SHELBI_HOME");
    }
}

fn target() -> SessionTarget {
    SessionTarget::session("shelbi-p")
}

fn wait_for_daemon_exit(sock: &Path) {
    let deadline = Instant::now() + TEST_WAIT;
    while sock.exists() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn only_a_launch_consumes_the_handoff_and_an_attach_leaves_it_for_the_next_one() {
    let sandbox = Sandbox::new("a", IDLE_RUNNER);

    // A cold launch ingests the waiting handoff and spends it once it is up.
    std::fs::write(sandbox.handoff(), "first handoff\n").unwrap();
    sandbox.orchestrate_starts();
    assert!(sandbox.instructions().contains("<system-reminder>\nfirst handoff\n</system-reminder>"));
    assert!(!sandbox.handoff().exists(), "a ready launch deletes the handoff");
    assert!(
        !sandbox.handoff().with_extension("md.claimed").exists(),
        "a ready launch leaves no claim behind"
    );

    // `shelbi reload` signals clients while the old orchestrator is still up: the
    // re-exec'd client's bootstrap attaches, and the handoff survives it.
    std::fs::write(sandbox.handoff(), "second handoff\n").unwrap();
    let deployed = sandbox.instructions();
    let said = sandbox.orchestrate();
    assert!(said.contains("already running"), "`shelbi orchestrate` said: {said}");
    assert_eq!(std::fs::read_to_string(sandbox.handoff()).unwrap(), "second handoff\n");
    assert_eq!(sandbox.instructions(), deployed, "an attach deploys nothing");

    // The replacement launch then gets it.
    sandbox.end_session();
    sandbox.orchestrate_starts();
    assert!(sandbox.instructions().contains("second handoff"));
    assert!(!sandbox.handoff().exists());
}

#[test]
fn quit_shelbi_asks_the_live_orchestrator_for_its_handoff_and_the_reopen_injects_it() {
    let sandbox = Sandbox::new("q", HANDOFF_RUNNER);
    sandbox.orchestrate_starts();
    assert!(!sandbox.handoff().exists());
    // A launch with no handoff returns without waiting for the session to bind
    // its socket; the handoff request waits for that bind itself, so quitting
    // straight after the launch still reaches the orchestrator.

    // Quit Shelbi, the way the desktop app and the TUI quit: the daemon asks the
    // orchestrator for its handoff before it ends the session.
    let quit = sandbox.shelbi(&["quit", "--all"]);
    assert_eq!(
        std::fs::read_to_string(sandbox.handoff())
            .unwrap_or_else(|e| panic!("no handoff.md ({e}); quit said: {quit}\nevents:\n{}", sandbox.events())),
        "watching: the stub\n",
        "the orchestrator wrote handoff.md in its workdir",
    );
    let events = sandbox.events();
    let written = events
        .find("project=p handoff outcome=written")
        .unwrap_or_else(|| panic!("no written handoff line: {events}"));
    let closed = events
        .find("project=p closed reason=user:quit-shelbi")
        .unwrap_or_else(|| panic!("no closed line: {events}"));
    assert!(closed < written, "the handoff comes after the close, before the sessions end");
    wait_for_daemon_exit(&sandbox.home.join("hub.sock"));

    // Reopening launches a new orchestrator with the handoff in its prompt, and
    // the file is spent once that launch is up.
    sandbox.orchestrate_starts();
    assert!(sandbox
        .instructions()
        .contains("<system-reminder>\nwatching: the stub\n</system-reminder>"));
    assert!(!sandbox.handoff().exists(), "a ready launch deletes the handoff");
    assert!(
        sandbox.events().contains("project=p handoff outcome=injected stage=launch"),
        "{}",
        sandbox.events()
    );
}

/// Quit Shelbi with an orchestrator that outlives the quit, and reopen at once.
fn reopen_while_the_old_orchestrator_is_up(tag: &str, on_term: &str) {
    let sandbox = Sandbox::new(tag, &runner_that_outlives_its_quit(on_term));
    sandbox.orchestrate_starts();

    sandbox.shelbi(&["quit", "--all"]);
    assert!(
        backend().probe(&Host::Local, &target(), None).is_alive(),
        "the old orchestrator has to outlive the quit, or this shows nothing"
    );

    sandbox.orchestrate_starts();
    assert!(
        sandbox.instructions().contains("<system-reminder>\nwatching: the stub\n</system-reminder>"),
        "the new orchestrator got the handoff"
    );
    assert!(!sandbox.handoff().exists(), "a ready launch deletes the handoff");
}

#[test]
fn a_reopen_while_the_old_orchestrator_is_still_exiting_starts_a_new_one() {
    reopen_while_the_old_orchestrator_is_up("s", "sleep 2; exit 0");
}

#[test]
fn a_reopen_ends_an_old_orchestrator_that_ignored_the_quit_and_starts_a_new_one() {
    reopen_while_the_old_orchestrator_is_up("i", "");
}

#[test]
fn reload_carries_the_handoff_to_the_replacement_orchestrator() {
    // `shelbi reload` and Settings ▸ Restart orchestrator share both halves:
    // the handoff request, then `replace_orchestrator_session`, whose launch
    // claims the file.
    let sandbox = Sandbox::new("r", HANDOFF_RUNNER);
    // No readiness wait on purpose: the launch returns before the session binds
    // its socket, and a reload right then must still deliver the request.
    sandbox.orchestrate_starts();

    let out = sandbox.shelbi(&["--project", "p", "reload"]);
    assert!(out.contains("handoff   Written"), "{out}");
    assert!(
        sandbox.instructions().contains("<system-reminder>\nwatching: the stub\n</system-reminder>"),
        "the replacement got the handoff"
    );
    assert!(!sandbox.handoff().exists(), "the replacement's launch spent it");
    let events = sandbox.events();
    assert!(events.contains("project=p handoff outcome=written"), "{events}");
    assert!(events.contains("project=p handoff outcome=injected stage=launch"), "{events}");
}

mod common;
use common::{tmp_dir, TEST_WAIT};
