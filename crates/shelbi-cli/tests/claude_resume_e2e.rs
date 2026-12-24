//! A Claude worker that is relaunched comes back in its own conversation
//! (`resume-claude-workers`), on this machine and on another: a real daemon and
//! real session processes over [`two_machines`], with a stand-in for Claude that
//! keeps its conversations the way Claude Code does. By `issue resume`, and by
//! itself after a crash, a quit and a reboot (`resume-after-crash`).

#![cfg(unix)]

mod two_machines;

use std::path::PathBuf;

use shelbi_app::orchestrator_switch::{run, SwitchJob};
use shelbi_core::RunnerKind;
use shelbi_proto::control::{SwitchScope, SwitchSession};
use two_machines::{exists, ok, wait_for, Machines};

/// Claude Code, as far as its conversations go. Each is a file in its home that
/// it adds every prompt to. `--session-id` starts one, `--resume` needs it to be
/// there, `--continue` takes the newest, and `/clear` moves to a new one. The
/// SessionStart hook hears which. The screen is a box that takes a paste and
/// submits it on Enter. `$HOME/launches` gets the flags of each launch. With
/// `$HOME/refuses` there, it knows none of the conversations it is asked for.
const CLAUDE: &str = r#"#!/usr/bin/perl
use strict; $| = 1;
if (grep { /^--(version|help)$/ } @ARGV) { print "2.1.358 (Claude Code)\n"; exit }
my ($how, $id, $prompt, @flags) = ('', '', '');
my @args = @ARGV;
while (defined(my $arg = shift @args)) {
  if ($arg =~ /^--(session-id|resume)$/) { ($how, $id) = ($1, shift @args); push @flags, $arg, $id }
  elsif ($arg eq '--continue') { $how = 'continue'; push @flags, $arg }
  elsif ($arg =~ /^--/) { shift @args }
  else { $prompt = $arg }
}
sub note { my ($file, $text) = @_; open(my $f, '>>', $file) or die "$file: $!"; print $f $text; close $f }
note("$ENV{HOME}/launches", "@flags\n");
my $kept = "$ENV{HOME}/.claude/projects/-work";
system('mkdir', '-p', $kept);
if ($how eq 'continue') {
  my ($newest) = sort { -M $a <=> -M $b } glob("$kept/*.jsonl");
  $newest =~ m{([^/]+)\.jsonl$} or do { print "No conversation found to continue\n"; exit 1 };
  $id = $1;
}
if ($how eq 'resume' && (-e "$ENV{HOME}/refuses" || !-e "$kept/$id.jsonl")) { print "No conversation found with session ID: $id\n"; exit 1 }
$ENV{CLAUDE_PROJECT_DIR} = $ENV{PWD};
sub started {
  open(my $h, '|-', "sh '$ENV{PWD}/.shelbi/hooks/session-start.sh' >/dev/null 2>&1") or die;
  print $h qq({"session_id":"$id","transcript_path":"$kept/$id.jsonl","source":"$_[0]"}); close $h;
}
started($how eq 'session-id' ? 'startup' : 'resume');
my ($in, $box, $busy) = ('', '', '');
sub draw {
  my $rule = "\xe2\x94\x80" x 60;
  my $shown = $box; $shown =~ s/\n/\r\n  /g;
  print "\e[2J\e[H\e]2;shelbi:", ($busy ? 'working' : 'idle'), "\a\e[?2004h", "$busy\r\n$rule\r\n\xe2\x9d\xaf $shown\r\n$rule\r\n  ? for shortcuts";
}
sub submit {
  my ($text) = @_;
  if ($text =~ m{^/clear}) { $id = sprintf('c1ea4ed0-0000-4000-8000-%012d', $$); note("$kept/$id.jsonl", ''); started('clear') }
  else { note("$kept/$id.jsonl", "$text\n"); $busy = 'Working (esc to interrupt)' }
}
system('stty raw -echo');
submit($prompt) if length $prompt;
draw();
while (sysread(STDIN, $in, 65536, length $in)) {
  while (length $in) {
    if ($in =~ s/^\e\[200~(.*?)\e\[201~//s) { $box .= $1 }
    elsif ($in =~ /^\e\[2/) { last }
    elsif ($in =~ s/^\r//) { my $text = $box; $box = ''; submit($text) if length $text }
    elsif ($in =~ s/^\e//) { }
    else { $box .= substr($in, 0, 1, '') }
    draw();
  }
}
"#;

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

struct Worker {
    m: Machines,
    workspace: &'static str,
    /// The home on the worker's machine.
    home: PathBuf,
}

impl Worker {
    /// The poller relaunches a worker that died, on this machine. A poll an
    /// hour leaves that to the test.
    fn new(tag: &str, workspace: &'static str, home: &str) -> Self {
        Self::polled(tag, workspace, home, 3600)
    }

    fn polled(tag: &str, workspace: &'static str, home: &str, secs: u32) -> Self {
        let mut m = Machines::new(tag, false);
        shelbi_state::test_support::write_executable(m.root.join("bin/login-shell"), LOGIN_SHELL);
        let rest = format!(
            "workspace_poll_interval_secs: {secs}\n\
             workspaces:\n  - {{ name: alice, machine: hub }}\n  - {{ name: charlie, machine: box }}\n"
        );
        m.dispatchable("claude", CLAUDE, &rest);
        m.start_daemon("l1.sock");
        let home = m.root.join(home);
        Worker { m, workspace, home }
    }

    fn issue(&self, args: &[&str]) {
        ok(&self.m.on_hub(&["-p", "demo", "issue"]).args(args).output().unwrap());
    }

    fn start(&self, task: &str) -> Vec<String> {
        self.issue(&["add", &format!("Try {task}"), "--id", task, "--status", "todo"]);
        self.launch(&["start", task, "--workspace", self.workspace])
    }

    fn resume(&self, task: &str) -> Vec<String> {
        self.launch(&["resume", task, "--workspace", self.workspace])
    }

    /// Run a command that launches Claude once, and the flags it launched with.
    fn launch(&self, args: &[&str]) -> Vec<String> {
        let before = self.launches().len();
        self.issue(args);
        self.launched(before + 1).pop().unwrap()
    }

    /// The flags of every launch so far.
    fn launches(&self) -> Vec<Vec<String>> {
        let all = std::fs::read_to_string(self.home.join("launches")).unwrap_or_default();
        all.lines().map(|l| l.split_whitespace().map(str::to_string).collect()).collect()
    }

    /// The flags of every launch once there have been `count`, and no more.
    fn launched(&self, count: usize) -> Vec<Vec<String>> {
        let now = wait_for("Claude", || Some(self.launches()).filter(|l| l.len() >= count));
        assert_eq!(now.len(), count, "{now:?}");
        now
    }

    /// Wait until the poller has seen the worker up, or a crash isn't its to
    /// mend.
    fn seen_up(&self) {
        let status = self.m.root.join("hub/projects/demo/workspaces").join(self.workspace).join("status.yaml");
        let _ = std::fs::remove_file(&status);
        wait_for("the poller to see the worker", || exists(&status));
    }

    /// Kill the worker's session process outright.
    fn kill(&self) {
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

    fn transcript(&self, id: &str) -> PathBuf {
        self.home.join(".claude/projects/-work").join(format!("{id}.jsonl"))
    }

    /// What was said in conversation `id`, once it has `words` in it.
    fn said(&self, id: &str, words: &str) -> String {
        wait_for(&format!("{words:?} in {id}"), || {
            std::fs::read_to_string(self.transcript(id)).ok().filter(|t| t.contains(words))
        })
    }

    /// The last `session` line on `events.log`, from `task=` on.
    fn event(&self) -> String {
        let events = self.m.events();
        let line = events.lines().rfind(|l| l.contains(" session project=demo ")).expect("a session line");
        line.split_once("project=demo ").unwrap().1.to_string()
    }

    fn assert_event(&self, task: &str, how: &str) {
        assert_eq!(self.event(), format!("task={task} workspace={} runner=claude {how}", self.workspace));
    }

    /// The pane's report of its conversation, in its worktree.
    fn report(&self) -> PathBuf {
        self.m.root.join("work/.shelbi/wt").join(self.workspace).join(".shelbi/agent-session")
    }
}

const NOTE: &str = "Your conversation is intact";

fn a_worker_comes_back_in_its_own_conversation(w: &Worker) {
    let launched = w.start("t1");
    let [flag, first] = &launched[..] else { panic!("{launched:?}") };
    assert_eq!(flag, "--session-id");
    w.assert_event("t1", "status=fresh reason=dispatch");
    w.said(first, "Try t1");

    // Killed, and brought back: the same conversation, told only that it was.
    w.kill();
    assert_eq!(w.resume("t1"), ["--resume", first]);
    w.assert_event("t1", "status=resumed reason=manual");
    let said = w.said(first, NOTE);
    assert_eq!(said.matches("Try t1").count(), 1, "the task isn't said twice:\n{said}");

    // Another issue on the slot, whose conversation is now the newest.
    w.issue(&["move", "t1", "--to", "todo"]);
    let other = w.start("t2");
    assert_eq!(other[0], "--session-id");
    assert_ne!(&other[1], first);
    w.said(&other[1], "Try t2");
    w.issue(&["move", "t2", "--to", "todo"]);
    assert_eq!(w.resume("t1"), ["--resume", first]);
    wait_for("the second note", || (w.said(first, NOTE).matches(NOTE).count() == 2).then_some(()));
    assert!(!w.said(&other[1], "Try t2").contains(NOTE));

    // Its conversation is gone: a new one, with the whole prompt.
    w.kill();
    std::fs::remove_file(w.transcript(first)).unwrap();
    let cold = w.resume("t1");
    assert_eq!(cold[0], "--session-id");
    assert_ne!(&cold[1], first);
    w.assert_event("t1", "status=unresumable reason=transcript-missing");
    let said = w.said(&cold[1], "Try t1");
    assert!(!said.contains(NOTE), "{said}");

    // Dispatched before Shelbi kept ids: the newest conversation, once. From
    // then on its id is known.
    w.kill();
    let ledger = w.m.root.join("hub/projects/demo/workspaces").join(w.workspace).join("agent-sessions.yaml");
    std::fs::remove_file(&ledger).unwrap();
    std::fs::remove_file(w.report()).unwrap();
    assert_eq!(w.resume("t1"), ["--continue"]);
    w.assert_event("t1", "status=unresumable reason=no-id");
    wait_for("the hook's report", || exists(&w.report()));
    w.kill();
    assert_eq!(w.resume("t1"), ["--resume", &cold[1]]);
}

#[test]
fn a_local_worker_comes_back_in_its_own_conversation() {
    a_worker_comes_back_in_its_own_conversation(&Worker::new("cl", "alice", "hub"));
}

#[test]
fn a_remote_worker_comes_back_in_its_own_conversation() {
    a_worker_comes_back_in_its_own_conversation(&Worker::new("cr", "charlie", "far"));
}

/// A Codex that isn't signed in: it answers the probes and exits when run.
const DEAD_CODEX: &str = "#!/bin/sh\n\
    case \" $* \" in *' --version '*|*' --help '*) echo 'codex 1.0.0'; exit 0 ;; esac\n\
    echo 'not signed in'; exit 1\n";

/// A switch without a handoff keeps the conversation when the runner stays the
/// same, and when a switch to another one has to be undone.
#[test]
fn a_switched_worker_keeps_the_conversation_its_runner_has() {
    let w = Worker::new("cs", "alice", "hub");
    shelbi_state::test_support::write_executable(w.m.root.join("bin/codex"), DEAD_CODEX);
    let config = w.m.root.join("hub/projects/demo.yaml");
    let codex = format!("agent_runners:\n  codex:\n    command: {}/bin/codex\n    flags: []\n", w.m.root.display());
    let text = std::fs::read_to_string(&config).unwrap().replacen("agent_runners:\n", &codex, 1);
    std::fs::write(&config, text).unwrap();
    // The switch is asked for from this process, of the test's own daemon. The
    // other tests here only pass their homes on.
    for var in ["SHELBI_ROOT", "SHELBI_HUB_SOCK", "SHELBI_CONTROL_SOCK", "SHELBI_HUB_ADDR"] {
        std::env::remove_var(var);
    }
    std::env::set_var("SHELBI_HOME", w.m.root.join("hub"));
    let switch = |runner, model: Option<&str>| {
        let job = SwitchJob {
            project: "demo".into(),
            session: SwitchSession::Workspace { workspace: "alice".into() },
            runner,
            model: model.map(str::to_string),
            scope: SwitchScope::Session,
            without_handoff: true,
        };
        run(&job, None, &mut |_| {})
    };
    let launches = || std::fs::read_to_string(w.home.join("launches")).unwrap();
    let told = |id: &str, times: usize| {
        wait_for("the restart note", || {
            let said = w.said(id, NOTE);
            (said.matches(NOTE).count() == times && said.matches("## No handoff").count() == times).then_some(said)
        })
    };

    let first = w.start("t1").remove(1);
    w.said(&first, "Try t1");
    let resumed = format!("--resume {first}");

    switch(RunnerKind::Claude, Some("sonnet")).unwrap();
    assert_eq!(launches().lines().skip(1).collect::<Vec<_>>(), [&resumed]);
    w.assert_event("t1", "status=resumed reason=switch");
    told(&first, 1);

    let error = switch(RunnerKind::Codex, None).unwrap_err();
    assert!(error.contains("alice is back on Claude Code"), "{error}");
    assert_eq!(launches().lines().skip(1).collect::<Vec<_>>(), [&resumed, &resumed]);
    w.assert_event("t1", "status=resumed reason=switch");
    let said = told(&first, 2);
    assert_eq!(said.matches("Try t1").count(), 1, "the task isn't said twice:\n{said}");
}

/// Said once in conversation `id`: the restart note, for `why`, and not the task
/// again.
fn assert_noted(w: &Worker, id: &str, why: &str) {
    let said = w.said(id, &format!("Shelbi restarted this session ({why})."));
    assert_eq!(said.matches("Try t1").count(), 1, "the task isn't said twice:\n{said}");
}

#[test]
fn a_crashed_worker_comes_back_by_itself_in_its_own_conversation() {
    let w = Worker::polled("cc", "alice", "hub", 1);
    let first = w.start("t1").remove(1);
    w.said(&first, "Try t1");
    let draft = w.m.root.join("work/.shelbi/wt/alice/draft.txt");
    std::fs::write(&draft, "half done").unwrap();

    w.seen_up();
    w.kill();
    assert_eq!(w.launched(2)[1], ["--resume", &first]);
    assert_noted(&w, &first, "a crash");
    w.assert_event("t1", "status=resumed reason=crash");
    wait_for("the restart line", || w.m.events().contains("supervision=restart reason=crash").then_some(()));

    // Claude has the file and won't open it: a new conversation in the same
    // relaunch, with the whole prompt, on the same worktree.
    w.seen_up();
    std::fs::write(w.home.join("refuses"), "").unwrap();
    w.kill();
    wait_for("the second restart line", || {
        (w.m.events().matches("supervision=restart reason=crash").count() == 2).then_some(())
    });
    let launches = w.launched(4);
    assert_eq!(launches[2], ["--resume", &first]);
    assert_eq!(launches[3][0], "--session-id");
    let second = &launches[3][1];
    assert_ne!(second, &first);
    w.assert_event("t1", "status=unresumable reason=refused");
    assert!(!w.said(second, "Try t1").contains(NOTE));
    assert_eq!(std::fs::read_to_string(&draft).unwrap(), "half done");

    // The new one is the task's from here on, and nothing else was relaunched.
    std::fs::remove_file(w.home.join("refuses")).unwrap();
    w.seen_up();
    assert_eq!(w.launches().len(), 4);
    assert!(!w.m.events().contains("supervision=gave-up"), "{}", w.m.events());

    // `--fresh`: a new conversation, though this one is fine.
    let fresh = w.launch(&["resume", "t1", "--fresh"]);
    assert_eq!(fresh[0], "--session-id");
    assert_ne!(&fresh[1], second);
    w.assert_event("t1", "status=fresh reason=manual");
    assert!(!w.said(&fresh[1], "Try t1").contains(NOTE));
    assert_eq!(std::fs::read_to_string(&draft).unwrap(), "half done");
}

#[test]
fn a_worker_comes_back_in_its_own_conversation_after_a_quit_and_after_a_reboot() {
    let mut w = Worker::polled("cq", "alice", "hub", 1);
    let first = w.start("t1").remove(1);
    w.said(&first, "Try t1");
    w.seen_up();

    // Quit and opened again, well within a minute of the launch.
    ok(&w.m.on_hub(&["-p", "demo", "-y", "quit"]).output().unwrap());
    let sessions = w.home.join("sessions");
    let running = || shelbi_client::list(&sessions).unwrap_or_default().iter().any(|s| s.alive);
    wait_for("the sessions to end", || (!running()).then_some(()));
    let reopen = |w: &mut Worker, landing: &str| {
        w.m.stop_daemon();
        std::fs::write(w.m.root.join("hub/projects/demo/state.json"), br#"{"open":true}"#).unwrap();
        w.m.start_daemon(landing);
    };
    reopen(&mut w, "l2.sock");
    assert_eq!(w.launched(2)[1], ["--resume", &first]);
    assert_noted(&w, &first, "a Shelbi quit and reopen");
    w.assert_event("t1", "status=resumed reason=quit");

    // The machine goes down with the daemon and the session on it. All of this
    // happened before it last started.
    w.seen_up();
    w.m.stop_daemon();
    w.kill();
    for session in shelbi_client::list(&sessions).unwrap() {
        let meta = session.dir.join("meta.json");
        let text = std::fs::read_to_string(&meta).unwrap();
        let launched = session.meta.launched_at.clone();
        std::fs::write(&meta, text.replace(&launched, &launched.replacen("20", "19", 1))).unwrap();
    }
    let log = w.m.root.join("hub/events.log");
    let before: String = w.m.events().lines().map(|l| format!("{}\n", l.replacen("20", "19", 1))).collect();
    std::fs::write(&log, before).unwrap();
    reopen(&mut w, "l3.sock");
    assert_eq!(w.launched(3)[2], ["--resume", &first]);
    assert_noted(&w, &first, "a reboot");
    w.assert_event("t1", "status=resumed reason=reboot");
}
