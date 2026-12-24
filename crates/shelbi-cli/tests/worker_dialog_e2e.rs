//! A worker whose Claude opens a dialog over its prompt, driven through the real
//! poller and the real send path against a real `shelbi __session`, on a local
//! workspace and on an SSH one.
//!
//! The agent is a stand-in for Claude Code's screen: an input box that takes a
//! paste and submits it on Enter, and the dialogs that replace the box. It logs
//! every byte a dialog receives, which is what these tests are about: Claude's
//! offer to set up auto mode may only ever get Escape, since Enter and Space can
//! accept a scan of the user's shell history.
//!
//! For the SSH workspace, session traffic rides an in-process relay and `ssh` is
//! a stub that runs the command here.

// Unix only: the stand-in is a perl script on a PTY, and `ssh` is a shell stub.
#![cfg(unix)]

use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use shelbi_app::diff::AgentDelivery;
use shelbi_client::{serve_relay, RelayChannel};
use shelbi_core::{Error, Host, Result};
use shelbi_orchestrator::agent_send::send_to_workspace;
use shelbi_orchestrator::poller::WorkspacePoller;
use shelbi_orchestrator::remote_session::{self, RelayHandle, RemoteSsh};
use shelbi_orchestrator::session_backend::{backend, SessionBackend, SessionTarget, SlotSession};
use shelbi_orchestrator::switch::check_session;
use shelbi_orchestrator::workspace::{push_worker_directive, workspace_target};
use shelbi_session::SpawnSpec;
use shelbi_ssh::failure::ConnectionFailure;

mod common;

/// The tests set process-wide env and the relay seam.
static ENV_LOCK: Mutex<()> = Mutex::new(());

/// `perl agent.pl <dir> <scenario>`. Scenarios: `setup` and `permission` start
/// on that dialog, `idle` starts at the prompt, and `race-kept` / `race-lost`
/// open the setup prompt right after a paste, with the pasted text still in the
/// box afterwards or gone. `limit` shows the menu of a reached weekly limit, and
/// `limit-text` a prompt under a diff that quotes one. Writes `keys` (hex of each byte a dialog got),
/// `stray` (an Escape that reached the input box) and `prompts` (what was
/// submitted). The permission dialog closes when `answered` appears.
const AGENT: &str = r#"
use strict; $| = 1;
my ($dir, $scenario) = @ARGV;
my $dialog = $scenario =~ /^(setup|permission|limit)$/ ? $1 : '';
my $race = $scenario =~ /^race/;
my ($in, $box, $said) = ('', '', '');
system('stty raw -echo');
sub note { my ($file, $text) = @_; open(my $f, '>>', "$dir/$file"); print $f $text; close $f }
sub draw {
  my $rule = "\xe2\x94\x80" x 60;
  my $cursor = "\xe2\x9d\xaf";
  my $shown = $box; $shown =~ s/\n/\r\n  /g;
  print "\e[2J\e[H\e]2;shelbi:idle\a\e[?2004h", "Waiting on the build.\r\n$said\r\n";
  my $banner = "  \xe2\x8e\xbf  You've hit your weekly limit \xc2\xb7 resets 11pm (America/New_York)";
  print "+$banner\r\n- say what happens at a usage limit\r\n" if $scenario eq 'limit-text';
  if ($dialog eq 'limit') {
    print "$banner\r\n\r\n$cursor /rate-limit-options\r\n\r\n$rule\r\n  What do you want to do?\r\n\r\n",
          "  $cursor 1. Stop and wait for limit to reset\r\n    2. Upgrade your plan\r\n\r\n",
          "  enter to confirm \xc2\xb7 esc to cancel";
  } elsif ($dialog eq 'setup') {
    print "  Teach auto mode about your environment?\r\n",
          "    How you use Claude here     Mixed\r\n",
          "  $cursor Also scan shell history     on\r\n",
          "    Also scan your other repos  off\r\n",
          "    Continue\r\n",
          "  \xe2\x86\x91/\xe2\x86\x93 to navigate \xc2\xb7 space to toggle \xc2\xb7 esc to cancel";
  } elsif ($dialog eq 'permission') {
    print "Do you want to proceed?\r\n$cursor 1. Yes\r\n  2. No\r\n Enter to confirm \xc2\xb7 Esc to cancel";
  } else {
    print "$rule\r\n$cursor $shown\r\n$rule\r\n  ? for shortcuts";
  }
}
draw();
while (1) {
  my $r = ''; vec($r, 0, 1) = 1;
  if (select($r, undef, undef, 0.05)) { sysread(STDIN, $in, 65536, length $in) or exit }
  if ($dialog eq 'permission' && -e "$dir/answered") { $dialog = ''; draw() }
  while (length $in) {
    if ($dialog) {
      my $key = substr($in, 0, 1, '');
      note('keys', sprintf("%02x ", ord $key));
      if ($key eq "\e" && $dialog eq 'setup') { $dialog = ''; draw() }
    } elsif ($in =~ s/^\e\[200~(.*?)\e\[201~//s) {
      $box .= $1;
      if ($race) { $race = 0; $dialog = 'setup'; $box = '' if $scenario eq 'race-lost' }
      draw();
    } elsif ($in =~ /^\e\[2/) { last }
    elsif ($in =~ s/^\r//) {
      if (length $box) { note('prompts', "$box\n--\n"); $said = 'Took a prompt.'; $box = ''; draw() }
    }
    elsif ($in =~ s/^\e//) { note('stray', 'escape ') }
    else { $box .= substr($in, 0, 1, ''); draw() }
  }
}
"#;

/// `ssh <options> box [--] <command>`: run the command here.
const STUB_SSH: &str = r#"#!/bin/sh
while [ $# -gt 0 ]; do
  case "$1" in
    -O) exit 255 ;;
    -o|-L|-R|-S|-p|-l|-F|-i) shift 2 ;;
    --) shift; break ;;
    -*) shift ;;
    *) shift; break ;;
  esac
done
[ "$1" = -- ] && shift
exec /bin/sh -c "$*"
"#;

struct RelayHere;

impl RemoteSsh for RelayHere {
    fn launch(&self, _host: &Host, _bin: &str, _spec: &SpawnSpec) -> Result<()> {
        Err(Error::Other("nothing should be launched in these tests".into()))
    }

    fn open_relay(&self, _host: &Host, _bin: &str) -> std::result::Result<RelayHandle, ConnectionFailure> {
        let root = shelbi_state::sessions_dir().map_err(|e| Error::Other(e.to_string()))?;
        let (hub, relay) = UnixStream::pair().map_err(Error::Io)?;
        let relay_read = relay.try_clone().map_err(Error::Io)?;
        let handle = std::thread::spawn(move || {
            let _ = serve_relay(Box::new(relay_read), Box::new(relay), &root);
        });
        let hub_read = hub.try_clone().map_err(Error::Io)?;
        let channel = RelayChannel::new(Box::new(hub_read), Box::new(hub))
            .map_err(|e| Error::Other(format!("relay channel: {e}")))?;
        Ok(RelayHandle::new(channel, Box::new(handle)))
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Where {
    Local,
    Ssh,
}

/// Project `demo` with issue `t` in progress on workspace `alice`, whose agent is
/// the stand-in.
struct Worker {
    home: tempfile::TempDir,
    host: Host,
    target: SessionTarget,
    poller: Option<WorkspacePoller>,
    path: Option<std::ffi::OsString>,
    _env: MutexGuard<'static, ()>,
}

impl Worker {
    fn new(place: Where, scenario: &str) -> Self {
        let env = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let home = tempfile::Builder::new().prefix("shb-dlg").tempdir_in(common::tmp_dir()).unwrap();
        let root = home.path();
        let repo = root.join("repo");
        for dir in ["projects/demo/tasks", "repo/.shelbi/wt/alice/.shelbi/messages", "bin"] {
            std::fs::create_dir_all(root.join(dir)).unwrap();
        }
        let (machine, host) = match place {
            Where::Local => ("kind: local", Host::Local),
            Where::Ssh => ("kind: ssh, host: box", Host::Ssh { host: "box".into() }),
        };
        std::fs::write(
            root.join("projects/demo.yaml"),
            format!(
                "name: demo\nrepo: {repo}\ndefault_branch: main\nworkspace_poll_interval_secs: 1\n\
                 orchestrator:\n  runner: claude\n\
                 agent_runners:\n  claude:\n    command: claude\n    flags: []\n\
                 machines:\n  - {{ name: box, {machine}, work_dir: {repo} }}\n\
                 workspaces:\n  - {{ name: alice, machine: box, runner: claude }}\n",
                repo = repo.display()
            ),
        )
        .unwrap();
        let t0 = "2026-01-01T00:00:00+00:00";
        std::fs::write(
            root.join("projects/demo/tasks/t.md"),
            format!(
                "---\nid: t\ntitle: Title\ncolumn: in_progress\npriority: 0\nassigned_to: alice\n\
                 created_at: {t0}\nupdated_at: {t0}\n---\nbody\n"
            ),
        )
        .unwrap();
        // The SessionStart hook's part: the channel is open and all read.
        std::fs::write(root.join("repo/.shelbi/wt/alice/.shelbi/messages/t.log"), "").unwrap();
        std::fs::write(root.join("repo/.shelbi/wt/alice/.shelbi/messages/t.cursor"), "1\n").unwrap();
        std::fs::write(root.join("agent.pl"), AGENT).unwrap();
        shelbi_state::test_support::write_executable(root.join("bin/ssh"), STUB_SSH);

        let path = std::env::var_os("PATH");
        let mut dirs = vec![root.join("bin")];
        dirs.extend(std::env::split_paths(path.as_deref().unwrap_or_default()));
        std::env::set_var("PATH", std::env::join_paths(dirs).unwrap());
        std::env::set_var("SHELBI_HOME", root);
        for var in ["SHELBI_ROOT", "SHELBI_HUB_SOCK", "SHELBI_CONTROL_SOCK", "SHELBI_HUB_ADDR"] {
            std::env::remove_var(var);
        }
        remote_session::set_test_seam(Some(Arc::new(RelayHere)));

        let project = shelbi_state::load_project("demo").unwrap();
        let target = workspace_target(&project, project.workspace("alice").unwrap()).unwrap();
        let spec = SpawnSpec {
            env: Vec::new(),
            pane: None,
            name: if place == Where::Local { "demo/ws/alice" } else { "w-alice/ws/agent" }.into(),
            cwd: root.to_path_buf(),
            cols: 100,
            rows: 30,
            task: Some("t".into()),
            raw_output_log: false,
            child_argv: ["perl", &root.join("agent.pl").to_string_lossy(), &root.to_string_lossy(), scenario]
                .map(str::to_string)
                .to_vec(),
        };
        shelbi_client::spawn_with_exe(Path::new(env!("CARGO_BIN_EXE_shelbi")), &spec).expect("spawn the worker");
        let worker = Worker { home, host, target, poller: None, path, _env: env };
        worker.wait("the worker's screen", |w| w.screen().contains("Waiting on the build."));
        worker
    }

    fn poll(&mut self) {
        let poller = WorkspacePoller::start("demo");
        assert!(poller.is_active());
        self.poller = Some(poller);
    }

    fn screen(&self) -> String {
        backend().snapshot(&self.host, &self.target).unwrap_or_default()
    }

    fn read(&self, file: &str) -> String {
        std::fs::read_to_string(self.home.path().join(file)).unwrap_or_default()
    }

    /// The bytes the dialog was sent, in hex.
    fn keys(&self) -> String {
        self.read("keys").trim().to_string()
    }

    fn worktree(&self) -> PathBuf {
        self.home.path().join("repo/.shelbi/wt/alice")
    }

    fn cursor(&self) -> String {
        self.read("repo/.shelbi/wt/alice/.shelbi/messages/t.cursor").trim().to_string()
    }

    #[track_caller]
    fn wait(&self, what: &str, done: impl Fn(&Self) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(40);
        while !done(self) {
            assert!(
                Instant::now() < deadline,
                "never saw {what}\nkeys: {}\nprompts: {}\nevents: {}\nscreen:\n{}",
                self.keys(),
                self.read("prompts"),
                self.read("events.log"),
                self.screen()
            );
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.poller.take();
        let _ = backend().kill(&self.host, &self.target);
        remote_session::set_test_seam(None);
        std::env::remove_var("SHELBI_HOME");
        if let Some(path) = self.path.take() {
            std::env::set_var("PATH", path);
        }
    }
}

/// Nobody sends anything: the poller names the prompt and declines it.
fn the_poller_reports_and_closes_the_setup_prompt(place: Where) {
    let mut worker = Worker::new(place, "setup");
    worker.poll();
    worker.wait("the prompt named and cleared", |w| {
        let events = w.read("events.log");
        events.contains("reason=dialog:auto-mode-setup") && events.contains("reason=dialog:auto-mode-setup:cleared")
    });
    // A few more polls press nothing else, there or at the prompt behind it.
    std::thread::sleep(Duration::from_secs(3));
    assert_eq!(worker.keys(), "1b");
    assert_eq!(worker.read("stray"), "");
}

#[test]
fn the_poller_closes_the_setup_prompt_locally() {
    the_poller_reports_and_closes_the_setup_prompt(Where::Local);
}

#[test]
fn the_poller_closes_the_setup_prompt_over_ssh() {
    the_poller_reports_and_closes_the_setup_prompt(Where::Ssh);
}

/// A job's result sent while the setup prompt is open closes it first.
fn a_send_closes_the_setup_prompt_first(place: Where) {
    let worker = Worker::new(place, "setup");
    let sent = send_to_workspace("demo", "alice", "Your job finished: ok").unwrap();
    assert!(matches!(sent, AgentDelivery::Submitted), "{sent:?}");
    assert_eq!(worker.keys(), "1b");
    assert_eq!(worker.read("prompts"), "Your job finished: ok\n--\n");
}

#[test]
fn a_send_gets_past_the_setup_prompt_locally() {
    a_send_closes_the_setup_prompt_first(Where::Local);
}

#[test]
fn a_send_gets_past_the_setup_prompt_over_ssh() {
    a_send_closes_the_setup_prompt_first(Where::Ssh);
}

/// The prompt opens between the paste and its Enter. The Enter is held back, and
/// the message arrives once, whether or not Claude kept the pasted text.
fn a_prompt_that_opens_mid_send(place: Where, scenario: &str) {
    let worker = Worker::new(place, scenario);
    let sent = send_to_workspace("demo", "alice", "Your job finished: ok").unwrap();
    assert!(matches!(sent, AgentDelivery::Submitted), "{sent:?}");
    assert_eq!(worker.keys(), "1b");
    assert_eq!(worker.read("prompts"), "Your job finished: ok\n--\n");
}

#[test]
fn a_message_the_setup_prompt_swallowed_is_sent_again() {
    a_prompt_that_opens_mid_send(Where::Ssh, "race-lost");
}

#[test]
fn a_message_the_setup_prompt_covered_is_submitted_once() {
    a_prompt_that_opens_mid_send(Where::Local, "race-kept");
}

/// A dialog that is someone's to answer gets no key at all, and the message
/// reaches the worker after it's answered.
fn a_message_waits_for_a_dialog(place: Where) {
    let mut worker = Worker::new(place, "permission");
    let sent = send_to_workspace("demo", "alice", "Your job finished: ok").unwrap();
    assert!(matches!(sent, AgentDelivery::Queued), "{sent:?}");
    let events = worker.read("events.log");
    assert!(events.contains("status=queued detail=dialog_open_permission"), "{events}");

    worker.poll();
    worker.wait("the dialog reported", |w| w.read("events.log").contains("reason=dialog:permission"));
    assert_eq!((worker.keys(), worker.read("prompts")), (String::new(), String::new()));

    std::fs::write(worker.home.path().join("answered"), "").unwrap();
    worker.wait("the message", |w| w.read("prompts").contains("Your job finished: ok"));
    worker.wait("the log read", |w| w.cursor() == "2");
    assert_eq!(worker.keys(), "");
}

#[test]
fn a_message_waits_for_a_permission_dialog_locally() {
    a_message_waits_for_a_dialog(Where::Local);
}

#[test]
fn a_message_waits_for_a_permission_dialog_over_ssh() {
    a_message_waits_for_a_dialog(Where::Ssh);
}

/// Nothing ends a turn here, so only the poller can deliver these.
fn directives_reach_an_idle_worker(place: Where) {
    let mut worker = Worker::new(place, "idle");
    worker.poll();
    let push = |body: &str| push_worker_directive(&worker.host, &worker.worktree(), "t", body).expect("pushed");
    let first = push("rebase first");
    worker.wait("the first directive", |w| w.cursor() == "2");
    let second = push("then run the tests");
    worker.wait("the second directive", |w| w.cursor() == "3");
    worker.wait("both acks", |w| {
        let events = w.read("events.log");
        [&first, &second].iter().all(|id| {
            events.lines().any(|l| l.contains(&format!("message={id} ")) && l.contains("ack=") && l.contains("worker"))
        })
    });
    // More polls don't deliver them again.
    std::thread::sleep(Duration::from_secs(3));
    assert_eq!(
        worker.read("prompts"),
        "Shelbi message (directive): rebase first\n--\n\
         Shelbi message (directive): then run the tests\n--\n"
    );
}

#[test]
fn a_directive_reaches_an_idle_local_worker() {
    directives_reach_an_idle_worker(Where::Local);
}

#[test]
fn a_directive_reaches_an_idle_ssh_worker() {
    directives_reach_an_idle_worker(Where::Ssh);
}

/// Switch provider looks at the live session (`switch-without-handoff`), here or
/// on the machine it runs on: a reached limit is found, text about one isn't,
/// and a session that ended is seen to be gone.
fn a_switch_sees_whether_the_session_is_out_of_usage(place: Where) {
    let alice = shelbi_proto::control::SwitchSession::Workspace { workspace: "alice".into() };
    {
        let worker = Worker::new(place, "limit-text");
        worker.wait("the diff", |w| w.screen().contains("You've hit your weekly limit"));
        assert_eq!(check_session("demo", &alice).unwrap().limit, None);
    }
    let worker = Worker::new(place, "limit");
    worker.wait("the limit's menu", |w| w.screen().contains("esc to cancel"));
    let limit = check_session("demo", &alice).unwrap().limit.expect("out of usage");
    assert_eq!((limit.runner.as_str(), limit.limit.as_deref()), ("claude", Some("weekly")));
    assert_eq!(limit.resets.as_deref(), Some("11pm (America/New_York)"));

    let live = backend().slot_session(&worker.host, &worker.target);
    assert!(matches!(live, SlotSession::Live(_)), "{live:?}");
    backend().kill(&worker.host, &worker.target).unwrap();
    worker.wait("the session gone", |w| backend().slot_session(&w.host, &w.target) == SlotSession::Gone);
}

#[test]
fn a_switch_sees_a_limit_locally() {
    a_switch_sees_whether_the_session_is_out_of_usage(Where::Local);
}

#[test]
fn a_switch_sees_a_limit_over_ssh() {
    a_switch_sees_whether_the_session_is_out_of_usage(Where::Ssh);
}
