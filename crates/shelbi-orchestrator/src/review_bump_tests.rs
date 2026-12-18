//! Tests for bumping a queued review onto an occupied review workspace
//! (`bump-queued-review`): the pure per-tick planner, then the hub's request,
//! wait, cancel and auto-loader paths against a project on disk.

use std::collections::HashMap;

use shelbi_core::{Column, Project, WorkspaceSpec};
use shelbi_state::review_bumps;

use super::*;
use crate::load::tests::{fresh_home, review_task, tagged_project};

// -- the planner -------------------------------------------------------------

/// A bump on `review-1` whose issue is still queued, over an occupant whose
/// agent reads `turn`.
fn over(turn: AgentTurn, idle_ticks: u32) -> BumpFacts {
    BumpFacts {
        workspace: "review-1".into(),
        workspace_ok: true,
        queued: true,
        occupant: Some(("t-occ".into(), "Desktop app".into())),
        other_busy: false,
        turn: Some(turn),
        idle_ticks,
    }
}

#[test]
fn a_busy_agent_keeps_the_bump_waiting_and_resets_its_idle_streak() {
    assert_eq!(plan_bump(&over(AgentTurn::Busy, 0)), BumpStep::Wait { idle_ticks: 0 });
    assert_eq!(plan_bump(&over(AgentTurn::Busy, 1)), BumpStep::Wait { idle_ticks: 0 });
}

#[test]
fn an_idle_agent_swaps_on_its_second_idle_reading() {
    // One idle reading could be the gap between two turns: wait for another.
    assert_eq!(plan_bump(&over(AgentTurn::Idle, 0)), BumpStep::Wait { idle_ticks: 1 });
    assert_eq!(plan_bump(&over(AgentTurn::Idle, 1)), BumpStep::Load);
}

#[test]
fn a_dead_agent_swaps_at_once() {
    assert_eq!(plan_bump(&over(AgentTurn::Gone, 0)), BumpStep::Load);
}

#[test]
fn a_freed_slot_loads_at_once_unless_other_work_holds_it() {
    let freed = BumpFacts {
        occupant: None,
        turn: None,
        ..over(AgentTurn::Busy, 0)
    };
    assert_eq!(plan_bump(&freed), BumpStep::Load);
    let held = BumpFacts { other_busy: true, ..freed };
    assert_eq!(plan_bump(&held), BumpStep::Wait { idle_ticks: 0 });
}

#[test]
fn a_bumped_issue_that_left_review_drops_quietly() {
    let left = BumpFacts {
        queued: false,
        ..over(AgentTurn::Idle, 1)
    };
    assert_eq!(plan_bump(&left), BumpStep::Drop);
}

#[test]
fn a_workspace_no_longer_for_review_fails_with_what_to_do() {
    let gone = BumpFacts {
        workspace_ok: false,
        ..over(AgentTurn::Idle, 1)
    };
    let BumpStep::Fail(why) = plan_bump(&gone) else {
        panic!("expected a failure");
    };
    assert!(why.contains("review-1 is no longer a review workspace"), "{why}");
    assert!(why.contains("Pick another one"), "{why}");
}

// -- on disk -----------------------------------------------------------------

/// A home with the tagged project (workspaces alpha, review-1, review-2), its
/// shipped workflows, `t-occ` serving on review-1 and `t-q` queued.
/// `#[cfg(test)]` is redundant here (this file is the `review_bump::tests`
/// module) but tells the board-seam gate, which scans files alone, it's a
/// fixture.
#[cfg(test)]
fn bump_home() -> std::path::PathBuf {
    let home = fresh_home();
    std::env::set_var("SHELBI_HOME", &home);
    shelbi_state::save_project(&tagged_project()).unwrap();
    shelbi_state::scaffold_project_statuses("demo").unwrap();
    shelbi_state::scaffold_project_workflow("demo").unwrap();
    shelbi_state::save_task("demo", &review_task("t-occ", "review-1"), "body").unwrap();
    shelbi_state::save_task("demo", &review_task("t-q", "alpha"), "body").unwrap();
    home
}

#[cfg(test)]
fn done_with(home: std::path::PathBuf) {
    std::env::remove_var("SHELBI_HOME");
    let _ = std::fs::remove_dir_all(&home);
}

#[cfg(test)]
fn assigned(task: &str) -> Option<String> {
    shelbi_state::load_task("demo", task).unwrap().task.assigned_to
}

/// A sampler that always reads `turn`, counting its calls.
fn reads(turn: AgentTurn, calls: &mut u32) -> impl FnMut(&Project, &WorkspaceSpec, &str) -> AgentTurn + '_ {
    move |_, _, _| {
        *calls += 1;
        turn
    }
}

#[test]
fn bumping_onto_a_busy_agent_waits_and_changes_nothing() {
    let _g = crate::test_lock::acquire();
    let home = bump_home();
    let mut calls = 0;
    let outcome = request_bump_with("demo", "t-q", "review-1", &mut reads(AgentTurn::Busy, &mut calls)).unwrap();
    assert!(matches!(outcome, BumpOutcome::Waiting { .. }), "{outcome:?}");
    assert_eq!(calls, 1, "one busy reading is enough to wait");

    let bumps = review_bumps::review_bumps("demo").unwrap();
    let bump = &bumps["review-1"];
    assert_eq!(bump.task_id, "t-q");
    assert_eq!(bump.waiting_for.as_deref(), Some("t-occ"));
    assert!(bump.is_waiting());
    // Never tears down the working agent: both issues stay where they were.
    assert_eq!(assigned("t-occ").as_deref(), Some("review-1"));
    assert_eq!(assigned("t-q").as_deref(), Some("alpha"));
    done_with(home);
}

#[test]
fn a_second_bump_onto_the_same_workspace_replaces_the_first_and_says_so() {
    let _g = crate::test_lock::acquire();
    let home = bump_home();
    shelbi_state::save_task("demo", &review_task("t-q2", "alpha"), "body").unwrap();
    let mut calls = 0;
    request_bump_with("demo", "t-q", "review-1", &mut reads(AgentTurn::Busy, &mut calls)).unwrap();
    let second = request_bump_with("demo", "t-q2", "review-1", &mut reads(AgentTurn::Busy, &mut calls)).unwrap();
    let BumpOutcome::Waiting { displaced } = second else {
        panic!("expected a wait, got {second:?}");
    };
    assert_eq!(displaced.same_workspace.map(|b| b.task_id).as_deref(), Some("t-q"));
    let bumps = review_bumps::review_bumps("demo").unwrap();
    assert_eq!(bumps.len(), 1, "one pending bump per workspace");
    assert_eq!(bumps["review-1"].task_id, "t-q2");
    done_with(home);
}

#[test]
fn a_bump_of_an_issue_not_in_review_is_refused() {
    let _g = crate::test_lock::acquire();
    let home = bump_home();
    let mut done = review_task("t-done", "alpha");
    done.column = Column::done();
    shelbi_state::save_task("demo", &done, "body").unwrap();
    let mut calls = 0;
    let err = request_bump_with("demo", "t-done", "review-1", &mut reads(AgentTurn::Busy, &mut calls)).unwrap_err();
    assert!(err.to_string().contains("no longer in Review"), "{err}");
    let err = request_bump_with("demo", "t-q", "alpha", &mut reads(AgentTurn::Busy, &mut calls)).unwrap_err();
    assert!(err.to_string().contains("review workspace"), "{err}");
    assert!(review_bumps::review_bumps("demo").unwrap().is_empty());
    done_with(home);
}

#[test]
fn cancelling_stops_only_that_issues_wait() {
    let _g = crate::test_lock::acquire();
    let home = bump_home();
    let mut calls = 0;
    request_bump_with("demo", "t-q", "review-1", &mut reads(AgentTurn::Busy, &mut calls)).unwrap();
    // Another issue's cancel (a stale dialog) leaves the wait alone.
    assert!(cancel_bump("demo", "t-other", "review-1").unwrap().is_none());
    assert_eq!(review_bumps::review_bumps("demo").unwrap().len(), 1);
    let dropped = cancel_bump("demo", "t-q", "review-1").unwrap();
    assert_eq!(dropped.map(|b| b.task_id).as_deref(), Some("t-q"));
    assert!(review_bumps::review_bumps("demo").unwrap().is_empty());
    assert_eq!(assigned("t-occ").as_deref(), Some("review-1"), "nothing else changed");
    done_with(home);
}

#[test]
fn a_waiting_bump_holds_while_the_agent_works_and_drops_when_its_issue_leaves_review() {
    let _g = crate::test_lock::acquire();
    let home = bump_home();
    let mut calls = 0;
    request_bump_with("demo", "t-q", "review-1", &mut reads(AgentTurn::Busy, &mut calls)).unwrap();

    let mut idle = HashMap::new();
    for _ in 0..3 {
        let done = advance_review_bumps_with("demo", &mut idle, &mut reads(AgentTurn::Busy, &mut calls)).unwrap();
        assert!(done.is_empty(), "{done:?}");
    }
    assert!(review_bumps::review_bumps("demo").unwrap()["review-1"].is_waiting());
    assert_eq!(assigned("t-occ").as_deref(), Some("review-1"));

    // The bumped issue was accepted meanwhile: the wait ends quietly.
    let mut moved = shelbi_state::load_task("demo", "t-q").unwrap().task;
    moved.column = Column::done();
    shelbi_state::save_task("demo", &moved, "body").unwrap();
    let done = advance_review_bumps_with("demo", &mut idle, &mut reads(AgentTurn::Busy, &mut calls)).unwrap();
    assert_eq!(
        done,
        vec![BumpDone::Dropped {
            task_id: "t-q".into(),
            workspace: "review-1".into()
        }]
    );
    assert!(review_bumps::review_bumps("demo").unwrap().is_empty());
    assert_eq!(assigned("t-occ").as_deref(), Some("review-1"), "the occupant stays");
    done_with(home);
}

#[test]
fn an_idle_agent_is_swapped_on_the_second_tick() {
    let _g = crate::test_lock::acquire();
    let home = bump_home();
    let mut calls = 0;
    request_bump_with("demo", "t-q", "review-1", &mut reads(AgentTurn::Busy, &mut calls)).unwrap();

    let mut idle = HashMap::new();
    let first = advance_review_bumps_with("demo", &mut idle, &mut reads(AgentTurn::Idle, &mut calls)).unwrap();
    assert!(first.is_empty(), "one idle reading waits: {first:?}");
    assert_eq!(idle.get("review-1"), Some(&1));
    assert_eq!(assigned("t-occ").as_deref(), Some("review-1"));

    // The second reading swaps: the occupant goes back to the queue and the
    // bumped issue loads (here the load itself can't start a session, so it
    // fails; the record says so and the issue stays queued).
    let second = advance_review_bumps_with("demo", &mut idle, &mut reads(AgentTurn::Idle, &mut calls)).unwrap();
    assert_eq!(second.len(), 1, "{second:?}");
    assert_ne!(assigned("t-occ").as_deref(), Some("review-1"), "the occupant was returned to the queue");
    match &second[0] {
        BumpDone::Loaded { task_id, .. } => {
            assert_eq!(task_id, "t-q");
            assert!(review_bumps::review_bumps("demo").unwrap().is_empty());
        }
        BumpDone::Failed { task_id, .. } => {
            assert_eq!(task_id, "t-q");
            let bump = &review_bumps::review_bumps("demo").unwrap()["review-1"];
            let error = bump.error.as_deref().unwrap_or_default();
            assert!(error.starts_with("Couldn't load it onto review-1"), "{error}");
            assert!(!bump.is_waiting(), "a failure waits no more");
        }
        other => panic!("expected the swap, got {other:?}"),
    }
    done_with(home);
}

#[test]
fn a_slot_that_frees_up_loads_straight_away() {
    let _g = crate::test_lock::acquire();
    let home = bump_home();
    let mut calls = 0;
    request_bump_with("demo", "t-q", "review-1", &mut reads(AgentTurn::Busy, &mut calls)).unwrap();

    // The waited-for issue was accepted: the slot is free.
    let mut occ = shelbi_state::load_task("demo", "t-occ").unwrap().task;
    occ.column = Column::done();
    shelbi_state::save_task("demo", &occ, "body").unwrap();
    let before = calls;
    let mut idle = HashMap::new();
    let done = advance_review_bumps_with("demo", &mut idle, &mut reads(AgentTurn::Busy, &mut calls)).unwrap();
    assert_eq!(calls, before, "no agent to sample on a free slot");
    assert!(
        matches!(&done[..], [BumpDone::Loaded { .. }] | [BumpDone::Failed { .. }]),
        "the load was tried at once: {done:?}"
    );
    done_with(home);
}

#[test]
fn the_auto_loader_leaves_a_reserved_slot_and_a_bumped_issue_alone() {
    let _g = crate::test_lock::acquire();
    let home = bump_home();
    // review-1 is reserved for t-q's bump (free now, but the poller loads it
    // through the bump, not the queue); t-other queues behind.
    let mut occ = shelbi_state::load_task("demo", "t-occ").unwrap().task;
    occ.column = Column::done();
    shelbi_state::save_task("demo", &occ, "body").unwrap();
    review_bumps::put_review_bump(
        "demo",
        shelbi_state::ReviewBump {
            workspace: "review-1".into(),
            task_id: "t-q".into(),
            title: "t-q".into(),
            waiting_for: Some("t-occ".into()),
            waiting_for_title: None,
            requested_at: chrono::Utc::now(),
            error: None,
        },
    )
    .unwrap();
    shelbi_state::save_task("demo", &review_task("t-other", "alpha"), "body").unwrap();

    crate::load::autoload_review_queue_at("demo", chrono::Utc::now().timestamp()).unwrap();
    // Loads fail in tests (no sessions), so the failure ledger shows what was
    // tried: t-other on review-2 only, never t-q, never review-1.
    let tried = shelbi_state::review_load_failures("demo").unwrap();
    assert!(!tried.contains_key("t-q"), "{tried:?}");
    for (task, slots) in &tried {
        assert!(!slots.contains_key("review-1"), "{task} tried on the reserved slot: {tried:?}");
    }
    done_with(home);
}
