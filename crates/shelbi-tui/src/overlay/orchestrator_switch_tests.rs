//! The TUI's Switch orchestrator provider against real agents in a
//! throwaway `SHELBI_HOME` (the shared Agents fixture), with the switch
//! itself faked: it records the job and reports the daemon's phases.

use std::sync::{Arc, Mutex};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::{backend::TestBackend, Terminal};
use shelbi_app::orchestrator_switch::{LimitFound, SessionCheck, SwitchRequest};
use shelbi_app::settings::agents::fixture::Home;
use shelbi_core::RunnerKind;
use shelbi_proto::control::{SwitchPhase, SwitchScope, SwitchSession};

use super::*;

const PROJECT: &str = "proj";

fn home(tag: &str) -> Home {
    let lock = crate::test_support::ENV_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    Home::new(&format!("tui-osw-{tag}"), PROJECT, lock)
}

struct Inline;

impl Worker for Inline {
    fn run(&self, job: Box<dyn FnOnce() + Send>) {
        job();
    }
}

type Sent = Arc<Mutex<Vec<SwitchJob>>>;

/// A dialog whose switch reports every phase, then answers `result`.
fn dialog(result: Result<(), String>) -> (SwitchDialog, Sent) {
    let sent: Sent = Arc::default();
    let seen = sent.clone();
    let switcher: Switcher = Arc::new(move |job, progress| {
        seen.lock().unwrap().push(job.clone());
        for phase in [SwitchPhase::Saving, SwitchPhase::Handoff, SwitchPhase::Starting] {
            progress(&phase.token());
        }
        result.clone()
    });
    let mut d = SwitchDialog::with(PROJECT, Box::new(Inline), switcher, |p| {
        AgentsConfig::load(p).map_err(|e| e.to_string())
    });
    d.poll();
    assert!(d.state().is_loaded(), "{:?}", d.state().model().error);
    (d, sent)
}

fn key(d: &mut SwitchDialog, code: KeyCode) -> Step {
    let step = d.handle_key(KeyEvent::new(code, KeyModifiers::NONE));
    match d.poll() {
        (_, Step::Stay) => step,
        (_, polled) => polled,
    }
}

fn draw(d: &mut SwitchDialog) -> String {
    let mut term = Terminal::new(TestBackend::new(100, 40)).unwrap();
    term.draw(|f| {
        let rect = d.rect(f.area());
        d.render(f, rect);
    })
    .unwrap();
    let buf = term.backend().buffer().clone();
    (0..buf.area.height)
        .map(|y| (0..buf.area.width).map(|x| buf[(x, y)].symbol().to_string()).collect::<String>().trim_end().to_string())
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn the_keys_switch_to_codex_and_close_on_success() {
    let _home = home("keys");
    let (mut d, sent) = dialog(Ok(()));
    let screen = draw(&mut d);
    assert!(screen.contains("Switch provider for the orchestrator"), "{screen}");
    assert!(screen.contains("Now on Claude Code"), "{screen}");
    assert!(screen.contains("The orchestrator restarts in this conversation."), "{screen}");

    // Nothing to switch to yet: Switch & reload does nothing.
    while d.focus != Item::Switch {
        key(&mut d, KeyCode::Tab);
    }
    assert_eq!(key(&mut d, KeyCode::Enter), Step::Stay);
    assert!(sent.lock().unwrap().is_empty());

    // Harness → Codex in place, then Switch & reload.
    key(&mut d, KeyCode::BackTab);
    while d.focus != Item::Harness {
        key(&mut d, KeyCode::BackTab);
    }
    key(&mut d, KeyCode::Right);
    assert_eq!(d.state().runner(), RunnerKind::Codex);
    while d.focus != Item::Switch {
        key(&mut d, KeyCode::Tab);
    }
    let step = key(&mut d, KeyCode::Enter);
    assert_eq!(sent.lock().unwrap()[0].runner, RunnerKind::Codex);
    match step {
        Step::Switched(line) => assert!(line.starts_with("Orchestrator restarted on Codex"), "{line}"),
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_failure_stays_with_the_message_and_keep() {
    let _home = home("fail");
    let message = "Couldn't start Codex: it exited as it started. The orchestrator is back on Claude Code.";
    let (mut d, _) = dialog(Err(message.into()));
    d.state.select_runner(RunnerKind::Codex);
    assert_eq!(d.press(Item::Switch), Step::Stay);
    assert_eq!(d.poll().1, Step::Stay, "it stays open");
    let screen = draw(&mut d);
    assert!(screen.contains("Couldn't start Codex"), "{screen}");
    assert!(screen.contains("Keep Claude Code"), "{screen}");
    assert!(screen.contains("Try again"), "{screen}");
    assert_eq!(d.focus, Item::Cancel, "Keep has the keyboard");
    assert_eq!(key(&mut d, KeyCode::Enter), Step::Close);
}

#[test]
fn a_click_opens_the_harness_menu_and_chooses_a_row() {
    let _home = home("mouse");
    let (mut d, _) = dialog(Ok(()));
    draw(&mut d);
    let at = |d: &SwitchDialog, want: Hit| {
        let (r, _) = d.hits.iter().find(|(_, h)| *h == want).expect("a hit");
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: r.x + r.width / 2,
            row: r.y + r.height / 2,
            modifiers: KeyModifiers::NONE,
        }
    };
    let m = at(&d, Hit::Item(Item::Harness));
    d.handle_mouse(m);
    assert!(d.menu.is_some());
    draw(&mut d);
    let codex = d.state().model().harnesses.iter().position(|h| h.kind == RunnerKind::Codex).unwrap();
    let m = at(&d, Hit::Choice(codex));
    d.handle_mouse(m);
    assert_eq!(d.state().runner(), RunnerKind::Codex);
    assert!(d.state().model().can_switch);
    // Esc cancels the dialog.
    assert_eq!(key(&mut d, KeyCode::Esc), Step::Close);
}

/// A worker's dialog (its provider chip's): titled for the workspace and its
/// agent, Apply to picked with the keys or a click, and the switch names
/// that workspace's session and the scope.
#[test]
fn a_workers_dialog_switches_its_session_for_the_scope_chosen() {
    let _home = home("worker");
    let sent: Sent = Arc::default();
    let seen = sent.clone();
    let switcher: Switcher = Arc::new(move |job, _| {
        seen.lock().unwrap().push(job.clone());
        Ok(())
    });
    let target = Target::Workspace { workspace: "alpha".into(), agent: "developer".into(), task: "t-1".into() };
    let mut d = SwitchDialog::with_target(PROJECT, target, Box::new(Inline), switcher, answers(SessionCheck::default()).0, |p| {
        AgentsConfig::load(p).map_err(|e| e.to_string())
    });
    d.poll();
    let screen = draw(&mut d);
    assert!(screen.contains("Switch provider for alpha (Developer)"), "{screen}");
    assert!(screen.contains("Apply to  (•) This session   ( ) Developer default"), "{screen}");
    assert!(screen.contains("continues its issue."), "{screen}");

    // Codex, from the Harness picker.
    key(&mut d, KeyCode::Right);
    assert_eq!(d.state().runner(), RunnerKind::Codex);
    // Tab to Apply to; → picks the Developer default.
    while d.focus != Item::Scope {
        key(&mut d, KeyCode::Tab);
    }
    key(&mut d, KeyCode::Right);
    assert_eq!(d.state().scope(), SwitchScope::AgentDefault);
    let screen = draw(&mut d);
    assert!(screen.contains("( ) This session   (•) Developer default"), "{screen}");
    assert!(screen.contains("Saves Codex as the Developer default."), "{screen}");

    // A click on This session picks it back.
    let hit = d.hits.iter().find(|(_, h)| *h == Hit::Scope(SwitchScope::Session)).map(|(r, _)| *r).expect("drawn");
    d.handle_mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: hit.x + 1,
        row: hit.y,
        modifiers: KeyModifiers::NONE,
    });
    assert_eq!(d.state().scope(), SwitchScope::Session);

    while d.focus != Item::Switch {
        key(&mut d, KeyCode::Tab);
    }
    let step = key(&mut d, KeyCode::Enter);
    assert_eq!(step, Step::Switched("alpha restarted on Codex.".into()));
    let sent = sent.lock().unwrap().clone();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].session, SwitchSession::Workspace { workspace: "alpha".into() });
    assert_eq!(sent[0].scope, SwitchScope::Session);
}

type Asked = Arc<Mutex<Vec<SwitchRequest>>>;

/// A daemon that sees `check`, and ends any wait it's asked to.
fn answers(check: SessionCheck) -> (Asker, Asked) {
    let asked: Asked = Arc::default();
    let seen = asked.clone();
    let asker: Asker = Arc::new(move |question| {
        seen.lock().unwrap().push(question.request.clone());
        match question.request {
            SwitchRequest::Check { .. } => SwitchReply::Checked(check.clone()),
            SwitchRequest::SkipHandoff { .. } => SwitchReply::Skipped(true),
        }
    });
    (asker, asked)
}

fn alpha() -> (Target, SwitchSession) {
    (
        Target::Workspace { workspace: "alpha".into(), agent: "developer".into(), task: "t-1".into() },
        SwitchSession::Workspace { workspace: "alpha".into() },
    )
}

/// The wireframe of `switch-reads-history`: out of usage or not, the new
/// provider reads the conversation, and the dialog says that it is sent.
#[test]
fn the_dialog_says_the_new_provider_reads_the_conversation() {
    let _home = home("reads");
    let limit = LimitFound { runner: "claude".into(), limit: None, resets: None };
    let (asker, _) = answers(SessionCheck { limit: Some(limit), conversation_readable: true, ..Default::default() });
    let switcher: Switcher = Arc::new(|_, _| Ok(()));
    let mut d = SwitchDialog::with_target(PROJECT, alpha().0, Box::new(Inline), switcher, asker, |p| {
        AgentsConfig::load(p).map_err(|e| e.to_string())
    });
    d.poll();
    key(&mut d, KeyCode::Right);
    let screen = draw(&mut d);
    for line in ["Codex reads this conversation (without tool output) and", "Switch & reload"] {
        assert!(screen.contains(line), "{line:?} in\n{screen}");
    }
    assert!(!screen.contains('⚠') && !screen.contains("handoff"), "{screen}");
}

#[test]
fn a_session_out_of_usage_is_warned_about_and_switched_without_a_handoff() {
    let _home = home("limit");
    let sent: Sent = Arc::default();
    let seen = sent.clone();
    let switcher: Switcher = Arc::new(move |job, _| {
        seen.lock().unwrap().push(job.clone());
        Ok(())
    });
    let limit = LimitFound { runner: "claude".into(), limit: None, resets: Some("11pm (America/New_York)".into()) };
    let (asker, asked) = answers(SessionCheck { limit: Some(limit), ..Default::default() });
    let (target, session) = alpha();
    let mut d = SwitchDialog::with_target(PROJECT, target, Box::new(Inline), switcher, asker, |p| {
        AgentsConfig::load(p).map_err(|e| e.to_string())
    });
    d.poll();
    assert_eq!(*asked.lock().unwrap(), [SwitchRequest::Check { session }]);
    key(&mut d, KeyCode::Right);
    let screen = draw(&mut d);
    for line in [
        "⚠ Claude Code is out of usage (resets 11pm), so alpha can’t write a",
        "  handoff. The new session continues the issue from its branch and",
        "  files, without this conversation.",
        "Switch without handoff",
    ] {
        assert!(screen.contains(line), "{line:?} in\n{screen}");
    }
    while d.focus != Item::Switch {
        key(&mut d, KeyCode::Tab);
    }
    key(&mut d, KeyCode::Enter);
    let sent = sent.lock().unwrap();
    assert_eq!(sent.len(), 1);
    assert!(sent[0].without_handoff);
}

#[test]
fn a_running_switch_can_go_on_without_the_handoff() {
    let _home = home("skip");
    // The switch never finishes: it reported that it waits for the turn.
    type Jobs = Arc<Mutex<Vec<Box<dyn FnOnce() + Send>>>>;
    struct Held(Jobs);
    impl Worker for Held {
        fn run(&self, job: Box<dyn FnOnce() + Send>) {
            self.0.lock().unwrap().push(job);
        }
    }
    let jobs = Jobs::default();
    let run_jobs = |jobs: &Jobs| {
        let taken = std::mem::take(&mut *jobs.lock().unwrap());
        taken.into_iter().for_each(|job| job());
    };
    let (asker, asked) = answers(SessionCheck::default());
    let (target, session) = alpha();
    let switcher: Switcher = Arc::new(|_, _| Ok(()));
    let mut d = SwitchDialog::with_target(PROJECT, target, Box::new(Held(jobs.clone())), switcher, asker, |p| {
        AgentsConfig::load(p).map_err(|e| e.to_string())
    });
    run_jobs(&jobs);
    d.poll();
    key(&mut d, KeyCode::Right);
    assert!(!draw(&mut d).contains('⚠'), "not out of usage: no warning");
    while d.focus != Item::Switch {
        key(&mut d, KeyCode::Tab);
    }
    key(&mut d, KeyCode::Enter);
    d.tx.send(Done::Progress(SwitchPhase::Waiting.token())).unwrap();
    d.poll();
    let screen = draw(&mut d);
    assert!(screen.contains("Waiting for its turn to end…") && screen.contains("Switch without handoff"), "{screen}");

    // Enter again, by habit, isn't on that button.
    jobs.lock().unwrap().clear();
    key(&mut d, KeyCode::Enter);
    assert!(jobs.lock().unwrap().is_empty() && d.state().busy());
    let go = d.hits.iter().find(|(_, h)| *h == Hit::Item(Item::Switch)).map(|(r, _)| *r).expect("drawn");
    d.handle_mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: go.x + 2,
        row: go.y + 1,
        modifiers: KeyModifiers::NONE,
    });
    run_jobs(&jobs);
    d.poll();
    assert_eq!(asked.lock().unwrap().last(), Some(&SwitchRequest::SkipHandoff { session }));
    assert!(d.state().busy() && !d.state().model().can_switch, "asked once; the switch goes on");
}
