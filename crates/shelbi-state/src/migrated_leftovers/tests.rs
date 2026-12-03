//! Leftovers of a migration onto the Linear simulator, beside a `tasks/`
//! directory under a throwaway home.

use std::collections::HashSet;

use chrono::TimeZone;
use shelbi_core::{Column, Issue, IssueTrackerBackend, LinearConnection};

use super::*;
use crate::issue_store::NewIssue;
use crate::linear_client::test_home;
use crate::linear_store::tests::Sim;
use crate::{LinearStore, SplitStore};

const P: &str = "p";

struct Env {
    _home: test_home::Home,
    sim: Sim,
}

fn env() -> Env {
    let home = test_home::fresh();
    std::fs::create_dir_all(home.path.join("projects/p/tasks")).unwrap();
    Env { _home: home, sim: Sim::new() }
}

impl Env {
    fn tracker(&self) -> LinearStore {
        LinearStore::with_client(P, LinearConnection::for_team("ENG"), self.sim.client())
    }
}

/// Before the simulator's clock starts (2026-11-10): a file the old board
/// had long before the migration.
fn september() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 9, 1, 0, 0, 0).unwrap()
}

fn now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 2, 12, 0, 0).unwrap()
}

/// A local `tasks/<id>.md` made at `created`.
fn local(id: &str, column: &str, created: DateTime<Utc>) {
    let task: Issue = yaml_serde::from_str(&format!(
        "id: {id}\ntitle: Title {id}\ncolumn: {column}\npriority: 0\n\
         created_at: {c}\nupdated_at: {c}\n",
        c = created.to_rfc3339()
    ))
    .unwrap();
    crate::create_task(P, &task, "Body.").unwrap();
}

/// Copy `id` into the tracker, as a migration does.
fn migrate(tracker: &LinearStore, id: &str, column: Column) -> IssueFile {
    tracker.add(NewIssue::new(id, format!("Title {id}"), column, "Body.")).unwrap();
    tracker.get(id).unwrap().unwrap()
}

fn on_board(id: &str) -> bool {
    crate::task_path(P, id).unwrap().exists()
}

#[test]
fn a_tracker_copy_made_after_the_local_file_is_a_leftover() {
    let e = env();
    let t = e.tracker();
    local("old", "todo", september());
    let copy = migrate(&t, "old", Column::todo());
    let l = crate::load_task(P, "old").unwrap();
    assert!(is_leftover_of(&l, &copy));

    // An issue made local carries the tracker's created_at: never a leftover,
    // stamp or no stamp.
    let mut made_local = l.clone();
    made_local.task.created_at = copy.task.created_at;
    assert!(!is_leftover_of(&made_local, &copy));

    // A tracker copy stamped `moved: local` never is either.
    let mut moved = copy.clone();
    moved.task.params.insert(
        shelbi_core::ISSUE_MOVED_KEY.into(),
        yaml_serde::Value::String(shelbi_core::ISSUE_MOVED_LOCAL.into()),
    );
    assert!(!is_leftover_of(&l, &moved));
}

#[test]
fn a_pass_archives_open_leftovers_and_the_closed_ones_with_them() {
    let e = env();
    let t = e.tracker();
    // Migrated in September: one still open on the old board but since done
    // in the tracker, one open in both, one done in both.
    local("stale-todo", "todo", september());
    local("open-both", "backlog", september());
    local("done-both", "done", september());
    // A genuinely local issue, never in the tracker.
    local("mine", "todo", september());
    migrate(&t, "stale-todo", Column::done());
    let open_copy = migrate(&t, "open-both", Column::backlog());
    migrate(&t, "done-both", Column::done());

    let mut verified = HashSet::new();
    let archived = heal_migrated_leftovers(P, &t, &[open_copy], &mut verified, now())
        .unwrap()
        .expect("leftovers archived");
    assert_eq!(archived.ids, ["done-both", "open-both", "stale-todo"]);
    assert_eq!(archived.dir, crate::project_dir(P).unwrap().join("tasks.migrated-2026-12-02"));
    assert!(archived.dir.join("stale-todo.md").exists());
    assert!(!on_board("stale-todo") && !on_board("open-both") && !on_board("done-both"));
    assert!(on_board("mine"), "an issue only the local board holds stays");
    assert!(verified.contains("mine"));

    // The board a split store reads now shows the tracker's copies alone.
    let split = SplitStore::new(P, Box::new(e.tracker()));
    let open: Vec<String> = split.list_open().unwrap().into_iter().map(|tf| tf.task.id).collect();
    assert!(open.contains(&"open-both".to_string()) && open.contains(&"mine".to_string()));
    assert!(!open.contains(&"stale-todo".to_string()));

    // A second pass has nothing to look up and nothing to do.
    assert!(heal_migrated_leftovers(P, &t, &[], &mut verified, now()).unwrap().is_none());
}

#[test]
fn an_issue_made_local_is_never_archived() {
    let e = env();
    let t = e.tracker();
    migrate(&t, "kept", Column::todo());
    let split = SplitStore::new(P, Box::new(e.tracker()));
    crate::issue_move::move_issue_home_in(
        P,
        &split,
        IssueTrackerBackend::Linear,
        "kept",
        crate::HomeTarget::Local,
    )
    .unwrap();
    assert!(on_board("kept"));

    let mut verified = HashSet::new();
    assert!(heal_migrated_leftovers(P, &t, &[], &mut verified, now()).unwrap().is_none());
    assert!(on_board("kept"));
    assert!(verified.contains("kept"));
}

#[test]
fn archiving_twice_in_a_day_keeps_both_copies_and_their_comments() {
    let _e = env();
    local("dup", "todo", september());
    crate::FileSystemStore::local_half(P).add_comment("dup", "first").unwrap();
    let first = archive_local_issues(P, &["dup".into()], now()).unwrap().unwrap();
    local("dup", "todo", september());
    let second = archive_local_issues(P, &["dup".into(), "absent".into()], now()).unwrap().unwrap();
    assert_eq!(second.ids, ["dup"]);
    assert!(first.dir.join("dup.md").exists() && first.dir.join("dup-2.md").exists());
    assert!(first.dir.join("comments/dup").is_dir());
    assert!(!crate::project_dir(P).unwrap().join("comments/dup").exists());
    assert!(archive_local_issues(P, &["absent".into()], now()).unwrap().is_none());
}
