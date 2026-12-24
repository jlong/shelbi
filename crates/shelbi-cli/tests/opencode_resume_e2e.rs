//! An OpenCode agent reopened on its session gets its prompt, over the real
//! binary and a real `shelbi daemon`, with a stub `opencode`.
//!
//! The stub keeps the part of OpenCode that matters here: it submits `--prompt`
//! only into a session it doesn't have yet, and otherwise leaves it in the
//! composer. It also stands in for Shelbi's plugin (which the Node suite tests),
//! taking inbox entries and acking them, and answers `api session.get`.
//!
//! Everything lives under one temp directory: its own Shelbi home, `HOME`, repo
//! and origin. Nothing reaches the real `~/.shelbi` or the live hub.

// Unix only: `opencode` is a `#!/bin/sh` stub.
#![cfg(unix)]

use std::path::PathBuf;
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

use shelbi_state::test_support::write_executable;

const BIN: &str = env!("CARGO_BIN_EXE_shelbi");

/// Long enough for a loaded machine; a test only waits this long to fail.
const SETTLE: Duration = Duration::from_secs(90);

/// `$ROOT/ses/<id>` holds when a session's newest turn started; `$ROOT/turns`
/// gets one line per turn; `$ROOT/composer` one per prompt left unsent. With
/// `$ROOT/dead` there, the TUI takes no prompt by any road.
const OPENCODE: &str = r#"#!/bin/sh
case "$1" in --version) echo 2.6.6; exit 0 ;; esac
if [ "$1" = api ]; then
  for last; do :; done
  id=${last#sessionID=}
  [ -f "$ROOT/ses/$id" ] || { echo '{"_tag":"SessionNotFoundError"}'; exit 1; }
  printf '{"data":{"id":"%s","time":{"created":1,"busy":%s}}}\n' "$id" "$(cat "$ROOT/ses/$id")"
  exit 0
fi
[ ! -e "$ROOT/dead" ] || exec cat
while [ $# -gt 0 ]; do
  case "$1" in
    --session) id=$2; shift ;;
    --prompt) prompt=$2; shift ;;
  esac
  shift
done
turn() {
  echo "$id $1" >> "$ROOT/turns"
  n=$(($(cat "$ROOT/ses/$id" 2>/dev/null || echo 0) + 1))
  echo $n > "$ROOT/ses/$id"
}
if [ -z "${prompt:-}" ]; then :
elif [ -f "$ROOT/ses/$id" ]; then echo "$id" >> "$ROOT/composer"
else turn flag
fi
dir=.shelbi/opencode
mkdir -p "$dir/inbox" "$dir/ack"
echo up > "$dir/plugin.alive"
# The poller notes what a slot's title says when it sees it up.
printf '\033]2;shelbi:working\007'
while :; do
  for entry in "$dir"/inbox/*.json; do
    mv "$entry" "$entry.taken" 2>/dev/null || continue
    delivery=$(basename "$entry" .json)
    kind=other
    grep -q 'You are being resumed' "$entry.taken" && kind=resumed
    grep -q 'Shelbi restarted this session (`shelbi issue resume`)' "$entry.taken" && kind=resume-note
    grep -q 'Shelbi restarted this session (a crash)' "$entry.taken" && kind=crash-note
    grep -q 'Bootstrap on session start' "$entry.taken" && kind=bootstrap
    rm "$entry.taken"
    turn "inbox:$kind"
    printf '{"id":"%s","status":"admitted"}\n' "$delivery" > "$dir/ack/.$delivery"
    mv "$dir/ack/.$delivery" "$dir/ack/$delivery.json"
  done
  sleep 0.1
done
"#;

struct Hub {
    root: PathBuf,
    daemon: Option<Child>,
}

impl Hub {
    fn new(tag: &str) -> Self {
        // Short, so a session socket's path fits.
        let root = PathBuf::from(format!("/tmp/sor-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for dir in ["home", "bin", "work", "t", "ses"] {
            std::fs::create_dir_all(root.join(dir)).unwrap();
        }
        let mut hub = Hub { root, daemon: None };
        std::os::unix::fs::symlink(BIN, hub.root.join("bin/shelbi")).unwrap();
        write_executable(hub.root.join("bin/gh"), "#!/bin/sh\nexit 1\n");
        write_executable(hub.root.join("bin/opencode"), OPENCODE.replace("$ROOT", &hub.root.display().to_string()));

        std::fs::write(hub.root.join("work/app.txt"), "one\n").unwrap();
        hub.git(&["init", "-q", "-b", "main"]);
        hub.git(&["add", "-A"]);
        hub.git(&["commit", "-q", "-m", "one"]);
        let origin = hub.root.join("origin.git").display().to_string();
        hub.git(&["init", "-q", "--bare", "-b", "main", &origin]);
        hub.git(&["remote", "add", "origin", &origin]);
        hub.git(&["push", "-q", "-u", "origin", "main"]);

        // `init` takes a runner whose `--version` needs over 5 s for one that
        // isn't installed, which a loaded machine can make of the stub's first
        // run. It stops before writing anything, so ask again.
        hub.wait_for("init", || {
            let init = ["init", "-y", "--project", "demo", "--mode", "global", "--runner", "opencode"];
            let out = hub.try_shelbi(&init);
            let slow = String::from_utf8_lossy(&out.stderr).contains("was not found on PATH");
            (!slow).then(|| ok(&init, &out))
        });
        // The login shell a session starts in may put another `opencode` first.
        let stub = format!("command: {}", hub.root.join("bin/opencode").display());
        hub.edit_config("command: opencode", &stub);
        hub.shelbi(&["-p", "demo", "workspace", "add", "alpha"]);
        hub.start_daemon();
        hub
    }

    fn edit_config(&self, from: &str, to: &str) {
        let config = self.root.join("home/projects/demo.yaml");
        let text = std::fs::read_to_string(&config).unwrap();
        let edited = text.replacen(from, to, 1);
        assert_ne!(edited, text, "{text}");
        std::fs::write(&config, edited).unwrap();
    }

    /// `program` with nothing of the test's own environment.
    fn command(&self, program: &str, args: &[&str]) -> Command {
        let mut cmd = Command::new(program);
        cmd.args(args)
            .current_dir(self.root.join("work"))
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
        self.wait_for("the daemon", || std::os::unix::net::UnixStream::connect(&sock).ok());
    }

    /// Start `fix-it` on `alpha`, as a new session.
    fn start_worker(&self) {
        self.shelbi(&["-p", "demo", "issue", "add", "Fix it", "--id", "fix-it", "--status", "todo"]);
        self.shelbi(&["-p", "demo", "issue", "start", "fix-it", "--workspace", "alpha"]);
        self.wait_for("the first turn", || (self.turns("ses_shelbi").len() == 1).then_some(()));
    }

    /// How each turn's prompt arrived, for the session ids starting `prefix`,
    /// after checking they are all one session.
    fn turns(&self, prefix: &str) -> Vec<String> {
        let log = std::fs::read_to_string(self.root.join("turns")).unwrap_or_default();
        let turns: Vec<_> = log
            .lines()
            .filter_map(|l| l.split_once(' '))
            .filter(|(id, _)| id.starts_with(prefix) && (prefix.ends_with("orch") || !id.starts_with("ses_shelbiorch")))
            .collect();
        assert!(turns.windows(2).all(|w| w[0].0 == w[1].0), "one session: {log}");
        turns.into_iter().map(|(_, how)| how.to_string()).collect()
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

#[test]
fn a_resumed_worker_gets_its_prompt_once_and_a_lost_one_fails_the_resume() {
    let hub = Hub::new("w");
    hub.start_worker();
    assert_eq!(hub.turns("ses_shelbi"), ["flag"], "a new session takes its prompt from `--prompt`");

    let resume = ["-p", "demo", "issue", "resume", "fix-it"];
    hub.shelbi(&resume);
    assert_eq!(hub.turns("ses_shelbi"), ["flag", "inbox:resume-note"]);
    assert!(!hub.root.join("composer").exists(), "nothing is left in the composer");
    let events = hub.events();
    let last = events.lines().rfind(|l| l.contains(" dispatch ")).unwrap_or_default();
    assert!(last.contains("status=confirmed detail=inbox_admitted"), "{events}");

    // The pane comes up but never takes the prompt: neither road starts a turn.
    std::fs::write(hub.root.join("dead"), "").unwrap();
    let lost = hub.try_shelbi(&resume);
    let said = String::from_utf8_lossy(&lost.stderr);
    assert!(!lost.status.success() && said.contains("didn't get its prompt"), "{said}");
    assert!(hub.events().contains("status=stalled detail=opencode_paste_unconfirmed"), "{}", hub.events());
    assert_eq!(hub.turns("ses_shelbi").len(), 2);
}

/// The supervisor reopens the session the crashed pane was on: the same id, so
/// the same generation in the ledger.
#[test]
fn a_crashed_worker_comes_back_on_its_session() {
    let hub = Hub::new("c");
    hub.start_worker();
    let ledger = hub.root.join("home/projects/demo/workspaces/alpha");
    // The supervisor only brings back a pane it has seen up.
    hub.wait_for("the poller to see the worker", || ledger.join("status.yaml").exists().then_some(()));
    let session = || {
        let file = std::fs::read_to_string(ledger.join("agent-sessions.yaml")).unwrap();
        let kept = |l: &&str| ["id:", "generation:"].iter().any(|key| l.trim_start().starts_with(key));
        file.lines().filter(kept).map(str::to_string).collect::<Vec<_>>()
    };
    let before = session();
    assert_eq!(before.len(), 2, "{before:?}");

    let sessions = hub.root.join("home/sessions");
    let agent = shelbi_client::list(&sessions).unwrap().into_iter().find(|s| s.alive && s.meta.name.contains("alpha"));
    unsafe { libc::kill(agent.expect("a running worker").meta.pid as libc::pid_t, libc::SIGKILL) };
    hub.wait_for("the reopened session's turn", || (hub.turns("ses_shelbi").len() > 1).then_some(()));
    // `turns` has checked that they are one session.
    assert_eq!(hub.turns("ses_shelbi"), ["flag", "inbox:crash-note"]);
    assert_eq!(session(), before);
}

/// Start the orchestrator, end its session, and let the next launch reopen it.
fn reopen_the_orchestrator(hub: &Hub) {
    hub.shelbi(&["-p", "demo", "orchestrate"]);
    hub.wait_for("the first turn", || (hub.turns("ses_shelbiorch").len() == 1).then_some(()));

    // The next launch, whether this command's or the daemon's supervisor's,
    // reopens the session.
    hub.shelbi(&["session", "kill", "demo/orch"]);
    hub.wait_for("the reopened session's turn", || {
        let _ = hub.try_shelbi(&["-p", "demo", "orchestrate"]);
        (hub.turns("ses_shelbiorch").len() > 1).then_some(())
    });
    assert_eq!(hub.turns("ses_shelbiorch"), ["flag", "inbox:bootstrap"]);
    assert!(!hub.root.join("composer").exists(), "nothing is left in the composer");
}

#[test]
fn a_reopened_orchestrator_gets_its_startup_prompt_once() {
    reopen_the_orchestrator(&Hub::new("a"));
}

#[test]
fn a_reopened_heartbeat_orchestrator_gets_its_startup_prompt_once() {
    let hub = Hub::new("h");
    hub.edit_config("orchestrator:\n", "orchestrator:\n  awareness: heartbeat\n");
    reopen_the_orchestrator(&hub);
}
