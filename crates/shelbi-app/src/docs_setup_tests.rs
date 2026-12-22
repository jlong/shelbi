use super::*;
use crate::docs::{DocsFailure, FailureKind};

fn line(text: &str, state: StageState) -> DocsSetupLine {
    DocsSetupLine { text: text.into(), state, detail: None, limit_secs: 120 }
}

/// The hub on its first step, `ms` into it.
fn checking(ms: u64) -> DocsStatus {
    DocsStatus::in_setup().with_setup(Some(DocsSetup {
        steps: vec![
            line("Checking GitHub for docs/planning…", StageState::Running),
            line("Create the docs branch", StageState::Waiting),
        ],
        running_ms: ms,
    }))
}

fn failed_at_github() -> DocsSetup {
    let mut failed = line("Couldn’t reach GitHub for docs/planning", StageState::Failed);
    failed.detail = Some("git fetch took longer than 120s".into());
    DocsSetup { steps: vec![failed], running_ms: 0 }
}

fn set_up() -> DocsStatus {
    DocsStatus { set_up: true, ..DocsStatus::not_set_up() }
}

fn texts(p: &SetupProgress) -> Vec<(String, StageState)> {
    p.steps().into_iter().map(|s| (s.text, s.state)).collect()
}

#[test]
fn a_press_shows_the_save_then_the_hubs_own_steps() {
    let mut p = SetupProgress::default();
    assert!(!p.shows());
    p.begin(true);
    assert!(p.busy());
    assert_eq!(p.title(), "Setting up your docs");
    assert_eq!(texts(&p), [("Saving the project’s settings…".to_string(), StageState::Running)]);
    assert!(!p.poll_due(Instant::now()), "the hub isn't asked before the save lands");

    p.saved();
    assert_eq!(texts(&p)[0], ("Saved the project’s settings".to_string(), StageState::Passed));
    assert_eq!(texts(&p)[1].1, StageState::Running, "something always moves");
    assert!(p.poll_due(Instant::now()), "the hub is asked at once");
    assert_eq!(p.status(&checking(0), false), Outcome::Unchanged);
    assert_eq!(
        texts(&p)[1..],
        [
            ("Checking GitHub for docs/planning…".to_string(), StageState::Running),
            ("Create the docs branch".to_string(), StageState::Waiting),
        ]
    );
    assert_eq!(p.current().as_deref(), Some("Checking GitHub for docs/planning…"));
    assert_eq!(p.replied(&DocsReply::Status(set_up())), Outcome::SetUp { mine: true });
    assert!(!p.shows());
}

#[test]
fn the_hub_is_asked_twice_a_second_and_never_while_it_owes_an_answer() {
    let mut p = SetupProgress::default();
    p.begin(false);
    let now = Instant::now();
    assert!(p.poll_due(now));
    assert!(!p.poll_due(now + POLL * 2), "one at a time over a slow link");
    p.status(&checking(0), false);
    assert!(!p.poll_due(now + POLL / 2));
    assert!(p.poll_due(now + POLL));
    assert!(p.poll_due(now + POLL + POLL_LOST), "a lost answer isn't waited for forever");
    p.status_failed();
    assert!(p.poll_due(now + POLL * 2 + POLL_LOST), "an unreadable one neither");
}

#[test]
fn a_step_past_ten_seconds_says_so_and_when_it_stops() {
    let mut p = SetupProgress::default();
    p.begin(false);
    let now = Instant::now();
    p.status(&checking(4_000), false);
    assert_eq!(p.slow_note(now), None);
    // The hub's count, carried on here between answers.
    assert_eq!(
        p.slow_note(now + Duration::from_secs(7)).as_deref(),
        Some("This is taking longer than usual. It stops by itself after 2 minutes.")
    );
    // The next step starts its own count, however long the setup has run.
    p.status(&checking(0), false);
    assert_eq!(p.slow_note(Instant::now()), None);
    assert_eq!((length(60), length(90), length(1)), ("1 minute".into(), "90 seconds".into(), "1 second".into()));
}

#[test]
fn a_failure_names_the_step_and_the_reason() {
    let mut p = SetupProgress::default();
    p.begin(false);
    let reply = DocsReply::Failed(DocsFailure {
        kind: FailureKind::Failed,
        message: "couldn't set up the docs: git fetch took longer than 120s".into(),
        setup: Some(failed_at_github()),
        moved_to: None,
    });
    assert_eq!(p.replied(&reply), Outcome::Failed);
    assert!(p.failed() && !p.busy());
    assert_eq!(p.title(), "Couldn’t set up your docs");
    let last = p.steps().pop().unwrap();
    assert_eq!(last.text, "Couldn’t reach GitHub for docs/planning");
    assert_eq!(last.detail.as_deref(), Some("git fetch took longer than 120s"));
    assert_eq!((p.slow_note(Instant::now() + SLOW_AFTER * 2), p.poll_due(Instant::now())), (None, false));

    p.dismiss();
    assert!(!p.shows());
    let status = DocsStatus::setup_failed("git fetch took longer than 120s").with_setup(Some(failed_at_github()));
    p.status(&status, true);
    assert!(!p.shows(), "the same failure, read again, stays put away");
    p.status(&checking(0), true);
    assert!(p.busy(), "the hub trying again shows");
}

#[test]
fn a_failed_save_is_the_step_that_failed() {
    let mut p = SetupProgress::default();
    p.begin(true);
    p.save_failed("no daemon");
    assert!(p.failed());
    let steps = p.steps();
    assert_eq!(steps.len(), 1);
    assert_eq!(steps[0].text, "Couldn’t save the project’s settings");
    assert_eq!(steps[0].detail.as_deref(), Some("No daemon"));
}

/// A page opened (or come back to) while the hub is at it, whoever asked.
#[test]
fn a_setup_found_running_shows_the_same_steps_to_its_end() {
    let mut p = SetupProgress::default();
    p.status(&checking(30_000), false);
    assert!(!p.shows(), "not over a form that's being filled in");
    p.status(&checking(30_000), true);
    assert_eq!(texts(&p)[1].0, "Checking GitHub for docs/planning…");
    assert!(p.slow_note(Instant::now()).is_some(), "as slow as it is, not from when the page opened");
    assert!(p.poll_due(Instant::now()));
    let mut failing = p.clone();
    assert_eq!(p.status(&set_up(), true), Outcome::SetUp { mine: false });

    let status = DocsStatus::setup_failed("why").with_setup(Some(failed_at_github()));
    assert_eq!(failing.status(&status, true), Outcome::Failed);
    assert_eq!(failing.steps().pop().unwrap().state, StageState::Failed);
}

/// A status read before the hub took this client's request says nothing about
/// it: neither the last failure nor "not set up" ends it.
#[test]
fn an_older_status_doesnt_end_a_setup_just_asked_for() {
    let mut p = SetupProgress::default();
    p.begin(false);
    for stale in [DocsStatus::setup_failed("last time"), DocsStatus::not_set_up()] {
        assert_eq!(p.status(&stale, true), Outcome::Unchanged);
        assert!(p.busy());
    }
}

/// A hub from before the steps: one step stands for its work.
#[test]
fn an_older_hub_shows_one_step_and_its_reason() {
    let mut p = SetupProgress::default();
    p.begin(false);
    p.replied(&DocsReply::Status(DocsStatus::in_setup()));
    assert_eq!(texts(&p)[1], ("Setting up the docs…".to_string(), StageState::Running));
    assert_eq!(
        p.slow_note(Instant::now() + SLOW_AFTER).as_deref(),
        Some("This is taking longer than usual.")
    );
    p.status(&DocsStatus::setup_failed("no network"), true);
    let last = p.steps().pop().unwrap();
    assert_eq!((last.text.as_str(), last.detail.as_deref()), ("Couldn’t set up the docs", Some("No network")));
}
