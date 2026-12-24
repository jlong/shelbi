//! A Codex worker that is relaunched comes back in its own thread
//! (`resume-codex-workers`), on this machine and on another: a real daemon and
//! real session processes over [`two_machines`], with a stand-in for Codex that
//! names and saves its threads the way Codex 0.180 does.

#![cfg(unix)]

mod two_machines;

use std::path::PathBuf;

use shelbi_state::{AgentSession, AgentSessions, IdSource};
use two_machines::worker::Worker;
use two_machines::{ok, wait_for};

/// Codex, as far as its threads go. Each launch without `resume` begins one, in a
/// rollout file under its home that every prompt is added to. `resume <id>` needs
/// the file to be there, and without `-C` it stops on a menu. The first line is
/// longer than a pipe holds, as the real one is. `$HOME/launches` gets the flags
/// of each launch. With `$HOME/refuses` there it knows no thread, and with
/// `$HOME/forgets` it saves none. The title isn't Codex's: it makes the poller
/// write a status, which says it has seen the worker ([`Worker::seen_up`]).
const CODEX: &str = r#"#!/usr/bin/perl
use strict; use Encode 'decode'; use JSON::PP; use Cwd 'realpath'; use POSIX 'strftime'; use Time::HiRes 'time'; $| = 1;
if (grep { $_ eq '--help' } @ARGV) { print "      --no-daemon  Run without the server\n"; exit }
if (grep { $_ eq '--version' } @ARGV) { print "codex-cli 0.180.0\n"; exit }
my $prompt = decode('UTF-8', pop @ARGV);
sub note { my ($file, $text) = @_; open(my $f, '>>', $file) or die "$file: $!"; print $f $text; close $f }
note("$ENV{HOME}/launches", "@ARGV\n");
my $now = time;
my $stamp = strftime('%Y-%m-%dT%H:%M:%S', gmtime $now) . sprintf('.%03dZ', ($now - int $now) * 1000);
my $kept = "$ENV{HOME}/.codex/sessions/" . strftime('%Y/%m/%d', localtime $now);
system('mkdir', '-p', $kept);
my ($id, $file);
sub row { note($file, encode_json({ timestamp => $stamp, type => $_[0], payload => $_[1] }) . "\n") unless -e "$ENV{HOME}/forgets" }
sub message { [{ type => 'text', text => $_[0] }] }
if ($ARGV[0] eq 'resume') {
  $id = $ARGV[1];
  ($file) = glob("$ENV{HOME}/.codex/sessions/*/*/*/rollout-*-$id.jsonl");
  if (!$file || -e "$ENV{HOME}/refuses") {
    print "ERROR: No saved session found with ID $id. Run `codex resume` without an ID to choose from existing sessions.\r\n";
    exit 1;
  }
  if ($ARGV[2] ne '-C') { print "Working directory\r\n1. Use session directory\r\n"; sleep 600 }
} else {
  my $ms = sprintf('%012x', $now * 1000);
  $id = substr($ms, 0, 8) . '-' . substr($ms, 8) . sprintf('-7000-8000-%012d', $$);
  $file = "$kept/rollout-" . strftime('%Y-%m-%dT%H-%M-%S', localtime $now) . "-$id.jsonl";
  row('session_meta', { id => $id, timestamp => $stamp, cwd => realpath('.'), source => 'cli',
    base_instructions => { text => 'You are Codex. ' x 8000 } });
  row('response_item', { type => 'message', role => 'user', content => message('<environment_context>') });
}
row('event_msg', { type => 'item_completed', item => { type => 'UserMessage', content => message($prompt) } });
system('stty raw -echo');
print "\e]2;shelbi:working\aWorking (esc to interrupt)\r\n";
1 while sysread(STDIN, my $in, 65536);
"#;

fn worker(tag: &str, workspace: &'static str, home: &str, secs: u32) -> Worker {
    Worker::new(tag, ("codex", CODEX), workspace, home, secs)
}

const NOTE: &str = "Your conversation is intact";

fn session(w: &Worker, task: &str) -> Option<AgentSession> {
    let text = std::fs::read_to_string(w.kept("agent-sessions.yaml")).ok()?;
    yaml_serde::from_str::<AgentSessions>(&text).unwrap().tasks.remove(task)
}

/// The id the hub finds for `task`'s thread, by itself.
fn captured(w: &Worker, task: &str) -> String {
    let session = wait_for("the thread's id", || session(w, task).filter(|s| s.id.is_some()));
    assert_eq!(session.id_source, IdSource::Captured);
    assert!(session.confirmed_at.is_some());
    session.id.unwrap()
}

fn rollouts(w: &Worker) -> Vec<PathBuf> {
    let mut dirs = vec![w.home.join(".codex/sessions")];
    let mut found = Vec::new();
    while let Some(dir) = dirs.pop() {
        for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            if entry.path().is_dir() { dirs.push(entry.path()) } else { found.push(entry.path()) }
        }
    }
    found
}

/// What was said in thread `id`, once it has `words` in it.
fn said(w: &Worker, id: &str, words: &str) -> String {
    wait_for(&format!("{words:?} in {id}"), || {
        let file = rollouts(w).into_iter().find(|f| f.to_string_lossy().contains(id))?;
        std::fs::read_to_string(file).ok().filter(|t| t.contains(words))
    })
}

/// A thread in the worker's worktree that isn't the worker's own, saved now.
fn save_another(w: &Worker, id: &str, prompt: &str) {
    let now = chrono::Utc::now().to_rfc3339();
    let cwd = std::fs::canonicalize(w.worktree()).unwrap();
    let rows = [
        serde_json::json!({"type": "session_meta", "payload": {"id": id, "timestamp": now, "cwd": cwd, "source": "cli"}}),
        serde_json::json!({"type": "event_msg", "payload": {"type": "user_message", "message": prompt}}),
    ];
    let dir = w.home.join(".codex/sessions/2026/12/24");
    std::fs::create_dir_all(&dir).unwrap();
    let text: String = rows.iter().map(|r| format!("{r}\n")).collect();
    std::fs::write(dir.join(format!("rollout-2026-12-24T09-00-00-{id}.jsonl")), text).unwrap();
}

/// The flags that bring `id` back.
fn resuming(w: &Worker, id: &str) -> Vec<String> {
    let worktree = w.worktree().to_string_lossy().into_owned();
    ["resume", id, "-C", &worktree, "--no-daemon"].map(str::to_string).to_vec()
}

const USERS: &str = "01a2a646-4dda-7eb3-9bd5-000000000001";
const AFTER_NEW: &str = "01a2a646-4dda-7eb3-9bd5-000000000002";

fn a_worker_comes_back_in_its_own_thread(w: &Worker) {
    assert_eq!(w.start("t1"), ["--no-daemon"]);
    w.assert_event("t1", "status=fresh reason=dispatch");
    // The user's own `codex` in the worktree.
    save_another(w, USERS, "what does this repo do?");
    let first = captured(w, "t1");
    assert_ne!(first, USERS);
    said(w, &first, "Try t1");

    w.kill();
    assert_eq!(w.resume("t1"), resuming(w, &first));
    w.assert_event("t1", "status=resumed reason=manual");
    let told = said(w, &first, NOTE);
    assert_eq!(told.matches("Try t1").count(), 1, "the task isn't said twice:\n{told}");

    // A `/new`: any `shelbi` command the agent runs says which thread it's in.
    // That one never had the task.
    save_another(w, AFTER_NEW, "start over");
    let home = if w.workspace == "alice" { "hub" } else { "far" };
    ok(&w
        .m
        .shelbi(home, &["session", "ls"])
        .current_dir(w.worktree())
        .envs([("PROJECT", "demo"), ("SHELBI_PROJECT", "demo"), ("SHELBI_WORKSPACE", w.workspace), ("TASK_ID", "t1")])
        .env("CODEX_THREAD_ID", AFTER_NEW)
        .output()
        .unwrap());
    w.kill();
    assert_eq!(w.resume("t1"), resuming(w, AFTER_NEW));
    said(w, AFTER_NEW, "Try t1");
    assert_eq!(session(w, "t1").unwrap().id.as_deref(), Some(AFTER_NEW));

    // Its thread is gone: a new one, with the whole prompt, which is found too.
    w.kill();
    let gone = rollouts(w).into_iter().find(|f| f.to_string_lossy().contains(AFTER_NEW)).unwrap();
    std::fs::remove_file(gone).unwrap();
    assert_eq!(w.resume("t1"), ["--no-daemon"]);
    w.assert_event("t1", "status=unresumable reason=transcript-missing");
    let second = captured(w, "t1");
    assert!(second != first && second != USERS);
    assert!(!said(w, &second, "Try t1").contains(NOTE));
}

#[test]
fn a_local_worker_comes_back_in_its_own_thread() {
    let w = worker("xl", "alice", "hub", 1);
    assert_eq!(w.start("t1"), ["--no-daemon"]);
    save_another(&w, USERS, "what does this repo do?");
    let first = captured(&w, "t1");
    assert_ne!(first, USERS);
    said(&w, &first, "Try t1");
    let draft = w.worktree().join("draft.txt");
    std::fs::write(&draft, "half done").unwrap();

    // Crashed: the hub brings it back by itself.
    w.seen_up();
    w.kill();
    assert_eq!(w.launched(2)[1], resuming(&w, &first));
    let told = said(&w, &first, "Shelbi restarted this session (a crash).");
    assert_eq!(told.matches("Try t1").count(), 1, "the task isn't said twice:\n{told}");
    w.assert_event("t1", "status=resumed reason=crash");

    // Codex has the file and won't open it: a new thread in the same relaunch.
    w.seen_up();
    std::fs::write(w.home.join("refuses"), "").unwrap();
    w.kill();
    let launches = wait_for("the second try", || Some(w.launches()).filter(|l| l.len() >= 4));
    assert_eq!(launches[2..], [resuming(&w, &first), vec!["--no-daemon".to_string()]]);
    w.assert_event("t1", "status=unresumable reason=refused");
    let second = captured(&w, "t1");
    assert_ne!(second, first);
    assert!(!said(&w, &second, "Try t1").contains(NOTE));
    assert_eq!(std::fs::read_to_string(&draft).unwrap(), "half done");
}

#[test]
fn a_remote_worker_comes_back_in_its_own_thread() {
    a_worker_comes_back_in_its_own_thread(&worker("xr", "charlie", "far", 1));
}

/// Shelbi never learns the thread: the worker starts over, as it did before.
#[test]
fn a_thread_that_was_never_found_means_a_new_one() {
    let w = worker("xn", "alice", "hub", 3600);
    std::fs::write(w.home.join("forgets"), "").unwrap();
    w.start("t1");
    save_another(&w, USERS, "what does this repo do?");
    w.kill();
    assert_eq!(w.resume("t1"), ["--no-daemon"]);
    w.assert_event("t1", "status=unresumable reason=no-id");
    let session = session(&w, "t1").unwrap();
    assert_eq!((session.id, session.id_source, session.generation), (None, IdSource::None, 1));
    let prompt = std::fs::read_to_string(w.worktree().join(".shelbi/startup-prompt.md")).unwrap();
    assert!(prompt.contains("**Resumed.**") && prompt.contains("Try t1") && !prompt.contains(NOTE), "{prompt}");
}
