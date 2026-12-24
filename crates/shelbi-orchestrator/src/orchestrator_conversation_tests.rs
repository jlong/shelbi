use super::*;
use std::cell::{Cell, RefCell};
use std::path::PathBuf;

const NOW: Duration = Duration::from_millis(400);
const TICK: Duration = Duration::from_millis(1);

struct Rig {
    _home: crate::test_lock::IsolatedHome,
    workdir: PathBuf,
    runner: AgentRunnerSpec,
}

impl Rig {
    fn new() -> Self {
        let home = crate::test_lock::isolated_home();
        let workdir = shelbi_state::project_dir("demo").unwrap().join("orchestrator");
        std::fs::create_dir_all(workdir.join(".claude")).unwrap();
        let rig = Rig { _home: home, workdir, runner: runner("claude", &[]) };
        rig.instruct("A");
        rig
    }

    fn instruct(&self, text: &str) {
        std::fs::write(self.workdir.join(crate::ORCH_AGENT_INSTRUCTIONS_REL), text).unwrap();
    }

    fn slot(&self) -> Slot<'_> {
        Slot { project: "demo", host: &Host::Local, workdir: &self.workdir, runner: &self.runner, why: "crash" }
    }

    /// Plan a launch with the conversation still there, on a current Claude.
    fn plan(&self) -> Conversation {
        plan(&self.slot(), |_| Ok(true), || Some((2, 1, 300)))
    }

    fn start(&self) -> String {
        match self.plan() {
            Conversation::New { id: Some(id) } => id,
            other => panic!("expected a new conversation, got {other:?}"),
        }
    }

    /// The `status reason` of every orchestrator session line.
    fn logged(&self) -> Vec<String> {
        let log = std::fs::read_to_string(shelbi_state::events_log_path().unwrap()).unwrap_or_default();
        log.lines()
            .filter_map(|l| l.split_once(" session project=demo workspace=orchestrator runner=claude status="))
            .map(|(_, rest)| rest.replace(" reason=", " "))
            .collect()
    }
}

fn runner(command: &str, flags: &[&str]) -> AgentRunnerSpec {
    serde_json::from_value(serde_json::json!({"command": command, "flags": flags})).unwrap()
}

fn recorded() -> OrchestratorSession {
    shelbi_state::load_orchestrator_session("demo").unwrap().unwrap()
}

#[test]
fn only_claude_orchestrators_are_named_and_not_when_the_user_names_one() {
    assert!(names_conversations(&runner("claude", &[])));
    assert!(!names_conversations(&runner("claude", &["--continue"])));
    // Grok's workers are named, its orchestrator isn't.
    for other in ["codex", "opencode", "grok", "agy", "pi"] {
        assert!(!names_conversations(&runner(other, &[])), "{other}");
    }
}

#[test]
fn the_second_launch_comes_back_to_the_first_ones_conversation() {
    let rig = Rig::new();
    let id = rig.start();
    assert_eq!(rig.plan(), Conversation::Back { id: id.clone(), instructions_changed: false });
    assert_eq!(rig.logged(), ["fresh start", "resumed crash"]);

    let spec = rig.plan().runner(&rig.runner);
    assert_eq!(spec.flags, ["--resume", id.as_str()]);
}

#[test]
fn changed_instructions_are_rendered_again_on_every_later_launch() {
    // Claude keeps replaying the system prompt it recorded at the start, so one
    // launch with the flag doesn't settle it.
    let rig = Rig::new();
    let id = rig.start();
    rig.instruct("B");
    for _ in 0..2 {
        let back = rig.plan();
        assert_eq!(back, Conversation::Back { id: id.clone(), instructions_changed: true });
        assert_eq!(back.runner(&rig.runner).flags, ["--resume", id.as_str(), "--system-prompt-snapshot", "off"]);
    }
    rig.instruct("A");
    assert_eq!(rig.plan(), Conversation::Back { id, instructions_changed: false });
}

#[test]
fn a_claude_without_the_snapshot_flag_starts_over_only_when_the_instructions_changed() {
    let rig = Rig::new();
    let id = rig.start();
    let old = |version| plan(&rig.slot(), |_| Ok(true), move || version);
    assert_eq!(old(Some((2, 1, 256))), Conversation::Back { id: id.clone(), instructions_changed: false });
    rig.instruct("B");
    assert!(!old(Some((2, 1, 256))).is_back());
    assert_ne!(recorded().id, Some(id));
    rig.instruct("C");
    assert!(!old(None).is_back(), "an unreadable version may not have the flag");
    assert_eq!(rig.logged().last().unwrap(), "unresumable claude-too-old");
}

#[test]
fn a_deleted_transcript_starts_over_and_a_failed_look_does_not() {
    let rig = Rig::new();
    let id = rig.start();
    let unsure = plan(&rig.slot(), |_| Err(shelbi_core::Error::Other("no answer".into())), || None);
    assert_eq!(unsure, Conversation::Back { id: id.clone(), instructions_changed: false });
    assert!(!plan(&rig.slot(), |_| Ok(false), || None).is_back());
    assert_ne!(recorded().id, Some(id));
    assert_eq!(recorded().generation, 1);
    assert_eq!(rig.logged().last().unwrap(), "unresumable transcript-missing");
}

#[test]
fn an_ended_conversation_is_not_resumed() {
    let rig = Rig::new();
    let id = rig.start();
    shelbi_state::end_orchestrator_session("demo").unwrap();
    assert_ne!(rig.start(), id);
    assert_eq!(rig.logged(), ["fresh start", "fresh start"]);
}

#[test]
fn a_refused_conversation_is_replaced_once() {
    let rig = Rig::new();
    let id = rig.start();
    let spawned = RefCell::new(Vec::new());
    // The probe can't vouch for a transcript that isn't there, so plan it by hand.
    let spawn = |c: &Conversation| {
        spawned.borrow_mut().push(c.clone());
        Ok(())
    };
    relaunch(&rig.slot(), rig.plan(), spawn, |_| Arrival::Refused).unwrap();
    let spawned = spawned.into_inner();
    assert_eq!(spawned.len(), 2);
    assert_eq!(spawned[0], Conversation::Back { id: id.clone(), instructions_changed: false });
    assert_eq!(spawned[1], Conversation::New { id: recorded().id });
    assert_ne!(recorded().id, Some(id));
    assert_eq!(rig.logged(), ["fresh start", "resumed crash", "unresumable refused"]);
}

#[test]
fn only_a_resumed_launch_is_watched() {
    let rig = Rig::new();
    let count = Cell::new(0);
    let spawn = |_: &Conversation| {
        count.set(count.get() + 1);
        Ok(())
    };
    relaunch(&rig.slot(), rig.plan(), spawn, |_| panic!("a new conversation has nothing to refuse")).unwrap();
    relaunch(&rig.slot(), rig.plan(), spawn, |_| Arrival::Settled).unwrap();
    assert_eq!(count.get(), 2);
    let failed = relaunch(&rig.slot(), rig.plan(), |_| Err(shelbi_core::Error::Other("no pty".into())), |_| {
        panic!("nothing came up")
    });
    assert!(failed.is_err());
}

#[test]
fn the_watch_tells_a_refusal_from_any_other_end() {
    let end = |last: &str| {
        let last = last.to_string();
        watch(NOW, TICK, move || Some(last.clone()), String::new, || panic!("no key"))
    };
    assert_eq!(end("No conversation found with session ID: abc"), Arrival::Refused);
    assert_eq!(end("zsh: command not found: claude"), Arrival::Settled);
}

#[test]
fn the_watch_takes_the_summary_and_leaves_the_other_question() {
    let pressed = Cell::new(0);
    let shows = |screen: &str| {
        let screen = screen.to_string();
        watch(NOW, TICK, || None, move || screen.clone(), || pressed.set(pressed.get() + 1))
    };
    assert_eq!(shows("❯ 1. Resume from summary (recommended)\n  2. Resume full session as-is"), Arrival::Settled);
    assert_eq!(pressed.get(), 1);
    assert_eq!(shows("Resume this conversation?\n"), Arrival::Asking);
    assert_eq!(shows("still starting"), Arrival::Settled);
    assert_eq!(pressed.get(), 1);
}

#[test]
fn the_first_prompt_carries_the_handoff_once_and_no_bootstrap_on_the_way_back() {
    let rig = Rig::new();
    let new = Conversation::New { id: Some("i".into()) };
    let back = Conversation::Back { id: "i".into(), instructions_changed: false };
    let prompt = |c: &Conversation, delivery, handoff| c.first_prompt("BOOT", delivery, handoff, &rig.workdir);

    assert_eq!(prompt(&new, EventDelivery::SelfDrain, None), "BOOT");
    let handed = prompt(&new, EventDelivery::SelfDrain, Some("watching t1\n"));
    assert!(handed.starts_with("BOOT\n\n"), "{handed}");
    assert!(handed.ends_with("<system-reminder>\nwatching t1\n</system-reminder>"), "{handed}");

    let returned = prompt(&back, EventDelivery::SelfDrain, Some("watching t1\n"));
    assert!(!returned.contains("BOOT"), "{returned}");
    assert!(returned.contains("Bootstrap on session start"), "{returned}");
    assert!(returned.contains("events tail --follow"), "{returned}");
    assert_eq!(returned.matches("watching t1").count(), 1);
    let pushed = prompt(&back, EventDelivery::AwarenessPlugin, None);
    assert!(pushed.contains("don't start a Monitor"), "{pushed}");
    let changed = Conversation::Back { id: "i".into(), instructions_changed: true };
    assert!(prompt(&changed, EventDelivery::SelfDrain, None).contains("have changed since"));
}

#[test]
fn a_handoff_too_long_for_a_command_line_goes_in_a_file() {
    let rig = Rig::new();
    let long = "watching é\n".repeat(2_000);
    let back = Conversation::Back { id: "i".into(), instructions_changed: false };
    let prompt = back.first_prompt("BOOT", EventDelivery::SelfDrain, Some(&long), &rig.workdir);
    assert!(prompt.len() < 4_000, "{}", prompt.len());
    assert!(prompt.contains(HANDOFF_FILE_REL));
    assert_eq!(std::fs::read_to_string(rig.workdir.join(HANDOFF_FILE_REL)).unwrap(), long);
}
