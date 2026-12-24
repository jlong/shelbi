//! A Grok worker that is relaunched comes back in its own conversation
//! (`resume-show-session`), on this machine and on another, and `shelbi issue
//! show` and `shelbi status` say which one that is: a real daemon and real
//! session processes over [`two_machines`], with a stand-in for Grok.

#![cfg(unix)]

mod two_machines;

use std::path::PathBuf;

use two_machines::worker::Worker;
use two_machines::ok;

/// Grok Build, as far as its conversations go. Each is a folder in its home that
/// it adds every prompt to. `--session-id` starts one. `--resume` without it
/// opens a picker and waits, as Grok does. `$HOME/launches` gets the flags of
/// each launch, `$HOME/args` every argument of the last one.
const GROK: &str = r#"#!/bin/sh
case "$1" in --version|--help) echo 'grok 2.0.25'; exit 0 ;; esac
printf '%s\n' "$@" > "$HOME/args"
how= id= prompt=
while [ $# -gt 0 ]; do
  case "$1" in
    --session-id|--resume) how=$1 id=$2; shift 2 ;;
    --continue) how=$1; shift ;;
    --*) shift 2 ;;
    *) prompt=$1; shift ;;
  esac
done
kept="$HOME/.grok/agent-host/sessions/$id"
[ "$how" = --session-id ] && mkdir -p "$kept"
if [ -d "$kept" ]; then printf '%s\n' "$prompt" >> "$kept/session.sqlite"; elif [ "$how" = --resume ]; then echo "No session found with ID: $id"; how=picker; fi
echo "$how $id" >> "$HOME/launches"
exec cat
"#;

/// The poller relaunches a worker that died. A poll an hour leaves that to the
/// test.
fn worker(tag: &str, workspace: &'static str, home: &str) -> Worker {
    Worker::new(tag, ("grok", GROK), workspace, home, 3600)
}

fn shelbi(w: &Worker, args: &[&str]) -> String {
    ok(&w.m.on_hub(&["-p", "demo"]).args(args).output().unwrap())
}

/// The flag that picked a launch's conversation, and its id.
fn picked(flags: Vec<String>) -> (String, String) {
    <[String; 2]>::try_from(flags).expect("a flag and an id").into()
}

fn kept(w: &Worker, id: &str) -> PathBuf {
    w.home.join(".grok/agent-host/sessions").join(id)
}

fn said(w: &Worker, id: &str) -> String {
    std::fs::read_to_string(kept(w, id).join("session.sqlite")).unwrap()
}

fn assert_shows(w: &Worker, id: &str) {
    let session = format!("Grok {id} · resumes on relaunch\n");
    let shown = shelbi(w, &["issue", "show", "t1"]);
    assert!(shown.contains(&format!("→ session: {session}")), "{shown}");
    for status in [&["status"][..], &["status", "--full"]] {
        let status = shelbi(w, status);
        assert!(status.contains(&format!("  {}: t1, {session}", w.workspace)), "{status}");
    }
}

const NOTE: &str = "Your conversation is intact";

fn a_worker_comes_back_in_its_own_conversation(w: &Worker) {
    let (how, first) = picked(w.start("t1"));
    assert_eq!(how, "--session-id");
    w.assert_event("t1", "status=fresh reason=dispatch");
    assert_shows(w, &first);

    // Another issue on the slot, whose conversation is now the newest.
    shelbi(w, &["issue", "move", "t1", "--to", "todo"]);
    assert!(!shelbi(w, &["issue", "show", "t1"]).contains("session:"), "no slot holds it");
    let (_, other) = picked(w.start("t2"));
    assert_ne!(other, first);
    shelbi(w, &["issue", "move", "t2", "--to", "todo"]);

    assert_eq!(picked(w.resume("t1")), ("--resume".into(), first.clone()));
    w.assert_event("t1", "status=resumed reason=manual");
    assert_shows(w, &first);
    let told = said(w, &first);
    assert_eq!((told.matches(NOTE).count(), told.matches("Try t1").count()), (1, 1), "told once, and only that:\n{told}");
    assert!(!said(w, &other).contains(NOTE));

    // Its conversation is gone. Grok isn't asked for it, so no picker opens.
    std::fs::remove_dir_all(kept(w, &first)).unwrap();
    let (how, second) = picked(w.resume("t1"));
    assert_eq!(how, "--session-id");
    assert_ne!(second, first);
    w.assert_event("t1", "status=unresumable reason=transcript-missing");
    assert!(said(w, &second).contains("Try t1") && !said(w, &second).contains(NOTE));
    assert_shows(w, &second);
}

#[test]
fn a_local_grok_worker_comes_back_in_its_own_conversation() {
    a_worker_comes_back_in_its_own_conversation(&worker("gl", "alice", "hub"));
}

#[test]
fn a_remote_grok_worker_comes_back_in_its_own_conversation() {
    a_worker_comes_back_in_its_own_conversation(&worker("gr", "charlie", "far"));
}

/// Only a Claude orchestrator comes back in its conversation. Grok's gets none of
/// the flags for that, and its handoff in the instructions.
#[test]
fn a_grok_orchestrator_starts_a_new_conversation_with_its_handoff_in_the_instructions() {
    let w = worker("go", "alice", "hub");
    let project = w.home.join("projects/demo");
    std::fs::write(project.join("handoff.md"), "watching t9\n").unwrap();
    // Left by an orchestrator that ran on Claude.
    let record = project.join("orchestrator-session.json");
    let claude = r#"{"runner":"claude","id":"0b9f6a52-0000-4000-8000-000000000000","id_source":"minted"}"#;
    std::fs::write(&record, claude).unwrap();

    shelbi(&w, &["orchestrate"]);
    assert_eq!(w.launched(1), [Vec::<String>::new()], "one launch, which names no conversation");
    let args = std::fs::read_to_string(w.home.join("args")).unwrap();
    for flag in ["--session-id", "--resume", "--continue", "--system-prompt-snapshot"] {
        assert!(!args.lines().any(|arg| arg == flag), "{flag} in:\n{args}");
    }
    // Its launch reads the instructions into the prompt, so it is told once.
    assert_eq!(args.matches("watching t9").count(), 1, "{args}");
    let instructions = std::fs::read_to_string(project.join(".claude/agent-instructions.md")).unwrap();
    assert_eq!(instructions.matches("watching t9").count(), 1, "{instructions}");
    assert!(!record.exists(), "a Grok orchestrator has no recorded conversation");
    assert!(!w.m.events().contains(" workspace=orchestrator runner="), "{}", w.m.events());
}
