//! Switch provider on a session that writes no handoff, over the real binary: a
//! real `shelbi daemon` runs the switch a client asks for, and ends and starts
//! real sessions whose agents are stubs.
//!
//! Everything lives under one temp directory: its own Shelbi home, `HOME` and
//! repo. Nothing reaches the real `~/.shelbi` or the live hub.

// Unix only: the agents are `#!/bin/sh` stubs.
#![cfg(unix)]

use std::path::PathBuf;
use std::process::{Child, Command, Output, Stdio};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use shelbi_app::orchestrator_switch::{ask, run, SessionCheck, SwitchAsk, SwitchJob, SwitchReply, SwitchRequest};
use shelbi_core::RunnerKind;
use shelbi_proto::control::{SwitchPhase, SwitchScope, SwitchSession};
use shelbi_state::test_support::write_executable;

mod common;

const BIN: &str = env!("CARGO_BIN_EXE_shelbi");

/// Long enough for a loaded machine; a test only waits this long to fail.
const SETTLE: Duration = Duration::from_secs(90);

/// The client half runs in this process, on the process-wide `SHELBI_HOME`.
static SERIAL: Mutex<()> = Mutex::new(());

/// The menu Claude Code opens at a weekly limit (as recorded for
/// `session_limit_tests.rs`).
const LIMIT_MENU: &str = "\
  ⎿  You've hit your weekly limit · resets 11pm (America/New_York) · out of usage credits

❯ /rate-limit-options

────────────────────────────────────────────────────────────
  What do you want to do?

  ❯ 1. Stop and wait for limit to reset
    2. Wait here, then continue automatically shortly
    3. Add funds to continue with usage credits
    4. Upgrade your plan

  enter to confirm · esc to cancel
";

struct Hub {
    root: PathBuf,
    daemon: Option<Child>,
    _serial: MutexGuard<'static, ()>,
}

impl Hub {
    /// Project `demo` with workspace `alpha`, everything on Claude Code: a stub
    /// that runs `claude` after saying it took its prompt. The other runners'
    /// stubs write down their arguments (`codex-args`, `pi-args`) and stay up.
    fn new(tag: &str, claude: &str) -> Self {
        let serial = SERIAL.lock().unwrap_or_else(|p| p.into_inner());
        // Short, so a session socket's path fits.
        let root = common::tmp_dir().join(format!("shb-swh-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for dir in ["home", "bin", "work", "t"] {
            std::fs::create_dir_all(root.join(dir)).unwrap();
        }
        let mut hub = Hub { root, daemon: None, _serial: serial };
        std::os::unix::fs::symlink(BIN, hub.root.join("bin/shelbi")).unwrap();
        write_executable(hub.root.join("bin/gh"), "#!/bin/sh\nexit 1\n");
        let r = hub.root.display().to_string();
        std::fs::write(hub.root.join("menu"), LIMIT_MENU).unwrap();
        write_executable(
            hub.root.join("bin/claude"),
            format!(
                "#!/bin/sh\ncase \"$1\" in --version) echo '2.0.0 (Claude Code)'; exit 0 ;; esac\n\
                 R={r}\necho '* Working (esc to interrupt)'\n{claude}\nexec sleep 600\n"
            ),
        );
        for name in ["codex", "pi"] {
            write_executable(
                hub.root.join("bin").join(name),
                format!(
                    "#!/bin/sh\ncase \" $* \" in *' --version '*|*' --help '*) echo '{name} 1.0.0'; exit 0 ;; esac\n\
                     printf '%s\\n' \"$PWD\" \"$@\" > {r}/{name}-args\n\
                     echo '* Working (esc to interrupt)'\nexec sleep 600\n"
                ),
            );
        }
        std::fs::write(hub.root.join("work/app.txt"), "one\n").unwrap();
        hub.git("work", &["init", "-q", "-b", "main"]);
        hub.git("work", &["add", "-A"]);
        hub.git("work", &["commit", "-q", "-m", "one"]);
        let origin = hub.root.join("origin.git").display().to_string();
        hub.git("work", &["init", "-q", "--bare", "-b", "main", &origin]);
        hub.git("work", &["remote", "add", "origin", &origin]);
        hub.git("work", &["push", "-q", "-u", "origin", "main"]);

        hub.shelbi(&["init", "-y", "--project", "demo", "--mode", "global"]);
        // The login shell an agent starts in may put another CLI first.
        let config = hub.root.join("home/projects/demo.yaml");
        let mut text = std::fs::read_to_string(&config).unwrap();
        for name in ["claude", "codex", "pi"] {
            let stub = format!("command: {r}/bin/{name}\n");
            if text.contains(&format!("command: {name}\n")) {
                text = text.replace(&format!("command: {name}\n"), &stub);
            } else {
                text = text.replacen("agent_runners:\n", &format!("agent_runners:\n  {name}:\n    {stub}    flags: []\n"), 1);
            }
            assert!(text.contains(&stub), "{text}");
        }
        std::fs::write(&config, text).unwrap();
        hub.shelbi(&["-p", "demo", "workspace", "add", "alpha"]);
        shelbi_env(Some(&hub.root.join("home")));
        hub.start_daemon();
        hub
    }

    /// `program` with nothing of the test's own environment.
    fn command(&self, program: &str, dir: &str, args: &[&str]) -> Command {
        let mut cmd = Command::new(program);
        cmd.args(args)
            .current_dir(self.root.join(dir))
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

    fn shelbi(&self, args: &[&str]) -> String {
        ok(args, &self.command(BIN, "work", args).output().unwrap())
    }

    fn git(&self, dir: &str, args: &[&str]) -> String {
        ok(args, &self.command("git", dir, args).output().unwrap())
    }

    fn start_daemon(&mut self) {
        // The idle monitor exits when no project is open.
        std::fs::write(self.root.join("home/projects/demo/state.json"), br#"{"open":true}"#).unwrap();
        let log = std::fs::File::create(self.root.join("daemon.log")).unwrap();
        let child = self
            .command(BIN, "work", &["daemon", "run"])
            .stdout(log.try_clone().unwrap())
            .stderr(log)
            .spawn()
            .unwrap();
        self.daemon = Some(child);
        let sock = self.root.join("home/hub.sock");
        self.wait_for("the daemon", || std::os::unix::net::UnixStream::connect(&sock).ok());
    }

    /// So the poller sees a workspace added since.
    fn restart_daemon(&mut self) {
        let mut daemon = self.daemon.take().unwrap();
        daemon.kill().unwrap();
        daemon.wait().unwrap();
        self.start_daemon();
    }

    fn read(&self, file: &str) -> String {
        std::fs::read_to_string(self.root.join(file)).unwrap_or_default()
    }

    /// Ask the daemon, as the dialog does.
    fn ask(&self, request: SwitchRequest) -> SwitchReply {
        ask(&SwitchAsk { project: "demo".into(), request }, None)
    }

    fn check(&self, session: &SwitchSession) -> SessionCheck {
        match self.ask(SwitchRequest::Check { session: session.clone() }) {
            SwitchReply::Checked(check) => check,
            other => panic!("{other:?}"),
        }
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
        if std::thread::panicking() || std::env::var_os("SWH_LOG").is_some() {
            eprintln!("daemon log:\n{}", self.read("daemon.log"));
            eprintln!("events:\n{}", self.read("home/events.log"));
        }
        let _ = std::fs::remove_dir_all(&self.root);
        shelbi_env(None);
    }
}

/// Point this process's client at `home` (`None`: nowhere).
fn shelbi_env(home: Option<&std::path::Path>) {
    for var in ["SHELBI_ROOT", "SHELBI_HUB_SOCK", "SHELBI_CONTROL_SOCK", "SHELBI_HUB_ADDR"] {
        std::env::remove_var(var);
    }
    match home {
        Some(home) => std::env::set_var("SHELBI_HOME", home),
        None => std::env::remove_var("SHELBI_HOME"),
    }
}

fn ok(args: &[&str], out: &Output) -> String {
    let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
    assert!(out.status.success(), "{args:?}: {}{}", text(&out.stdout), text(&out.stderr));
    text(&out.stdout)
}

fn job(session: &SwitchSession, runner: RunnerKind) -> SwitchJob {
    SwitchJob {
        project: "demo".into(),
        session: session.clone(),
        runner,
        model: None,
        scope: SwitchScope::Session,
        without_handoff: false,
    }
}

/// A Developer stopped mid-turn by its weekly limit, with half a change in its
/// worktree, goes on with the same issue on Codex at once.
#[test]
fn a_worker_stopped_by_its_limit_continues_on_another_provider() {
    let hub = Hub::new(
        "w",
        "echo half > half-done.txt; echo two >> app.txt\n\
         while [ ! -e $R/limit ]; do sleep 0.1; done\n\
         printf '\\033[2J\\033[H'; cat $R/menu",
    );
    hub.shelbi(&["-p", "demo", "issue", "add", "Fix login", "--id", "fix-login", "--status", "todo"]);
    hub.shelbi(&["-p", "demo", "issue", "start", "fix-login", "--workspace", "alpha"]);
    let alpha = SwitchSession::Workspace { workspace: "alpha".into() };
    assert_eq!(hub.check(&alpha).limit, None, "working, not out of usage");
    let worktree = "work/.shelbi/wt/alpha";
    let branch = hub.git(worktree, &["branch", "--show-current"]);

    std::fs::write(hub.root.join("limit"), "").unwrap();
    let limit = hub.wait_for("the limit", || hub.check(&alpha).limit);
    assert_eq!((limit.runner.as_str(), limit.limit.as_deref()), ("claude", Some("weekly")));
    assert_eq!(limit.resets.as_deref(), Some("11pm (America/New_York)"));

    let started = Instant::now();
    let mut phases = Vec::new();
    run(&job(&alpha, RunnerKind::Codex), None, &mut |line| phases.push(line.to_string())).unwrap();
    assert!(started.elapsed() < Duration::from_secs(120), "it must not wait for the turn: {:?}", started.elapsed());
    // This Claude saves no conversation, so there is none to read.
    assert_eq!(phases, [SwitchPhase::Reading, SwitchPhase::Saving, SwitchPhase::Starting].map(|p| p.token()));

    let args = hub.wait_for("Codex", || Some(hub.read("codex-args")).filter(|a| !a.is_empty()));
    assert!(args.lines().next().unwrap().ends_with("/.shelbi/wt/alpha"), "{args}");
    assert!(args.contains("## No handoff from your previous session") && args.contains("git status"), "{args}");
    assert_eq!(hub.git(worktree, &["branch", "--show-current"]), branch);
    assert_eq!(hub.read(&format!("{worktree}/half-done.txt")), "half\n");
    assert_eq!(hub.read(&format!("{worktree}/app.txt")), "one\ntwo\n");
    let issue = hub.shelbi(&["-p", "demo", "issue", "show", "fix-login"]);
    assert!(issue.contains("in_progress") || issue.contains("in-progress"), "{issue}");
    let events = hub.read("home/events.log");
    assert!(events.contains("workspace=alpha agent-switch agent=developer result=ok"), "{events}");
    assert!(events.contains("detail=skipped-usage-limit"), "{events}");
}

/// A Review agent stopped by its limit: the slot's live session is replaced on
/// the same review, and what it left in the worktree stays.
#[test]
fn a_review_agent_stopped_by_its_limit_is_replaced_on_its_review() {
    let mut hub = Hub::new(
        "r",
        "case \"$PWD\" in\n\
         */alpha) echo two >> app.txt; git commit -qam two\n\
           printf '%s\\n' fix-login > .shelbi/shelbi-ready.tmp; mv .shelbi/shelbi-ready.tmp .shelbi/shelbi-ready ;;\n\
         */review-1) echo 'a bug' > notes.txt; printf '\\033[2J\\033[H'; cat $R/menu ;;\n\
         esac",
    );
    hub.shelbi(&["-p", "demo", "workspace", "add", "review-1", "--tag", "review"]);
    hub.restart_daemon();
    hub.shelbi(&["-p", "demo", "issue", "add", "Fix login", "--id", "fix-login", "--status", "todo"]);
    hub.shelbi(&["-p", "demo", "issue", "start", "fix-login", "--workspace", "alpha"]);
    let review = SwitchSession::Workspace { workspace: "review-1".into() };
    let worktree = "work/.shelbi/wt/review-1";
    hub.wait_for("the review's limit", || {
        let question = SwitchRequest::Check { session: review.clone() };
        matches!(hub.ask(question), SwitchReply::Checked(SessionCheck { limit: Some(_), .. })).then_some(())
    });
    let commit = hub.git(worktree, &["rev-parse", "HEAD"]);

    run(&job(&review, RunnerKind::Codex), None, &mut |_| {}).unwrap();
    let args = hub.wait_for("Codex", || Some(hub.read("codex-args")).filter(|a| !a.is_empty()));
    assert!(args.lines().next().unwrap().ends_with("/.shelbi/wt/review-1"), "{args}");
    assert!(args.contains("## No handoff from your previous session"), "{args}");
    assert_eq!(hub.git(worktree, &["rev-parse", "HEAD"]), commit);
    assert_eq!(hub.read(&format!("{worktree}/notes.txt")), "a bug\n");
    assert!(hub.shelbi(&["-p", "demo", "issue", "show", "fix-login"]).contains("review"));
}

/// Claude Code saves what was said. An orchestrator at its limit is asked for
/// nothing: the next one is sent to that (`switch-reads-history`).
#[test]
fn an_orchestrator_at_its_limit_is_read_by_the_next_one() {
    let hub = Hub::new(
        "h",
        "id=; was=; for a; do [ \"$was\" = --session-id ] && id=$a; was=$a; done\n\
         at=$HOME/.claude/projects/$(pwd -P | sed 's/[^A-Za-z0-9]/-/g'); mkdir -p $at\n\
         now=$(date -u +%Y-%m-%dT%H:%M:%SZ)\n\
         { echo '{\"type\":\"user\",\"timestamp\":\"'$now'\",\"cwd\":\"'$(pwd -P)'\",\"message\":{\"content\":\"Is t9 done yet?\"}}'\n\
         echo '{\"type\":\"assistant\",\"timestamp\":\"'$now'\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"Nearly.\"}]}}'; } > $at/$id.jsonl\n\
         printf '\\033[2J\\033[H'; cat $R/menu",
    );
    hub.shelbi(&["-p", "demo", "orchestrate"]);
    let orchestrator = SwitchSession::Orchestrator;
    hub.wait_for("a conversation to read", || hub.check(&orchestrator).conversation_readable.then_some(()));

    let mut phases = Vec::new();
    run(&job(&orchestrator, RunnerKind::Pi), None, &mut |line| phases.push(line.to_string())).unwrap();
    assert_eq!(phases, [SwitchPhase::Reading, SwitchPhase::Saving, SwitchPhase::Starting].map(|p| p.token()));
    let events = hub.read("home/events.log");
    assert!(events.contains("orchestrator-switch result=ok from=claude") && events.contains("detail=conversation"), "{events}");

    let file = "home/projects/demo/previous-session.md";
    let saved = hub.read(file);
    assert!(saved.contains("Is t9 done yet?") && saved.contains("Nearly."), "{saved}");
    let mode = std::os::unix::fs::PermissionsExt::mode(&std::fs::metadata(hub.root.join(file)).unwrap().permissions());
    assert_eq!(mode & 0o777, 0o600);
    let instructions = hub.read("home/projects/demo/.claude/agent-instructions.md");
    assert!(instructions.contains("## You are taking over from another session"), "{instructions}");
    assert!(instructions.contains(file) && !instructions.contains("shelbi:takeover"), "{instructions}");
    let args = hub.wait_for("Pi", || Some(hub.read("pi-args")).filter(|a| !a.is_empty()));
    assert!(args.contains("You are also taking over from a session"), "its first prompt says so too: {args}");
}

/// Switch without handoff, pressed while the orchestrator writes nothing.
#[test]
fn the_user_ends_an_orchestrators_wait_for_a_handoff() {
    let hub = Hub::new("o", ":");
    hub.shelbi(&["-p", "demo", "orchestrate"]);
    let orchestrator = SwitchSession::Orchestrator;
    let (mut skipped, mut went_on) = (None, None);
    run(&job(&orchestrator, RunnerKind::Pi), None, &mut |line| {
        if line == SwitchPhase::Handoff.token() {
            let pressed = Instant::now();
            skipped = Some((hub.ask(SwitchRequest::SkipHandoff { session: orchestrator.clone() }), pressed));
        } else if line == SwitchPhase::Starting.token() {
            went_on = Some(Instant::now());
        }
    })
    .unwrap();
    let (reply, pressed) = skipped.unwrap();
    assert_eq!(reply, SwitchReply::Skipped(true));
    // Confirming that an unresponsive agent took the request alone takes 15 seconds.
    let waited = went_on.unwrap() - pressed;
    assert!(waited < Duration::from_secs(14), "went on {waited:?} after the button");
    let events = hub.read("home/events.log");
    assert!(events.contains("orchestrator-switch result=ok from=claude"), "{events}");
    assert!(events.contains("detail=skipped-by-user"), "{events}");
    let read = hub.read("home/projects/demo/.claude/agent-instructions.md");
    assert!(read.contains("No handoff from the previous orchestrator"), "{read}");
    hub.wait_for("Pi", || Some(hub.read("pi-args")).filter(|a| !a.is_empty()));
}

/// The rollback in the bug report: an orchestrator that never answers, no
/// button pressed. With no handoff to wait on, the launch returns before the
/// new session can be found, which used to read as "it exited as it started".
#[test]
fn a_switch_whose_handoff_never_came_still_starts_the_new_provider() {
    let hub = Hub::new("t", ":");
    hub.shelbi(&["-p", "demo", "orchestrate"]);
    run(&job(&SwitchSession::Orchestrator, RunnerKind::Pi), None, &mut |_| {}).unwrap();
    let events = hub.read("home/events.log");
    assert!(!events.contains("result=rolled-back"), "{events}");
    let done = events.lines().find(|l| l.contains("orchestrator-switch result=ok")).unwrap_or_else(|| panic!("{events}"));
    assert!(done.contains("detail=unconfirmed") || done.contains("detail=timeout"), "{done}");
    hub.wait_for("Pi", || Some(hub.read("pi-args")).filter(|a| !a.is_empty()));
}
