//! A Claude orchestrator comes back in its own conversation
//! (`resume-orchestrator`): after a crash, a quit and a `shelbi reload`, with a
//! real daemon and real session processes over [`two_machines`], and a stand-in
//! for Claude that keeps its conversations the way Claude Code does.

#![cfg(unix)]

mod two_machines;

use std::path::PathBuf;

use shelbi_core::Host;
use shelbi_orchestrator::session_backend::{backend, SessionBackend, SessionTarget};
use two_machines::{ok, wait_for, Machines};

/// Claude Code, as far as an orchestrator's conversations go. Each is a file in
/// its home that it adds every prompt to, beside the instructions it was started
/// with: a resume follows those, whatever file it is given, unless it is told
/// `--system-prompt-snapshot off`. `/clear` moves to a new one, and the SessionStart
/// hook of the plugins it was given hears which. Asked for a handoff, it writes
/// one. `$HOME/launches` gets how each launch went, `$HOME/follows` whose
/// instructions the last one follows.
const CLAUDE: &str = r#"#!/usr/bin/perl
use strict; $| = 1;
if (grep { /^--(version|help)$/ } @ARGV) { print "2.1.358 (Claude Code)\n"; exit }
my ($how, $id, $prompt, $file, $snapshot, @plugins) = ('', '', '', '', 'on');
my @args = @ARGV;
while (defined(my $arg = shift @args)) {
  if ($arg =~ /^--(session-id|resume)$/) { ($how, $id) = ($1, shift @args) }
  elsif ($arg eq '--append-system-prompt-file') { $file = shift @args }
  elsif ($arg eq '--system-prompt-snapshot') { $snapshot = shift @args }
  elsif ($arg eq '--plugin-dir') { push @plugins, shift @args }
  elsif ($arg =~ /^--/) { shift @args }
  else { $prompt = $arg }
}
sub note { my ($file, $text) = @_; open(my $f, '>>', $file) or die "$file: $!"; print $f $text; close $f }
sub text { my ($file) = @_; local $/; open(my $f, '<', $file) or return ''; my $t = <$f>; close $f; $t }
my $kept = "$ENV{HOME}/.claude/projects/-work";
system('mkdir', '-p', $kept);
note("$ENV{HOME}/launches", "$how $id $snapshot\n");
if ($how eq 'resume' && !-e "$kept/$id.jsonl") { print "No conversation found with session ID: $id\n"; exit 1 }
note("$kept/$id.system", text($file)) unless -e "$kept/$id.system";
unlink "$ENV{HOME}/follows";
note("$ENV{HOME}/follows", $snapshot eq 'off' ? text($file) : text("$kept/$id.system"));
sub started {
  for my $plugin (@plugins) {
    my ($hook) = text("$plugin/hooks/hooks.json") =~ /"command": "(shelbi orchestrator hook conversation[^"]*)"/ or next;
    open(my $h, '|-', "$hook >/dev/null 2>&1") or die;
    print $h qq({"session_id":"$id","source":"$_[0]"}); close $h;
  }
}
started($how eq 'session-id' ? 'startup' : 'resume');
my ($in, $box) = ('', '');
sub draw {
  my $rule = "\xe2\x94\x80" x 60;
  my $shown = $box; $shown =~ s/\n/\r\n  /g;
  print "\e[2J\e[H\e[?2004h\r\n$rule\r\n\xe2\x9d\xaf $shown\r\n$rule\r\n  ? for shortcuts";
}
sub submit {
  my ($text) = @_;
  if ($text =~ m{^/clear}) {
    $id = sprintf('c1ea4ed0-0000-4000-8000-%012d', $$); note("$kept/$id.jsonl", ''); started('clear'); return;
  }
  note("$kept/$id.jsonl", "$text\n");
  if ($text =~ /shelbi handoff request/) { note('handoff.md.new', "watching t9\n"); rename 'handoff.md.new', 'handoff.md' }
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

const RESTARTED: &str = "Shelbi restarted you";
const HANDOFF: &str = "watching t9";

struct Orchestrator {
    m: Machines,
    home: PathBuf,
}

/// How a launch went: `resume` or `session-id`, the id, and the snapshot flag.
type Launch = (String, String, String);

impl Orchestrator {
    fn launches(&self) -> Vec<Launch> {
        let text = std::fs::read_to_string(self.home.join("launches")).unwrap_or_default();
        text.lines()
            .map(|line| {
                let mut words = line.split(' ').map(str::to_string);
                (words.next().unwrap(), words.next().unwrap(), words.next().unwrap())
            })
            .collect()
    }

    /// The one launch that follows the `before` there were.
    #[track_caller]
    fn launched(&self, before: usize) -> Launch {
        let now = wait_for("the orchestrator's launch", || Some(self.launches()).filter(|l| l.len() > before));
        assert_eq!(now.len(), before + 1, "{now:?}\n{}", self.m.events());
        now.last().unwrap().clone()
    }

    fn orchestrate(&self) {
        ok(&self.m.on_hub(&["-p", "demo", "orchestrate"]).output().unwrap());
    }

    fn transcript(&self, id: &str) -> PathBuf {
        self.home.join(".claude/projects/-work").join(format!("{id}.jsonl"))
    }

    /// What was said in conversation `id`, once it has `words` in it `times`.
    fn said(&self, id: &str, words: &str, times: usize) -> String {
        wait_for(&format!("{words:?} {times} times in {id}"), || {
            std::fs::read_to_string(self.transcript(id)).ok().filter(|t| t.matches(words).count() == times)
        })
    }

    fn recorded(&self) -> String {
        shelbi_state::load_orchestrator_session("demo").unwrap().unwrap().id.unwrap()
    }

    /// The last `session` line, from `status=` on, once there are `count`.
    fn event(&self, count: usize) -> String {
        let of_orchestrator = " session project=demo workspace=orchestrator runner=claude ";
        wait_for(&format!("session line {count}"), || {
            let events = self.m.events();
            let lines: Vec<_> = events.lines().filter_map(|l| l.split_once(of_orchestrator)).collect();
            (lines.len() == count).then(|| lines[count - 1].1.to_string())
        })
    }

    /// Kill the orchestrator's session process outright, once the supervisor has
    /// seen it up: it never brings back one that it didn't. It clears a status
    /// left on the sidebar when it has.
    fn kill(&self) {
        shelbi_state::write_orchestrator_supervision_status("demo", "waiting to be seen").unwrap();
        wait_for("the supervisor to see the orchestrator", || {
            shelbi_state::read_orchestrator_supervision_status("demo").is_none().then_some(())
        });
        let sessions = self.home.join("sessions");
        let pid = wait_for("a running orchestrator", || {
            shelbi_client::list(&sessions)
                .unwrap_or_default()
                .into_iter()
                .find(|s| s.alive && s.meta.pid > 1 && s.meta.name == "demo/orch")
        })
        .meta
        .pid;
        unsafe { libc::kill(pid as libc::pid_t, libc::SIGKILL) };
    }
}

impl Drop for Orchestrator {
    fn drop(&mut self) {
        // The daemon a reload or a reopen started isn't this process's child.
        let _ = self.m.on_hub(&["quit", "--all"]).output();
    }
}

#[test]
fn a_claude_orchestrator_comes_back_in_its_own_conversation() {
    let mut m = Machines::new("co", false);
    shelbi_state::test_support::write_executable(m.root.join("bin/login-shell"), LOGIN_SHELL);
    m.dispatchable("claude", CLAUDE, "workspace_poll_interval_secs: 1\nworkspaces:\n  - { name: charlie, machine: box }\n");
    let home = m.root.join("hub");
    // This process reads the record, types into the session and asks for the
    // restart itself, all in the test's own home.
    for var in ["SHELBI_ROOT", "SHELBI_HUB_SOCK", "SHELBI_CONTROL_SOCK", "SHELBI_HUB_ADDR"] {
        std::env::remove_var(var);
    }
    std::env::set_var("SHELBI_HOME", &home);
    std::env::set_var("HOME", &home);
    std::env::set_var("SHELL", m.root.join("bin/login-shell"));
    m.start_daemon("l1.sock");
    let o = Orchestrator { m, home };

    // The first launch names its conversation.
    o.orchestrate();
    let (how, first, _) = o.launched(0);
    assert_eq!((how.as_str(), o.recorded()), ("session-id", first.clone()));
    assert_eq!(o.event(1), "status=fresh reason=start");
    wait_for("the hook's confirmation", || {
        shelbi_state::load_orchestrator_session("demo").unwrap()?.confirmed_at
    });

    // Its session process dies: the supervisor brings it back.
    o.kill();
    assert_eq!(o.launched(1), ("resume".into(), first.clone(), "on".into()));
    assert_eq!(o.event(2), "status=resumed reason=crash");
    wait_for("the supervisor's line", || o.m.events().contains("supervision=restart target=orchestrator reason=crash").then_some(()));
    let said = o.said(&first, RESTARTED, 1);
    assert!(said.contains("event"), "it is told how events reach it:\n{said}");

    // `/clear` moves it to another conversation, which is the one to come back to.
    let target = SessionTarget::session("shelbi-demo");
    backend().send_line(&Host::Local, &target, "/clear").unwrap();
    let cleared = wait_for("the cleared conversation", || Some(o.recorded()).filter(|id| *id != first));

    // Quit and reopened: the handoff arrives once, in that conversation.
    ok(&o.m.on_hub(&["quit", "--all"]).output().unwrap());
    o.orchestrate();
    assert_eq!(o.launched(2), ("resume".into(), cleared.clone(), "on".into()));
    assert_eq!(o.event(3), "status=resumed reason=reopen");
    o.said(&cleared, HANDOFF, 1);
    o.said(&cleared, RESTARTED, 1);
    assert!(!o.home.join("projects/demo/handoff.md").exists());

    // New instructions, then a reload: the same conversation follows them.
    let instructions = o.home.join("projects/demo/agents/orchestrator/instructions.md");
    std::fs::write(&instructions, "Follow the new text.\n").unwrap();
    ok(&o.m.on_hub(&["-p", "demo", "reload"]).output().unwrap());
    assert_eq!(o.launched(3), ("resume".into(), cleared.clone(), "off".into()));
    let follows = std::fs::read_to_string(o.home.join("follows")).unwrap();
    assert!(follows.contains("Follow the new text."), "{follows}");
    assert!(!follows.contains(HANDOFF), "the handoff is said, not made an instruction:\n{follows}");
    o.said(&cleared, HANDOFF, 2);

    // Settings ▸ Restart orchestrator starts over, with the handoff.
    shelbi_app::settings::orchestrator::restart("demo", None).unwrap();
    let (how, over, snapshot) = o.launched(4);
    assert_eq!((how.as_str(), snapshot.as_str()), ("session-id", "on"));
    assert!(over != first && over != cleared);
    assert_eq!(o.event(5), "status=fresh reason=start");
    assert!(!o.said(&over, HANDOFF, 1).contains(RESTARTED));

    // Claude has deleted the conversation: a new one.
    std::fs::remove_file(o.transcript(&over)).unwrap();
    o.kill();
    let (how, last, _) = o.launched(5);
    assert_eq!(how, "session-id");
    assert_ne!(last, over);
    assert_eq!(o.event(6), "status=unresumable reason=transcript-missing");
}
