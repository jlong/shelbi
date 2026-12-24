//! A worker switched to another provider goes on from its predecessor's saved
//! conversation (`switch-reads-history`), on this machine and on another: a real
//! daemon and real session processes over [`two_machines`], with stand-ins for
//! Claude and Codex that save their conversations the way those do.

#![cfg(unix)]

mod two_machines;

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Mutex, MutexGuard};

use shelbi_app::orchestrator_switch::{ask, run, SessionCheck, SwitchAsk, SwitchJob, SwitchReply, SwitchRequest};
use shelbi_core::RunnerKind;
use shelbi_proto::control::{SwitchPhase, SwitchScope, SwitchSession};
use shelbi_state::test_support::write_executable;
use two_machines::worker::Worker;
use two_machines::{ok, wait_for};

/// The client half runs in this process, on the process-wide `SHELBI_HOME`.
static SERIAL: Mutex<()> = Mutex::new(());

/// What both stand-ins share. Each launch puts its flags in `$HOME/launches`, and
/// each stays in the middle of a turn.
const SHARED: &str = r#"#!/usr/bin/perl
use strict; use Encode 'decode'; use JSON::PP; use Cwd 'realpath'; use POSIX 'strftime'; use Time::HiRes 'time'; $| = 1;
if (grep { $_ eq '--help' } @ARGV) { print "      --no-daemon  Run without the server\n"; exit }
my $prompt = decode('UTF-8', $ARGV[-1]);
my ($now, $file) = (time);
my $stamp = strftime('%Y-%m-%dT%H:%M:%S', gmtime $now) . sprintf('.%03dZ', ($now - int $now) * 1000);
sub note { my ($file, $text) = @_; open(my $f, '>>', $file) or die "$file: $!"; print $f $text; close $f }
sub row { note($file, encode_json({ timestamp => $stamp, @_ }) . "\n") }
sub stay {
  system('stty raw -echo');
  print "\e]2;shelbi:working\aWorking (esc to interrupt)\r\n";
  1 while sysread(STDIN, my $in, 65536);
}
"#;

const CLAUDE: &str = r#"
if (grep { $_ eq '--version' } @ARGV) { print "2.1.358 (Claude Code)\n"; exit }
my ($how, $id) = map { $ARGV[$_] =~ /^--(session-id|resume)$/ ? ($1, $ARGV[$_ + 1]) : () } 0 .. $#ARGV;
note("$ENV{HOME}/launches", "--$how $id\n");
my $cwd = realpath('.'); (my $folder = $cwd) =~ s/[^A-Za-z0-9]/-/g;
my $kept = "$ENV{HOME}/.claude/projects/$folder";
system('mkdir', '-p', $kept);
$file = "$kept/$id.jsonl";
if ($how eq 'resume' && !-e $file) { print "No conversation found with session ID: $id\n"; exit 1 }
sub user { row(type => 'user', cwd => $cwd, message => { role => 'user', content => $_[0] }) }
sub agent { row(type => 'assistant', message => { role => 'assistant', content => [$_[0]] }) }
if ($how eq 'session-id') {
  user($prompt);
  agent({ type => 'text', text => 'Which color?' });
  user('Paint the door red, and ask me before you merge.');
  agent({ type => 'tool_use', id => 't1', name => 'Bash', input => { command => 'paint' } });
  user([{ type => 'tool_result', tool_use_id => 't1', content => 'WHAT-THE-TOOL-SAID' }]);
  note('half-done.txt', "half\n");
  stay();
  exit;
}
# Shelbi types the prompt of one that comes back.
my ($in, $box) = ('', '');
my $rule = "\xe2\x94\x80" x 60;
sub draw { print "\e[2J\e[H\e]2;shelbi:$_[0]\a\e[?2004h$_[1]\r\n$rule\r\n\xe2\x9d\xaf ", $box =~ s/\n/\r\n  /gr, "\r\n$rule\r\n  ? for shortcuts" }
system('stty raw -echo');
draw('idle', '');
while (sysread(STDIN, $in, 65536, length $in)) {
  if ($in =~ s/^.*?\e\[200~(.*?)\e\[201~//s) { $box = $1; draw('idle', '') }
  if (length $box && $in =~ s/^.*\r//s) { user(decode('UTF-8', $box)); $box = ''; draw('working', 'Working (esc to interrupt)') }
}
"#;

const CODEX: &str = r#"
if (grep { $_ eq '--version' } @ARGV) { print "codex-cli 0.180.0\n"; exit }
pop @ARGV;
note("$ENV{HOME}/launches", "codex @ARGV\n");
if (-e "$ENV{HOME}/signed-out") { print "not signed in\n"; exit 1 }
my $kept = "$ENV{HOME}/.codex/sessions/" . strftime('%Y/%m/%d', localtime $now);
system('mkdir', '-p', $kept);
my $ms = sprintf('%012x', $now * 1000);
my $id = substr($ms, 0, 8) . '-' . substr($ms, 8) . sprintf('-7000-8000-%012d', $$);
$file = "$kept/rollout-" . strftime('%Y-%m-%dT%H-%M-%S', localtime $now) . "-$id.jsonl";
row(type => 'session_meta', payload => { id => $id, timestamp => $stamp, cwd => realpath('.'), source => 'cli' });
row(type => 'event_msg', payload => { type => 'user_message', message => $prompt });
row(type => 'response_item', payload => { type => 'message', role => 'assistant',
  content => [{ type => 'output_text', text => 'Now the hinges.' }] });
stay();
"#;

const TAKING_OVER: &str = "## You are taking over from another session";

struct Switched {
    w: Worker,
    session: SwitchSession,
    _serial: MutexGuard<'static, ()>,
}

impl Switched {
    fn new(tag: &str, workspace: &'static str, home: &str) -> Self {
        let serial = SERIAL.lock().unwrap_or_else(|p| p.into_inner());
        let w = Worker::new(tag, ("claude", &format!("{SHARED}{CLAUDE}")), workspace, home, 3600);
        write_executable(w.m.root.join("bin/codex"), format!("{SHARED}{CODEX}"));
        let config = w.m.root.join("hub/projects/demo.yaml");
        let codex = format!("agent_runners:\n  codex:\n    command: {}/bin/codex\n    flags: []\n", w.m.root.display());
        let text = std::fs::read_to_string(&config).unwrap().replacen("agent_runners:\n", &codex, 1);
        std::fs::write(&config, text).unwrap();
        for var in ["SHELBI_ROOT", "SHELBI_HUB_SOCK", "SHELBI_CONTROL_SOCK", "SHELBI_HUB_ADDR"] {
            std::env::remove_var(var);
        }
        std::env::set_var("SHELBI_HOME", w.m.root.join("hub"));
        Self { w, session: SwitchSession::Workspace { workspace: workspace.into() }, _serial: serial }
    }

    /// Ask the daemon, as the dialog does.
    fn check(&self) -> SessionCheck {
        let request = SwitchRequest::Check { session: self.session.clone() };
        match ask(&SwitchAsk { project: "demo".into(), request }, None) {
            SwitchReply::Checked(check) => check,
            other => panic!("{other:?}"),
        }
    }

    /// Switch as the dialog does, and the phases it went through.
    fn to(&self, runner: RunnerKind) -> Result<Vec<String>, String> {
        let job = SwitchJob {
            project: "demo".into(),
            session: self.session.clone(),
            runner,
            model: None,
            scope: SwitchScope::Session,
            without_handoff: false,
        };
        let mut phases = Vec::new();
        run(&job, None, &mut |line| phases.push(line.to_string())).map(|_| phases)
    }

    fn file(&self) -> PathBuf {
        self.w.worktree().join(".shelbi/previous-session.md")
    }

    /// Without `.claude/`, the harness's settings, which some people's git
    /// ignores and others' doesn't.
    fn git_status(&self) -> String {
        let args = ["status", "--porcelain", "--", ".", ":!.claude"];
        ok(&Command::new("git").args(args).current_dir(self.w.worktree()).output().unwrap())
    }

    /// Everything the harnesses on the worker's machine have saved.
    fn said(&self) -> String {
        fn read(dir: &Path, all: &mut String) {
            for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
                match entry.path() {
                    path if path.is_dir() => read(&path, all),
                    path => all.push_str(&std::fs::read_to_string(path).unwrap_or_default()),
                }
            }
        }
        let mut all = String::new();
        for home in [".claude", ".codex"] {
            read(&self.w.home.join(home), &mut all);
        }
        all
    }

    fn told(&self, words: &str, times: usize) -> String {
        wait_for(&format!("{words:?} {times} times"), || Some(self.said()).filter(|s| s.matches(words).count() == times))
    }
}

fn a_switched_worker_reads_what_the_one_before_it_did(tag: &str, workspace: &'static str, home: &str) {
    let mut s = Switched::new(tag, workspace, home);
    let first = s.w.start("t1").remove(1);
    s.told("WHAT-THE-TOOL-SAID", 1);
    wait_for("the change", || s.git_status().contains("half-done.txt").then_some(()));
    assert!(s.check().conversation_readable);

    // Mid-turn, and not waited for.
    let through = [SwitchPhase::Reading, SwitchPhase::Saving, SwitchPhase::Starting].map(|p| p.token());
    assert_eq!(s.to(RunnerKind::Codex).unwrap(), through);
    s.w.launched(2);
    let told = s.told(TAKING_OVER, 1);
    let path = s.file();
    for words in ["running on Claude Code", "`git status`", "don't act on them again", &format!("`{}`", path.display())] {
        assert!(told.contains(words), "{words}: {told}");
    }
    assert!(!told.contains("## No handoff"), "{told}");
    let file = std::fs::read_to_string(&path).unwrap();
    for words in ["Which color?", "Paint the door red, and ask me before you merge.", "Bash", &first] {
        assert!(file.contains(words), "{words}: {file}");
    }
    assert!(!file.contains("WHAT-THE-TOOL-SAID") && !file.contains("Try t1"), "{file}");
    assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
    assert_eq!(s.git_status(), "?? half-done.txt\n", "its change is there, and the file isn't git's business");
    let events = s.w.m.events();
    let switched = events.lines().rfind(|l| l.contains("agent-switch")).unwrap();
    assert!(switched.contains("result=ok") && switched.contains("detail=conversation"), "{events}");
    assert!(!events.contains("detail=mid-turn"), "{events}");

    // Back to Claude, which gets a session of its own and both conversations.
    s.told("Now the hinges.", 1);
    assert_eq!(s.to(RunnerKind::Claude).unwrap(), through);
    let [flag, second] = &s.w.launched(3)[2][..] else { panic!("{:?}", s.w.launches()) };
    assert!(flag == "--session-id" && *second != first, "{second}");
    s.told(TAKING_OVER, 2);
    s.told("running on Codex", 1);
    let file = std::fs::read_to_string(&path).unwrap();
    let (claude, codex) = (file.find("Paint the door red").unwrap(), file.find("Now the hinges.").unwrap());
    assert!(claude < codex, "the newest last: {file}");

    // Codex won't start. Claude is put back in the conversation it had, which it
    // needs no copy of.
    std::fs::write(s.w.home.join("signed-out"), "").unwrap();
    let error = s.to(RunnerKind::Codex).unwrap_err();
    assert!(error.contains(&format!("{workspace} is back on Claude Code")), "{error}");
    s.told("Your conversation is intact", 1);
    assert_eq!(s.w.launches().last().unwrap(), &["--resume", second]);
    assert_eq!(s.said().matches(TAKING_OVER).count(), 2);
    assert_eq!(s.git_status(), "?? half-done.txt\n");

    // The issue is finished.
    assert!(path.exists());
    s.w.issue(&["move", "t1", "--to", "done"]);
    s.w.m.stop_daemon();
    s.w.m.start_daemon("l2.sock");
    wait_for("the file to go", || (!path.exists()).then_some(()));
    wait_for("its record to go", || (!s.w.kept("saved-conversation.json").exists()).then_some(()));
}

#[test]
fn a_local_worker_reads_what_the_one_before_it_did() {
    a_switched_worker_reads_what_the_one_before_it_did("hl", "alice", "hub");
}

#[test]
fn a_remote_worker_reads_what_the_one_before_it_did() {
    a_switched_worker_reads_what_the_one_before_it_did("hr", "charlie", "far");
}
