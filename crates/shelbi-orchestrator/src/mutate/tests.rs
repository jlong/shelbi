//! Behavioral tests for [`apply`] against a real filesystem issue store. The
//! per-piece unit tests live next to their code (`start.rs`, `add_edit.rs`); the
//! daemon concurrency machinery (queue, broadcast, finish-if-client-leaves) is
//! tested end-to-end in `shelbi-cli/tests/control_socket.rs`.

use std::path::PathBuf;

use chrono::Utc;
use shelbi_core::{Column, Issue};
use shelbi_proto::control::{AddSpec, EditSpec, MutationKind, Stream};

use super::*;

/// A short-lived `SHELBI_HOME` with a minimal filesystem project `p`.
fn fresh_home() -> PathBuf {
    let p = std::env::temp_dir().join(format!(
        "shelbi-mutate-test-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    // Route the per-project path through the crate helper rather than
    // hand-building `p.join("projects")` — the callsite-scan guard in
    // `shelbi-state` forbids the raw literal. `projects_dir()` resolves
    // `SHELBI_HOME`, so pin it to this home first (callers re-set it to
    // the same path immediately after).
    std::env::set_var("SHELBI_HOME", &p);
    let projects = shelbi_state::projects_dir().unwrap();
    std::fs::create_dir_all(&projects).unwrap();
    std::fs::write(
        projects.join("p.yaml"),
        "name: p\nrepo: /tmp/p\ndefault_branch: main\n\
         orchestrator:\n  runner: claude\n\
         agent_runners:\n  claude:\n    command: claude\n    flags: []\n\
         machines:\n  - name: local\n    kind: local\n    work_dir: /tmp/p\n\
         workspaces:\n  - { name: dev, machine: local, runner: claude }\n",
    )
    .unwrap();
    p
}

fn task(column: Column, id: &str) -> Issue {
    let now = Utc::now();
    Issue {
        id: id.into(),
        title: id.replace('-', " "),
        column,
        priority: 0,
        assigned_to: None,
        workflow: None,
        branch: None,
        pr: None,
        depends_on: Vec::new(),
        prefers_machine: None,
        zen: None,
        launch: None,
        created_at: now,
        updated_at: now,
        params: std::collections::BTreeMap::new(),
    }
}

fn events_log() -> String {
    std::fs::read_to_string(shelbi_state::events_log_path().unwrap()).unwrap_or_default()
}

#[test]
fn apply_move_writes_status_and_event() {
    let _g = crate::test_lock::acquire();
    let home = fresh_home();
    std::env::set_var("SHELBI_HOME", &home);

    shelbi_state::save_task("p", &task(Column::backlog(), "t"), "body").unwrap();

    let mut sink = RecordingSink::default();
    let mut recheck = no_recheck();
    let note = apply(
        "p",
        "t",
        &MutationKind::Move {
            to: "todo".into(),
            reason: None,
            skip_transition_actions: false,
        },
        &mut sink,
        &mut recheck,
    )
    .unwrap();

    assert_eq!(shelbi_state::load_task("p", "t").unwrap().task.column, Column::todo());
    assert_eq!(note.status, "todo");
    assert!(
        sink.lines
            .iter()
            .any(|(s, t)| *s == Stream::Stdout && t == "✓ t → todo"),
        "stdout lines: {:?}",
        sink.lines
    );
    assert!(events_log().contains(" backlog -> todo "), "{}", events_log());

    std::env::remove_var("SHELBI_HOME");
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn apply_move_aborts_before_writing_when_the_recheck_reports_stale() {
    // Criterion: the state is rechecked immediately before the irreversible
    // step. A recheck that reports the issue moved on must abort the move with
    // no state change.
    let _g = crate::test_lock::acquire();
    let home = fresh_home();
    std::env::set_var("SHELBI_HOME", &home);

    shelbi_state::save_task("p", &task(Column::backlog(), "t"), "body").unwrap();

    let mut sink = RecordingSink::default();
    let mut recheck = || {
        Err(MutateError::Stale {
            expected: ExpectedState {
                status: "backlog".into(),
                updated_at: "x".into(),
            },
            actual: ExpectedState {
                status: "todo".into(),
                updated_at: "y".into(),
            },
        })
    };
    let err = apply(
        "p",
        "t",
        &MutationKind::Move {
            to: "todo".into(),
            reason: None,
            skip_transition_actions: false,
        },
        &mut sink,
        &mut recheck,
    )
    .unwrap_err();
    assert!(matches!(err, MutateError::Stale { .. }));
    // Nothing moved.
    assert_eq!(
        shelbi_state::load_task("p", "t").unwrap().task.column,
        Column::backlog()
    );

    std::env::remove_var("SHELBI_HOME");
    let _ = std::fs::remove_dir_all(&home);
}

fn column_ids(column: Column) -> Vec<String> {
    issue_store("p")
        .unwrap()
        .list_in_status(&column)
        .unwrap()
        .into_iter()
        .map(|tf| tf.task.id)
        .collect()
}

#[test]
fn apply_prioritize_lands_the_issue_at_the_slot_and_shifts_the_rest() {
    let _g = crate::test_lock::acquire();
    let home = fresh_home();
    std::env::set_var("SHELBI_HOME", &home);
    for (i, id) in ["a", "b", "c", "d"].iter().enumerate() {
        let mut t = task(Column::todo(), id);
        t.priority = i as u32;
        shelbi_state::save_task("p", &t, "").unwrap();
    }

    let mut sink = RecordingSink::default();
    let mut recheck = no_recheck();
    let note = apply(
        "p",
        "d",
        &MutationKind::Prioritize { position: 1 },
        &mut sink,
        &mut recheck,
    )
    .unwrap();

    assert_eq!(column_ids(Column::todo()), ["a", "d", "b", "c"]);
    assert_eq!(note.verb, "prioritize");
    assert_eq!(note.status, "todo");
    assert!(
        sink.lines
            .iter()
            .any(|(s, t)| *s == Stream::Stdout && t == "✓ d now at slot 1 in todo"),
        "stdout lines: {:?}",
        sink.lines
    );

    // A slot past the end clamps to the bottom, like `issue prio --set`.
    apply(
        "p",
        "a",
        &MutationKind::Prioritize { position: 99 },
        &mut sink,
        &mut recheck,
    )
    .unwrap();
    assert_eq!(column_ids(Column::todo()), ["d", "b", "c", "a"]);

    std::env::remove_var("SHELBI_HOME");
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn apply_add_lands_at_the_end_by_default_and_at_the_top_when_asked() {
    let _g = crate::test_lock::acquire();
    let home = fresh_home();
    std::env::set_var("SHELBI_HOME", &home);
    for (i, id) in ["a", "b"].iter().enumerate() {
        let mut t = task(Column::todo(), id);
        t.priority = i as u32;
        shelbi_state::save_task("p", &t, "").unwrap();
    }
    let add = |id: &str, top: bool| {
        MutationKind::Add(Box::new(AddSpec {
            title: id.to_uppercase(),
            id: Some(id.into()),
            status: "todo".into(),
            body: Some(format!("{id} body")),
            depends_on: vec![],
            prefers_machine: None,
            workflow: None,
            branch: None,
            top,
            tracked: None,
            reason: None,
            review_path: None,
            rule_ask: Default::default(),
        }))
    };

    let mut sink = RecordingSink::default();
    let note = apply("p", "", &add("end", false), &mut sink, &mut no_recheck()).unwrap();
    assert_eq!(note.id, "end", "the note names the created issue");
    assert_eq!(column_ids(Column::todo()), ["a", "b", "end"]);

    apply("p", "", &add("first", true), &mut sink, &mut no_recheck()).unwrap();
    assert_eq!(column_ids(Column::todo()), ["first", "a", "b", "end"]);
    assert_eq!(shelbi_state::load_task("p", "first").unwrap().body.trim(), "first body");
    assert!(
        sink.lines.iter().any(|(_, t)| t == "✓ first created in todo (top of the queue)"),
        "stdout lines: {:?}",
        sink.lines
    );

    std::env::remove_var("SHELBI_HOME");
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn apply_prioritize_aborts_without_reordering_when_the_recheck_reports_stale() {
    let _g = crate::test_lock::acquire();
    let home = fresh_home();
    std::env::set_var("SHELBI_HOME", &home);
    for (i, id) in ["a", "b"].iter().enumerate() {
        let mut t = task(Column::todo(), id);
        t.priority = i as u32;
        shelbi_state::save_task("p", &t, "").unwrap();
    }

    let mut sink = RecordingSink::default();
    let stale = ExpectedState {
        status: "todo".into(),
        updated_at: "x".into(),
    };
    let mut recheck = || {
        Err(MutateError::Stale {
            expected: stale.clone(),
            actual: stale.clone(),
        })
    };
    let err = apply(
        "p",
        "b",
        &MutationKind::Prioritize { position: 0 },
        &mut sink,
        &mut recheck,
    )
    .unwrap_err();
    assert!(matches!(err, MutateError::Stale { .. }));
    assert_eq!(column_ids(Column::todo()), ["a", "b"]);

    std::env::remove_var("SHELBI_HOME");
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn apply_delete_removes_the_issue_and_closes_the_gap_in_its_column() {
    let _g = crate::test_lock::acquire();
    let home = fresh_home();
    std::env::set_var("SHELBI_HOME", &home);
    for (i, id) in ["a", "b", "c"].iter().enumerate() {
        let mut t = task(Column::todo(), id);
        t.priority = i as u32;
        shelbi_state::save_task("p", &t, "").unwrap();
    }

    let mut sink = RecordingSink::default();
    let note = apply("p", "b", &MutationKind::Delete, &mut sink, &mut no_recheck()).unwrap();

    assert_eq!(note.verb, "delete");
    assert_eq!(note.status, "", "the note re-reads an issue that is gone");
    assert_eq!(column_ids(Column::todo()), ["a", "c"]);
    let store = issue_store("p").unwrap();
    assert!(store.get("b").unwrap().is_none());
    let prios: Vec<u32> = store
        .list_in_status(&Column::todo())
        .unwrap()
        .into_iter()
        .map(|tf| tf.task.priority)
        .collect();
    assert_eq!(prios, [0, 1], "the column is renumbered, as `issue rm` does");
    assert!(
        sink.lines.iter().any(|(s, t)| *s == Stream::Stdout && t == "✓ b deleted"),
        "stdout lines: {:?}",
        sink.lines
    );

    // A missing issue says so, the CLI's message.
    let err = apply("p", "b", &MutationKind::Delete, &mut sink, &mut no_recheck()).unwrap_err();
    assert_eq!(err.to_string(), "issue `b` not found");

    std::env::remove_var("SHELBI_HOME");
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn apply_delete_keeps_the_issue_when_the_recheck_reports_stale() {
    let _g = crate::test_lock::acquire();
    let home = fresh_home();
    std::env::set_var("SHELBI_HOME", &home);
    shelbi_state::save_task("p", &task(Column::todo(), "a"), "").unwrap();

    let stale = ExpectedState {
        status: "todo".into(),
        updated_at: "x".into(),
    };
    let mut recheck = || {
        Err(MutateError::Stale {
            expected: stale.clone(),
            actual: stale.clone(),
        })
    };
    let mut sink = RecordingSink::default();
    let err = apply("p", "a", &MutationKind::Delete, &mut sink, &mut recheck).unwrap_err();
    assert!(matches!(err, MutateError::Stale { .. }));
    assert_eq!(column_ids(Column::todo()), ["a"]);

    std::env::remove_var("SHELBI_HOME");
    let _ = std::fs::remove_dir_all(&home);
}

/// Write a second project `g` into the current `SHELBI_HOME` whose board is the
/// GitHub (remote) backend, so a test can exercise the remote-vs-local branch of
/// [`is_stale_change`]. The YAML otherwise mirrors `fresh_home`'s project `p`.
fn write_github_project() {
    let projects = shelbi_state::projects_dir().unwrap();
    std::fs::write(
        projects.join("g.yaml"),
        "name: g\nrepo: /tmp/g\ndefault_branch: main\n\
         orchestrator:\n  runner: claude\n\
         agent_runners:\n  claude:\n    command: claude\n    flags: []\n\
         machines:\n  - name: local\n    kind: local\n    work_dir: /tmp/g\n\
         workspaces:\n  - { name: dev, machine: local, runner: claude }\n\
         issue_tracker:\n  backend: github\n  github:\n    repo: owner/repo\n",
    )
    .unwrap();
}

fn at(status: &str, updated_at: &str) -> ExpectedState {
    ExpectedState {
        status: status.into(),
        updated_at: updated_at.into(),
    }
}

#[test]
fn is_stale_change_ignores_a_self_write_rev_bump_on_a_remote_board() {
    // The bug: `issue move <id> --to todo` then `issue start <id>` on a
    // GitHub-backed board. The move's write-back bumps `updated_at` ~15-30s
    // after the command returns, so `start` sees the same status at a newer
    // revision. That self-write must NOT read as a conflict.
    //
    // But on a LOCAL board the revision is a reliable token, so the same
    // same-status bump there IS stale; and a real status change is stale on
    // either backend.
    let _g = crate::test_lock::acquire();
    let home = fresh_home();
    std::env::set_var("SHELBI_HOME", &home);
    write_github_project();

    let rev_a = "2026-10-13T01:48:25+00:00";
    let rev_b = "2026-10-13T01:48:53+00:00";

    // Remote (GitHub) board: a same-status revision bump is a self-write, not
    // a conflict — `issue start` right after `issue move` succeeds.
    assert!(
        !is_stale_change("g", "t", &at("todo", rev_a), &at("todo", rev_b)),
        "a same-status rev bump on a remote board must not read as stale"
    );
    // Identical state is never stale.
    assert!(!is_stale_change("g", "t", &at("todo", rev_a), &at("todo", rev_a)));
    // A real concurrent status change still raises the conflict on a remote
    // board (someone else moved the card).
    assert!(
        is_stale_change("g", "t", &at("todo", rev_a), &at("in_progress", rev_b)),
        "a concurrent status change on a remote board must read as stale"
    );

    // Local (filesystem) board: the revision is authoritative, so a
    // same-status bump IS a real change and reads as stale (no regression).
    assert!(
        is_stale_change("p", "t", &at("todo", rev_a), &at("todo", rev_b)),
        "a rev bump on a local board must still read as stale"
    );
    assert!(!is_stale_change("p", "t", &at("todo", rev_a), &at("todo", rev_a)));
    assert!(is_stale_change("p", "t", &at("todo", rev_a), &at("in_progress", rev_a)));

    // A tracker project's local issue (its `tasks/<id>.md` exists) is a file
    // like any filesystem board's: its revision is authoritative too.
    std::fs::create_dir_all(shelbi_state::project_dir("g").unwrap()).unwrap();
    shelbi_state::save_task("g", &task(Column::todo(), "local-one"), "").unwrap();
    assert!(
        is_stale_change("g", "local-one", &at("todo", rev_a), &at("todo", rev_b)),
        "a rev bump on a local issue in a tracker project reads as stale"
    );
    assert!(!is_stale_change("g", "t", &at("todo", rev_a), &at("todo", rev_b)));

    std::env::remove_var("SHELBI_HOME");
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn apply_add_writes_a_creation_line_in_every_status_with_the_clients_reason() {
    let _g = crate::test_lock::acquire();
    let home = fresh_home();
    std::env::set_var("SHELBI_HOME", &home);

    // Into `todo` (ready): emits a creation/wake event.
    let mut sink = RecordingSink::default();
    let mut recheck = no_recheck();
    apply(
        "p",
        "",
        &MutationKind::Add(Box::new(AddSpec {
            title: "Wake me".into(),
            id: Some("w".into()),
            status: "todo".into(),
            body: None,
            depends_on: vec![],
            prefers_machine: None,
            workflow: None,
            branch: None,
            top: false,
            tracked: None,
            reason: None,
            review_path: None,
            rule_ask: Default::default(),
        })),
        &mut sink,
        &mut recheck,
    )
    .unwrap();
    let line = |id: &str| {
        events_log()
            .lines()
            .find(|l| l.contains(&format!(" task={id} ")))
            .map(str::to_string)
            .unwrap_or_else(|| panic!("no creation line for {id}: {}", events_log()))
    };
    assert!(line("w").contains(" todo -> todo reason=user:cli:add "), "{}", line("w"));

    // Into `backlog` from the app: a creation line too, which is what wakes a
    // Zen scan and keeps the poller's reconcile from reporting the card again
    // as an adoption. It carries the reason the client sent.
    apply(
        "p",
        "",
        &MutationKind::Add(Box::new(AddSpec {
            title: "Triage me".into(),
            id: Some("q".into()),
            status: "backlog".into(),
            body: None,
            depends_on: vec![],
            prefers_machine: None,
            workflow: None,
            branch: None,
            top: false,
            tracked: None,
            reason: Some("user:app:add".into()),
            review_path: None,
            rule_ask: Default::default(),
        })),
        &mut sink,
        &mut no_recheck(),
    )
    .unwrap();
    let q = line("q");
    assert!(q.contains(" backlog -> backlog reason=user:app:add "), "{q}");
    assert!(q.contains(" from_category=backlog to_category=backlog"), "{q}");
    assert_eq!(
        shelbi_state::latest_task_transition_targets("p").unwrap().get("q"),
        Some(&Column::backlog()),
        "the poller's hub-vs-external check sees the add"
    );
    assert_eq!(shelbi_state::load_task("p", "q").unwrap().task.column, Column::backlog());

    std::env::remove_var("SHELBI_HOME");
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn apply_add_top_into_a_non_default_status_lands_at_slot_zero() {
    let _g = crate::test_lock::acquire();
    let home = fresh_home();
    std::env::set_var("SHELBI_HOME", &home);

    // Two cards already queued in `todo` (a ready status, not the default
    // `backlog` an add lands in).
    let mut a = task(Column::todo(), "a");
    a.priority = 0;
    let mut b = task(Column::todo(), "b");
    b.priority = 1;
    shelbi_state::save_task("p", &a, "body").unwrap();
    shelbi_state::save_task("p", &b, "body").unwrap();

    let mut sink = RecordingSink::default();
    apply(
        "p",
        "",
        &MutationKind::Add(Box::new(AddSpec {
            title: "Show a toast".into(),
            id: Some("editor-launch-toast".into()),
            status: "todo".into(),
            body: Some("body".into()),
            depends_on: vec![],
            prefers_machine: None,
            workflow: None,
            branch: None,
            top: true,
            tracked: None,
            reason: None,
            review_path: None,
            rule_ask: Default::default(),
        })),
        &mut sink,
        &mut no_recheck(),
    )
    .expect("add --status todo --top succeeds");

    let order: Vec<String> = shelbi_state::list_column("p", Column::todo())
        .unwrap()
        .into_iter()
        .map(|tf| tf.task.id)
        .collect();
    assert_eq!(order, ["editor-launch-toast", "a", "b"], "--top lands at slot 0");
    assert!(
        sink.lines.iter().any(|(_, l)| l.contains("top of the queue")),
        "reports the top placement: {:?}",
        sink.lines
    );

    std::env::remove_var("SHELBI_HOME");
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn null_and_recording_sinks_route_streams() {
    let mut rec = RecordingSink::default();
    rec.out("hello");
    rec.warn("warning: oops");
    assert_eq!(rec.lines, vec![
        (Stream::Stdout, "hello".to_string()),
        (Stream::Stderr, "warning: oops".to_string()),
    ]);
    let mut null = NullSink;
    null.out("ignored");
}

// --- `workspace_busy_with_other` (the #1494 supplant-release guard) ---------
//
// Ported from `shelbi-cli`'s `commands/issue.rs` when the dispatch logic moved
// into this crate. The guard decides whether a dispatch may tear down the
// card's prior assignee: it releases only a workspace still on THIS card (or
// idle), never one re-dispatched to another issue.

/// Write a **GitHub-backed** project `name` into the current `SHELBI_HOME`, so
/// `backend.is_remote()` is true and the guard reads from the local assignment
/// overlay rather than the frontmatter board. Callers set `SHELBI_HOME` under
/// the test lock before calling, so route the per-project path through the
/// crate helper rather than hand-building `home.join("projects")` — the
/// callsite-scan guard in `shelbi-state` forbids the raw literal.
fn write_github_project_yaml(name: &str) {
    let projects = shelbi_state::projects_dir().unwrap();
    std::fs::create_dir_all(&projects).unwrap();
    std::fs::write(
        projects.join(format!("{name}.yaml")),
        format!(
            r#"name: {name}
repo: /tmp/{name}
default_branch: main
issue_tracker:
  backend: github
  github:
    repo: owner/repo
orchestrator:
  runner: claude
agent_runners:
  claude:
    command: claude
    flags: []
machines:
  - name: local
    kind: local
    work_dir: /tmp/{name}
workspaces:
  - {{ name: dev, machine: local, runner: claude }}
"#
        ),
    )
    .unwrap();
}

fn task_assigned(id: &str, column: Column, ws: &str) -> Issue {
    Issue {
        assigned_to: Some(ws.to_string()),
        ..task(column, id)
    }
}

fn issue_file(t: Issue) -> shelbi_state::IssueFile {
    shelbi_state::IssueFile {
        task: t,
        body: String::new(),
        tracker_assignees: Vec::new(),
        home: shelbi_state::IssueHome::Local,
    }
}

/// Seed a fresh, current daemon index for the `gh` project (repo identity
/// stamped so every reader accepts it).
fn write_gh_index(board: Vec<shelbi_state::IssueFile>) {
    let mut idx = shelbi_state::BoardIndex::fresh(board);
    idx.repo = Some(shelbi_state::github_board_repo("owner/repo"));
    shelbi_state::write_board_index("gh", &idx).unwrap();
}

/// Seed a **stale** daemon index for the `gh` project — the identity still
/// matches (so the file serves) but `stale` is flagged, so `read_board` maps it
/// to [`shelbi_state::BoardState::Stale`]. Models a parked/dead daemon whose
/// last-published board has aged out, the shape of the 2026-10-04 incident.
fn write_gh_index_stale(board: Vec<shelbi_state::IssueFile>) {
    let mut idx = shelbi_state::BoardIndex::fresh(board);
    idx.repo = Some(shelbi_state::github_board_repo("owner/repo"));
    idx.stale = true;
    shelbi_state::write_board_index("gh", &idx).unwrap();
}

/// The supplant guard's core case: a dispatch must NOT tear down the prior
/// assignee once that workspace has been re-dispatched to a *different* issue.
/// `workspace_busy_with_other` surfaces that other issue so the release block
/// takes the `skipped` branch — leaving the live worker and its issue untouched
/// — instead of killing it mid-task. The decision is read from the local
/// assignment overlay (authoritative routing), with the open board confirming
/// the routed card is still non-terminal.
#[test]
fn workspace_busy_with_other_reports_a_different_active_issue() {
    let _g = crate::test_lock::acquire();
    let home = fresh_home();
    std::env::set_var("SHELBI_HOME", &home);
    write_github_project_yaml("gh");

    // `alpha` was the prior assignee of `handed-off`, but is now routed to
    // `other-task` in the local overlay, and that card is still open.
    shelbi_state::set_task_assignment("gh", "other-task", Some("alpha")).unwrap();
    write_gh_index(vec![issue_file(task_assigned(
        "other-task",
        Column::in_progress(),
        "alpha",
    ))]);

    let busy = workspace_busy_with_other("gh", "alpha", "handed-off")
        .unwrap()
        .expect("alpha is active on a different issue");
    assert_eq!(busy.id, "other-task");

    std::env::remove_var("SHELBI_HOME");
    let _ = std::fs::remove_dir_all(&home);
}

/// A workspace serving a `review`-column task on a different issue is just as
/// busy as one holding an `in_progress` card — the guard counts any open routed
/// issue regardless of column, so a dispatch never tears down a review slot
/// serving an unrelated card.
#[test]
fn workspace_busy_with_other_counts_a_review_slot() {
    let _g = crate::test_lock::acquire();
    let home = fresh_home();
    std::env::set_var("SHELBI_HOME", &home);
    write_github_project_yaml("gh");
    shelbi_state::set_task_assignment("gh", "under-review", Some("alpha")).unwrap();
    write_gh_index(vec![issue_file(task_assigned(
        "under-review",
        Column::review(),
        "alpha",
    ))]);

    let busy = workspace_busy_with_other("gh", "alpha", "handed-off")
        .unwrap()
        .expect("alpha is serving a review on a different issue");
    assert_eq!(busy.id, "under-review");

    std::env::remove_var("SHELBI_HOME");
    let _ = std::fs::remove_dir_all(&home);
}

/// The two release-fires cases: the prior assignee is still on THIS card (the
/// original gate-to-gate move the release was written for) or has gone idle.
/// Both yield `None`, so the release proceeds — a real teardown when a pane is
/// up, a no-op when idle. The card being dispatched is excluded by id, so an
/// overlay marker that still points at it never reads as "busy elsewhere".
#[test]
fn workspace_busy_with_other_none_when_on_this_card_or_idle() {
    let _g = crate::test_lock::acquire();
    let home = fresh_home();
    std::env::set_var("SHELBI_HOME", &home);
    write_github_project_yaml("gh");

    // Still on this card: the overlay routes `handed-off` to alpha and nothing
    // else. (The gate-to-gate case — alpha is released.)
    shelbi_state::set_task_assignment("gh", "handed-off", Some("alpha")).unwrap();
    write_gh_index(vec![issue_file(task_assigned(
        "handed-off",
        Column::in_progress(),
        "alpha",
    ))]);
    assert!(
        workspace_busy_with_other("gh", "alpha", "handed-off")
            .unwrap()
            .is_none(),
        "the card being dispatched is excluded, so the prior assignee reads as free"
    );

    // Idle: the overlay routes nothing to alpha at all.
    shelbi_state::set_task_assignment("gh", "handed-off", None).unwrap();
    write_gh_index(Vec::new());
    assert!(
        workspace_busy_with_other("gh", "alpha", "handed-off")
            .unwrap()
            .is_none(),
        "an idle prior assignee has no other active issue"
    );

    std::env::remove_var("SHELBI_HOME");
    let _ = std::fs::remove_dir_all(&home);
}

/// The incident shape (2026-10-04), the reason the first pass was reworked: the
/// prior assignee A was re-dispatched to another card *after* the last board
/// refresh, and the daemon then died, so the published index is **stale** and
/// still lists that card in `todo`. Reading occupancy from the index alone (its
/// old `in_progress`/`review` filter) read A as idle and killed its live worker.
/// Deciding from the local overlay — authoritative and never lagged — surfaces
/// the routed card from a stale index all the same, so the release is skipped
/// and A's pane is left alone.
#[test]
fn workspace_busy_with_other_reads_the_overlay_past_a_stale_index() {
    let _g = crate::test_lock::acquire();
    let home = fresh_home();
    std::env::set_var("SHELBI_HOME", &home);
    write_github_project_yaml("gh");

    // Local overlay (authoritative) routes `other-task` to alpha.
    shelbi_state::set_task_assignment("gh", "other-task", Some("alpha")).unwrap();
    // The published index is stale and still shows `other-task` in `todo` — the
    // exact state the old guard misread as "alpha is idle".
    write_gh_index_stale(vec![issue_file(task_assigned(
        "other-task",
        Column::todo(),
        "alpha",
    ))]);

    let busy = workspace_busy_with_other("gh", "alpha", "handed-off")
        .unwrap()
        .expect("alpha is routed to another open issue, even from a stale index");
    assert_eq!(
        busy.id, "other-task",
        "a todo card from a stale index still counts — the release must be skipped"
    );

    std::env::remove_var("SHELBI_HOME");
    let _ = std::fs::remove_dir_all(&home);
}

/// The overlay can retain a marker for a card that has since gone terminal (its
/// merge cleared the column but not the marker). A `Warm` board is the current
/// open-only set, so a routed id absent from it is confirmed terminal and the
/// prior assignee reads as free — the release proceeds rather than being blocked
/// forever by a lingering marker.
#[test]
fn workspace_busy_with_other_frees_a_terminal_marker_against_a_warm_board() {
    let _g = crate::test_lock::acquire();
    let home = fresh_home();
    std::env::set_var("SHELBI_HOME", &home);
    write_github_project_yaml("gh");

    // Overlay still routes `done-task` to alpha, but the card has closed and the
    // warm index no longer lists it.
    shelbi_state::set_task_assignment("gh", "done-task", Some("alpha")).unwrap();
    write_gh_index(Vec::new());

    assert!(
        workspace_busy_with_other("gh", "alpha", "handed-off")
            .unwrap()
            .is_none(),
        "a routed id absent from a warm (open-only) board is terminal — alpha is free"
    );

    std::env::remove_var("SHELBI_HOME");
    let _ = std::fs::remove_dir_all(&home);
}

/// When the overlay routes another issue to A but the board **isn't warm**
/// (stale/cold/unreachable) and doesn't list that id, we can't prove whether it
/// is still active. The guard returns `Err` so the caller errs toward NOT
/// releasing — a possibly-orphaned pane is recoverable; killing an unrelated
/// live worker on a false negative is not.
#[test]
fn workspace_busy_with_other_cant_confirm_on_a_stale_board_missing_the_routed_id() {
    let _g = crate::test_lock::acquire();
    let home = fresh_home();
    std::env::set_var("SHELBI_HOME", &home);
    write_github_project_yaml("gh");

    // Overlay routes `other-task` to alpha, but the stale index doesn't carry it
    // (so presence can't confirm it, and staleness can't deny it either).
    shelbi_state::set_task_assignment("gh", "other-task", Some("alpha")).unwrap();
    write_gh_index_stale(Vec::new());

    assert!(
        workspace_busy_with_other("gh", "alpha", "handed-off").is_err(),
        "an unconfirmable stale board must not authorize a release"
    );

    std::env::remove_var("SHELBI_HOME");
    let _ = std::fs::remove_dir_all(&home);
}

// ---- tracker ownership: `start` on a shared remote tracker -------------------

/// A fake GitHub for project `gh` serving one issue `t` (number 7) assigned to
/// `assignees`, authenticated as `octocat`. The add-assignees POST answers the
/// issue with `octocat` added. Every call is recorded.
fn fake_github_issue(assignees: &[&str]) -> std::sync::Arc<std::sync::Mutex<Vec<String>>> {
    let issue = |logins: &[String]| {
        let assignees: Vec<String> =
            logins.iter().map(|l| format!(r#"{{"login":"{l}"}}"#)).collect();
        format!(
            r#"{{"number":7,"title":"T","body":"","state":"open","assignees":[{}],"labels":[{{"name":"shelbi:id/t"}},{{"name":"shelbi:status/todo"}}],"created_at":"2026-08-01T00:00:00Z","updated_at":"2026-08-02T00:00:00Z"}}"#,
            assignees.join(",")
        )
    };
    // The same issue as a GraphQL node (the single-issue query `get_raw` uses).
    let node = |logins: &[String]| {
        let assignees: Vec<String> =
            logins.iter().map(|l| format!(r#"{{"login":"{l}"}}"#)).collect();
        format!(
            r#"{{"data":{{"rateLimit":{{"remaining":4999}},"repository":{{"issue":{{"number":7,"title":"T","state":"OPEN","stateReason":null,"createdAt":"2026-08-01T00:00:00Z","updatedAt":"2026-08-02T00:00:00Z","body":"","assignees":{{"nodes":[{}]}},"labels":{{"nodes":[{{"name":"shelbi:id/t"}},{{"name":"shelbi:status/todo"}}]}}}}}}}}}}"#,
            assignees.join(",")
        )
    };
    let before: Vec<String> = assignees.iter().map(|s| s.to_string()).collect();
    let mut after = before.clone();
    after.push("octocat".into());
    let before_node = node(&before);
    let (before, after) = (issue(&before), issue(&after));
    let calls = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let rec = calls.clone();
    shelbi_state::set_test_gh_runner(move |args: &[&str]| {
        let joined = args.join(" ");
        rec.lock().unwrap().push(joined.clone());
        if args.contains(&"user") && !joined.contains("repos/") {
            return Ok("octocat\n".to_string());
        }
        if args.contains(&"graphql") && joined.contains("IdSearch") {
            return Ok(
                r#"{"data":{"rateLimit":{"remaining":4999},"search":{"nodes":[{"number":7}]}}}"#
                    .to_string(),
            );
        }
        if args.contains(&"graphql") {
            return Ok(before_node.clone());
        }
        if joined.contains("/assignees") {
            return Ok(after.clone());
        }
        Ok(before.clone())
    });
    calls
}

fn start_t(take: bool) -> (Result<ChangeNote, MutateError>, RecordingSink) {
    let mut sink = RecordingSink::default();
    let mut recheck = no_recheck();
    let out = apply(
        "gh",
        "t",
        &MutationKind::Start {
            workspace: Some("dev".into()),
            branch: None,
            reason: None,
            force: false,
            take,
        },
        &mut sink,
        &mut recheck,
    );
    (out, sink)
}

fn claimed(calls: &std::sync::Arc<std::sync::Mutex<Vec<String>>>) -> bool {
    calls.lock().unwrap().iter().any(|c| c.contains("/assignees"))
}

#[test]
fn start_refuses_an_issue_assigned_to_someone_else() {
    let _g = crate::test_lock::acquire();
    let home = fresh_home();
    std::env::set_var("SHELBI_HOME", &home);
    write_github_project_yaml("gh");
    let calls = fake_github_issue(&["alice"]);

    let err = start_t(false).0.unwrap_err().to_string();
    assert!(err.contains("assigned to @alice"), "{err}");
    assert!(err.contains("--take"), "{err}");
    assert!(!claimed(&calls), "start never claims on its own");
    assert!(!events_log().contains("task=t "), "a refused start moves nothing: {}", events_log());

    shelbi_state::clear_test_gh_runner();
    std::env::remove_var("SHELBI_HOME");
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn start_refuses_an_unassigned_issue() {
    let _g = crate::test_lock::acquire();
    let home = fresh_home();
    std::env::set_var("SHELBI_HOME", &home);
    write_github_project_yaml("gh");
    let calls = fake_github_issue(&[]);

    let err = start_t(false).0.unwrap_err().to_string();
    assert!(err.contains("not assigned to anyone"), "{err}");
    assert!(!claimed(&calls));

    shelbi_state::clear_test_gh_runner();
    std::env::remove_var("SHELBI_HOME");
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn start_passes_the_ownership_gate_for_the_users_own_issue() {
    let _g = crate::test_lock::acquire();
    let home = fresh_home();
    std::env::set_var("SHELBI_HOME", &home);
    write_github_project_yaml("gh");
    let calls = fake_github_issue(&["octocat"]);

    // The launch itself can't run here (no repo, no session), so the start may
    // still fail later; what matters is that it isn't the ownership gate.
    if let Err(e) = start_t(false).0 {
        let e = e.to_string();
        assert!(!e.contains("Shelbi only starts issues assigned to you"), "{e}");
        assert!(!e.contains("login could not be resolved"), "{e}");
    }
    assert!(!claimed(&calls), "an own issue needs no claim");

    shelbi_state::clear_test_gh_runner();
    std::env::remove_var("SHELBI_HOME");
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn start_take_claims_someone_elses_issue_before_starting_it() {
    let _g = crate::test_lock::acquire();
    let home = fresh_home();
    std::env::set_var("SHELBI_HOME", &home);
    write_github_project_yaml("gh");
    let calls = fake_github_issue(&["alice"]);

    let (out, sink) = start_t(true);
    if let Err(e) = &out {
        assert!(!e.to_string().contains("Shelbi only starts issues assigned to you"), "{e}");
    }
    assert!(claimed(&calls), "--take assigns the issue to the user on the tracker: {out:?}");
    assert!(
        sink.lines.iter().any(|(_, l)| l == "✓ took t: assigned to @octocat on the issue tracker"),
        "{:?}",
        sink.lines
    );

    shelbi_state::clear_test_gh_runner();
    std::env::remove_var("SHELBI_HOME");
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn apply_edit_refuses_when_the_text_it_replaces_changed() {
    // An app editor's save names the body / title it replaces. One that
    // differs from what is stored is refused as stale, writing nothing; a
    // match (trailing whitespace aside, which the store folds) saves only the
    // fields sent.
    let _g = crate::test_lock::acquire();
    let home = fresh_home();
    std::env::set_var("SHELBI_HOME", &home);

    let mut t = task(Column::backlog(), "t");
    t.branch = Some("feat/x".into());
    shelbi_state::save_task("p", &t, "agent's body\n").unwrap();
    let edit = |title: Option<&str>, expect_title: Option<&str>, body: Option<&str>, expect_body: Option<&str>| {
        let mut sink = RecordingSink::default();
        let mut recheck = no_recheck();
        apply(
            "p",
            "t",
            &MutationKind::Edit(Box::new(EditSpec {
                title: title.map(str::to_string),
                body_replace: body.map(str::to_string),
                expect_title: expect_title.map(str::to_string),
                expect_body: expect_body.map(str::to_string),
                ..Default::default()
            })),
            &mut sink,
            &mut recheck,
        )
    };

    let err = edit(None, None, Some("mine"), Some("what I read")).unwrap_err();
    assert!(matches!(err, MutateError::Stale { .. }), "{err:?}");
    let err = edit(Some("New"), Some("not the title"), None, None).unwrap_err();
    assert!(matches!(err, MutateError::Stale { .. }), "{err:?}");
    assert_eq!(shelbi_state::load_task("p", "t").unwrap().body, "agent's body\n");

    edit(None, None, Some("mine"), Some("agent's body\n\n")).unwrap();
    let after = shelbi_state::load_task("p", "t").unwrap();
    assert_eq!(after.body, "mine\n");
    assert_eq!(after.task.title, "t", "the title wasn't sent");
    assert_eq!(after.task.branch.as_deref(), Some("feat/x"), "frontmatter untouched");
    edit(Some("New"), Some(" t "), None, None).unwrap();
    assert_eq!(shelbi_state::load_task("p", "t").unwrap().task.title, "New");

    std::env::remove_var("SHELBI_HOME");
    let _ = std::fs::remove_dir_all(&home);
}

/// `EditSpec::frontmatter`, as an editor save and `--param` send it: each key is
/// held to its field's rules, invalid input writes nothing, and only the keys
/// named change.
#[test]
fn apply_edit_changes_frontmatter_by_key() {
    let _g = crate::test_lock::acquire();
    let home = fresh_home();
    std::env::set_var("SHELBI_HOME", &home);

    let mut t = task(Column::backlog(), "t");
    t.branch = Some("feat/x".into());
    t.workflow = Some("old".into());
    t.prefers_machine = Some("m".into());
    t.params.insert("keep".into(), yaml_serde::Value::from(3));
    shelbi_state::save_task("p", &t, "body\n").unwrap();
    shelbi_state::save_task("p", &task(Column::todo(), "dep"), "").unwrap();

    let edit = |pairs: &[(&str, Option<serde_json::Value>)]| {
        let mut sink = RecordingSink::default();
        let mut recheck = no_recheck();
        apply(
            "p",
            "t",
            &MutationKind::Edit(Box::new(EditSpec {
                frontmatter: pairs.iter().map(|(k, v)| (k.to_string(), v.clone())).collect(),
                ..Default::default()
            })),
            &mut sink,
            &mut recheck,
        )
        .map(|_| sink)
    };
    let refused = |pairs: &[(&str, Option<serde_json::Value>)], says: &str| {
        let before = shelbi_state::load_task("p", "t").unwrap().task;
        let err = format!("{:?}", edit(pairs).expect_err("refused"));
        assert!(err.contains(says), "{err}");
        assert_eq!(shelbi_state::load_task("p", "t").unwrap().task, before, "{says}");
    };
    let json = serde_json::Value::from;

    edit(&[
        ("task", Some(json("parent"))),
        ("branch", None),
        ("workflow", None),
        ("prefers_machine", None),
        ("depends_on", Some(serde_json::json!(["dep"]))),
        ("pr", Some(serde_json::json!({"number": 12}))),
        ("zen", Some(serde_json::json!({"checks_only": ["lint"]}))),
        ("launch", Some(serde_json::json!({"model": "opus"}))),
    ])
    .unwrap();
    let after = shelbi_state::load_task("p", "t").unwrap().task;
    assert_eq!(after.param_str("task"), Some("parent"));
    assert_eq!(after.params.get("keep"), Some(&yaml_serde::Value::from(3)));
    assert_eq!(after.branch, None);
    assert_eq!(after.workflow, None);
    assert_eq!(after.prefers_machine, None);
    assert_eq!(after.depends_on, vec!["dep".to_string()]);
    assert_eq!(after.pr.as_ref().map(|p| p.number), Some(12));
    assert_eq!(after.zen.unwrap().checks_only, vec!["lint".to_string()]);
    assert_eq!(after.launch.unwrap().model.as_deref(), Some("opus"));

    let events = events_log();
    assert!(events.contains("depends_on"), "{events}");
    assert!(events.contains("params"), "{events}");

    refused(&[("column", Some(json("done")))], "can't be changed");
    refused(&[("priority", Some(serde_json::json!(4)))], "can't be changed");
    refused(&[("id", Some(json("other")))], "can't be changed");
    refused(&[("workflow", Some(json("no-such-flow")))], "does not exist");
    refused(&[("branch", Some(json("bad branch name")))], "branch");
    refused(&[("depends_on", Some(serde_json::json!(["missing"])))], "missing");
    refused(&[("depends_on", Some(serde_json::json!(["t"])))], "t → t");
    refused(&[("zen", Some(json("not a table")))], "invalid value for `zen`");
    // Valid keys sent alongside an invalid one aren't written either.
    refused(
        &[("task", Some(json("other"))), ("column", Some(json("done")))],
        "can't be changed",
    );

    // A param change that changes nothing isn't an edit.
    let sink = edit(&[("task", Some(json("parent"))), ("unset", None)]).unwrap();
    assert!(format!("{sink:?}").contains("(no change)"), "{sink:?}");

    edit(&[("task", None)]).unwrap();
    assert_eq!(shelbi_state::load_task("p", "t").unwrap().task.param_str("task"), None);

    std::env::remove_var("SHELBI_HOME");
    let _ = std::fs::remove_dir_all(&home);
}

/// The content guard on a GitHub-backed board, where the revision can't tell
/// an app editor's save from a change it hasn't seen: a save whose
/// `expect_body` differs from the issue's body as GitHub has it now is
/// refused before any write; one that matches PATCHes the issue.
#[test]
fn apply_edit_on_github_refuses_a_save_over_a_body_it_hasnt_seen() {
    let _g = crate::test_lock::acquire();
    let home = fresh_home();
    std::env::set_var("SHELBI_HOME", &home);
    write_github_project_yaml("gh");
    let node = r#"{"data":{"rateLimit":{"remaining":4999},"repository":{"issue":{"number":7,"title":"T","state":"OPEN","stateReason":null,"createdAt":"2026-08-01T00:00:00Z","updatedAt":"2026-08-02T00:00:00Z","body":"agent's body","assignees":{"nodes":[]},"labels":{"nodes":[{"name":"shelbi:id/t"},{"name":"shelbi:status/todo"}]}}}}}"#;
    let rest = r#"{"number":7,"title":"T","body":"agent's body","state":"open","assignees":[],"labels":[{"name":"shelbi:id/t"},{"name":"shelbi:status/todo"}],"created_at":"2026-08-01T00:00:00Z","updated_at":"2026-08-02T00:00:00Z"}"#;
    let calls = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let rec = calls.clone();
    shelbi_state::set_test_gh_runner(move |args: &[&str]| {
        let joined = args.join(" ");
        rec.lock().unwrap().push(joined.clone());
        if args.contains(&"graphql") && joined.contains("IdSearch") {
            return Ok(
                r#"{"data":{"rateLimit":{"remaining":4999},"search":{"nodes":[{"number":7}]}}}"#
                    .to_string(),
            );
        }
        if args.contains(&"graphql") {
            return Ok(node.to_string());
        }
        Ok(rest.to_string())
    });
    let patched = |calls: &std::sync::Arc<std::sync::Mutex<Vec<String>>>| {
        calls.lock().unwrap().iter().any(|c| c.contains("PATCH"))
    };
    let edit = |expect_body: &str| {
        let mut sink = RecordingSink::default();
        let mut recheck = no_recheck();
        apply(
            "gh",
            "t",
            &MutationKind::Edit(Box::new(EditSpec {
                body_replace: Some("mine".into()),
                expect_body: Some(expect_body.into()),
                ..Default::default()
            })),
            &mut sink,
            &mut recheck,
        )
    };

    let err = edit("what the editor read").unwrap_err();
    assert!(matches!(err, MutateError::Stale { .. }), "{err:?}");
    assert!(!patched(&calls), "a refused save writes nothing");

    let _ = edit("agent's body\n");
    assert!(patched(&calls), "a save over the body it read goes to GitHub");

    shelbi_state::clear_test_gh_runner();
    std::env::remove_var("SHELBI_HOME");
    let _ = std::fs::remove_dir_all(&home);
}

/// A body that opens with (and holds) `---` rules, the shape that looks like a
/// frontmatter fence: the one the 2026-11-27 `docs` save carried.
const RULED_BODY: &str =
    "---\n\n**Hold in review for John to check before merging**\n\n---\n\nUmbrella for the Documentation.\n\n---\n\n## Subtasks\n";

fn edit_body(project: &str, body: &str, expect_body: Option<&str>) -> Result<ChangeNote, MutateError> {
    let mut sink = RecordingSink::default();
    let mut recheck = no_recheck();
    apply(
        project,
        "t",
        &MutationKind::Edit(Box::new(EditSpec {
            body_replace: Some(body.into()),
            expect_body: expect_body.map(str::to_string),
            ..Default::default()
        })),
        &mut sink,
        &mut recheck,
    )
}

/// `---` rules at the top of a body and inside it are body text on a
/// filesystem board, never a frontmatter fence: they round-trip byte for byte
/// through the edit and every read, and an edit to the same text is no edit.
#[test]
fn apply_edit_keeps_a_body_of_rules_byte_for_byte_on_the_filesystem() {
    let _g = crate::test_lock::acquire();
    let home = fresh_home();
    std::env::set_var("SHELBI_HOME", &home);

    let mut t = task(Column::backlog(), "t");
    t.branch = Some("feat/x".into());
    shelbi_state::save_task("p", &t, "Umbrella for the Documentation.\n").unwrap();

    edit_body("p", RULED_BODY, Some("Umbrella for the Documentation.\n")).unwrap();
    let after = shelbi_state::load_task("p", "t").unwrap();
    assert_eq!(after.body, RULED_BODY);
    assert_eq!(after.task.branch.as_deref(), Some("feat/x"), "the frontmatter is the file's own");
    let store = shelbi_state::issue_store_for("p").unwrap();
    assert_eq!(store.get("t").unwrap().unwrap().body, RULED_BODY);
    assert_eq!(store.list().unwrap()[0].body, RULED_BODY);
    let edited = |log: &str| log.lines().filter(|l| l.contains("task=t edited")).count();
    assert_eq!(edited(&events_log()), 1, "{}", events_log());

    // The same text again changes nothing, so it isn't reported as an edit.
    edit_body("p", RULED_BODY, Some(RULED_BODY)).unwrap();
    assert_eq!(edited(&events_log()), 1, "{}", events_log());

    std::env::remove_var("SHELBI_HOME");
    let _ = std::fs::remove_dir_all(&home);
}

/// A fake GitHub holding issue #7 (`t`). With `keeps_writes` a body PATCH is
/// stored and every later read returns it; without, GitHub answers the PATCH
/// and keeps the body it had. Returns the body GitHub holds.
fn github_body_fake(body: &str, keeps_writes: bool) -> std::sync::Arc<std::sync::Mutex<String>> {
    let stored = std::sync::Arc::new(std::sync::Mutex::new(body.to_string()));
    let held = stored.clone();
    shelbi_state::set_test_gh_runner(move |args: &[&str]| {
        let joined = args.join(" ");
        if joined.contains("-X PATCH") {
            if let Some(new) = args.iter().find_map(|a| a.strip_prefix("body=")) {
                if keeps_writes {
                    *held.lock().unwrap() = new.to_string();
                }
            }
        }
        let body = held.lock().unwrap().clone();
        let labels = serde_json::json!([{"name": "shelbi:id/t"}, {"name": "shelbi:status/todo"}]);
        if args.contains(&"graphql") && joined.contains("IdSearch") {
            return Ok(r#"{"data":{"rateLimit":{"remaining":4999},"search":{"nodes":[{"number":7}]}}}"#.to_string());
        }
        if args.contains(&"graphql") {
            return Ok(serde_json::json!({"data": {"rateLimit": {"remaining": 4999}, "repository": {"issue": {
                "number": 7, "title": "T", "state": "OPEN", "stateReason": null,
                "createdAt": "2026-08-01T00:00:00Z", "updatedAt": "2026-08-02T00:00:00Z",
                "body": body, "assignees": {"nodes": []}, "labels": {"nodes": labels},
            }}}})
            .to_string());
        }
        Ok(serde_json::json!({
            "number": 7, "title": "T", "body": body, "state": "open", "assignees": [], "labels": labels,
            "created_at": "2026-08-01T00:00:00Z", "updated_at": "2026-08-02T00:00:00Z",
        })
        .to_string())
    });
    stored
}

/// The same body on a GitHub board: the PATCH carries it whole, GitHub's copy
/// and the read back match it byte for byte, and the save reports one edit.
#[test]
fn apply_edit_keeps_a_body_of_rules_byte_for_byte_on_github() {
    let _g = crate::test_lock::acquire();
    let home = fresh_home();
    std::env::set_var("SHELBI_HOME", &home);
    write_github_project_yaml("gh");
    let stored = github_body_fake("Umbrella for the Documentation.", true);

    edit_body("gh", RULED_BODY, Some("Umbrella for the Documentation.")).unwrap();
    assert_eq!(*stored.lock().unwrap(), RULED_BODY, "GitHub got the body as typed");
    let store = shelbi_state::issue_store_for("gh").unwrap();
    // A GitHub body is stored without its final newline.
    assert_eq!(store.get("t").unwrap().unwrap().body, RULED_BODY.trim_end());
    assert!(events_log().contains("task=t edited fields=body"), "{}", events_log());

    shelbi_state::clear_test_gh_runner();
    std::env::remove_var("SHELBI_HOME");
    let _ = std::fs::remove_dir_all(&home);
}

/// A tracker that answers a write and keeps the body it had (the 2026-11-27
/// `docs` save: `edited` on `events.log`, GitHub unchanged): the edit is refused
/// with the reason, and nothing is reported as edited.
#[test]
fn apply_edit_refuses_a_body_the_tracker_did_not_keep() {
    let _g = crate::test_lock::acquire();
    let home = fresh_home();
    std::env::set_var("SHELBI_HOME", &home);
    write_github_project_yaml("gh");
    let stored = github_body_fake("Umbrella for the Documentation.", false);

    let err = edit_body("gh", RULED_BODY, Some("Umbrella for the Documentation.")).unwrap_err();
    assert!(matches!(err, MutateError::Backend(_)), "{err:?}");
    assert_eq!(
        err.to_string(),
        "the issue tracker didn't keep the description as sent: it still has the old one"
    );
    assert_eq!(*stored.lock().unwrap(), "Umbrella for the Documentation.");
    assert!(!events_log().contains("task=t edited"), "{}", events_log());

    shelbi_state::clear_test_gh_runner();
    std::env::remove_var("SHELBI_HOME");
    let _ = std::fs::remove_dir_all(&home);
}

// --- `ensure_workspace_dispatchable` (the dispatch guard) --------------------
//
// Moved from `shelbi-cli`'s `commands/issue.rs` when its duplicate of this guard
// was removed, and extended to the slots the literal `in_progress` check missed.

/// Declare an `adversarial-review` agent-owned gate, a renamed primary active
/// status (`coding`) and a renamed handoff (`signoff`) as `project`'s workflow.
fn write_gated_workflow(project: &str) {
    let dir = shelbi_state::workflows_dir(project).unwrap();
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("statuses.yaml"),
        r#"
statuses:
  - { id: backlog,            name: Backlog, category: backlog }
  - { id: todo,               name: Todo,    category: ready }
  - { id: coding,             name: Coding,  category: active }
  - { id: adversarial-review, name: Gate,    category: active }
  - { id: signoff,            name: Signoff, category: handoff }
  - { id: done,               name: Done,    category: done }
"#,
    )
    .unwrap();
    std::fs::write(
        dir.join("default.yaml"),
        r#"
name: default
statuses:
  - { id: backlog,            owner: user }
  - { id: todo,               owner: agent, agent: orchestrator }
  - { id: coding,             owner: agent, agent: developer }
  - { id: adversarial-review, owner: agent, agent: adversarial-review }
  - { id: signoff,            owner: user }
  - { id: done,               owner: user }
"#,
    )
    .unwrap();
}

/// A card that finished (its PR merged, moving it to a terminal column
/// out-of-band) was never cleared from `board-snapshot.json`, so the stale entry
/// pinned its workspace as `in_progress`. The guard reads the live daemon index
/// (which drops closed cards) instead, so the stranded entry is inert.
#[test]
fn dispatch_guard_ignores_a_done_card_stranded_in_the_stale_snapshot() {
    let _g = crate::test_lock::acquire();
    let home = fresh_home();
    std::env::set_var("SHELBI_HOME", &home);
    write_github_project_yaml("gh");
    shelbi_state::seed_board_snapshot_for_test(
        "gh",
        &[issue_file(task_assigned("stranded-done", Column::in_progress(), "dev"))],
    );
    shelbi_state::set_task_assignment("gh", "stranded-done", Some("dev")).unwrap();
    write_gh_index(Vec::new());

    ensure_workspace_dispatchable("gh", "dev", "next-card")
        .expect("a stale snapshot entry must not manufacture a phantom occupant");

    std::env::remove_var("SHELBI_HOME");
    let _ = std::fs::remove_dir_all(&home);
}

/// A genuine in-flight card is refused and named with its real column; the card
/// excluded by id (a resume, a same-slot restart) never blocks itself.
#[test]
fn dispatch_guard_names_a_live_card_and_never_blocks_the_card_itself() {
    let _g = crate::test_lock::acquire();
    let home = fresh_home();
    std::env::set_var("SHELBI_HOME", &home);
    write_github_project_yaml("gh");
    write_gh_index(vec![issue_file(task_assigned("live-1", Column::in_progress(), "dev"))]);
    shelbi_state::set_task_assignment("gh", "live-1", Some("dev")).unwrap();

    let err = ensure_workspace_dispatchable("gh", "dev", "next-card")
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("live-1") && err.contains("in_progress"),
        "err should name the blocking card and its real column: {err}"
    );
    ensure_workspace_dispatchable("gh", "dev", "live-1").unwrap();

    std::env::remove_var("SHELBI_HOME");
    let _ = std::fs::remove_dir_all(&home);
}

/// `issue start` onto a slot running an agent-owned gate must refuse, not tear
/// down the gate's agent, and so must a slot on a renamed active status.
#[test]
fn start_refuses_a_slot_running_an_agent_owned_gate() {
    let _g = crate::test_lock::acquire();
    let home = fresh_home();
    std::env::set_var("SHELBI_HOME", &home);
    write_gated_workflow("p");
    shelbi_state::save_task(
        "p",
        &task_assigned("gate-card", Column::from_status_id("adversarial-review"), "dev"),
        "body",
    )
    .unwrap();
    shelbi_state::save_task("p", &task(Column::todo(), "next"), "body").unwrap();

    let mut sink = RecordingSink::default();
    let mut recheck = no_recheck();
    let result = apply(
        "p",
        "next",
        &MutationKind::Start {
            workspace: Some("dev".into()),
            branch: None,
            reason: None,
            force: false,
            take: false,
        },
        &mut sink,
        &mut recheck,
    );

    let err = result.expect_err("the slot is running a gate").to_string();
    assert!(
        err.contains("gate-card") && err.contains("adversarial-review"),
        "the refusal names the gate card and its status: {err}",
    );
    let next = shelbi_state::load_task("p", "next").unwrap();
    assert_eq!(next.task.column, Column::todo(), "a refused start moves nothing");

    std::env::remove_var("SHELBI_HOME");
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn dispatch_guard_refuses_a_renamed_active_status() {
    let _g = crate::test_lock::acquire();
    let home = fresh_home();
    std::env::set_var("SHELBI_HOME", &home);
    write_gated_workflow("p");
    shelbi_state::save_task(
        "p",
        &task_assigned("renamed", Column::from_status_id("coding"), "dev"),
        "body",
    )
    .unwrap();

    assert!(ensure_workspace_dispatchable("p", "dev", "next").is_err());

    std::env::remove_var("SHELBI_HOME");
    let _ = std::fs::remove_dir_all(&home);
}

/// The dev slot that built a queued review is reusable: its worker closed at the
/// handoff, and counting the card would lock the slot until the review lands.
#[test]
fn dispatch_guard_lets_a_dev_slot_take_new_work_after_a_handoff() {
    let _g = crate::test_lock::acquire();
    let home = fresh_home();
    std::env::set_var("SHELBI_HOME", &home);
    shelbi_state::save_task(
        "p",
        &task_assigned("queued", Column::review(), "dev"),
        "body",
    )
    .unwrap();

    ensure_workspace_dispatchable("p", "dev", "next").unwrap();

    std::env::remove_var("SHELBI_HOME");
    let _ = std::fs::remove_dir_all(&home);
}

/// The daemon's recheck (`run_job` in `shelbi-cli`'s control server): re-read
/// the issue and refuse when it moved on from what the client sent.
fn daemon_recheck(
    project: &'static str,
    id: &'static str,
    expected: ExpectedState,
) -> impl FnMut() -> Result<(), MutateError> {
    move || {
        let actual = current_state(project, id)?;
        if is_stale_change(project, id, &expected, &actual) {
            return Err(MutateError::Stale { expected: expected.clone(), actual });
        }
        Ok(())
    }
}

/// Project `s`: a local repo with one commit on `main` (so a start can cut a
/// branch) and one workspace `dev`, whose runner isn't declared. The launch
/// then fails and rolls back once a start is past its recheck, so no agent is
/// spawned. Keep the returned repo alive for the test.
fn startable_project() -> tempfile::TempDir {
    let repo = tempfile::tempdir().unwrap();
    let git = |args: &[&str]| {
        let out = std::process::Command::new("git")
            .current_dir(repo.path())
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    };
    git(&["init", "-q", "-b", "main", "."]);
    git(&["-c", "user.email=t@example.com", "-c", "user.name=T", "commit", "-q", "--allow-empty", "-m", "init"]);
    std::fs::write(
        shelbi_state::projects_dir().unwrap().join("s.yaml"),
        format!(
            "name: s\nrepo: {repo}\ndefault_branch: main\n\
             orchestrator:\n  runner: claude\n\
             agent_runners:\n  claude:\n    command: claude\n    flags: []\n\
             machines:\n  - name: local\n    kind: local\n    work_dir: {repo}\n\
             workspaces:\n  - {{ name: dev, machine: local, runner: no-such-runner }}\n",
            repo = repo.path().display()
        ),
    )
    .unwrap();
    repo
}

/// `desktop-board-start-right-after-assign-is-refused-as-changed-elsewhere`:
/// a card just assigned has no branch, so its first start cuts one and writes
/// `branch:`, which moves its revision past the one the client sent (the
/// assign's landed state). That write is the start's own, not a change made
/// elsewhere, so the start goes on instead of being refused. The client's
/// pre-assign view is still refused, before the start writes anything.
#[test]
fn start_right_after_assign_is_not_refused_for_its_own_branch_write() {
    let _g = crate::test_lock::acquire();
    let home = fresh_home();
    std::env::set_var("SHELBI_HOME", &home);
    let _repo = startable_project();
    shelbi_state::save_task("s", &task(Column::todo(), "t"), "body").unwrap();
    let read = current_state("s", "t").unwrap();

    // Assign, as the board sends it: against the card's read.
    let mut sink = RecordingSink::default();
    let note = apply(
        "s",
        "t",
        &MutationKind::Assign { to: "dev".into(), force: false },
        &mut sink,
        &mut daemon_recheck("s", "t", read.clone()),
    )
    .unwrap();
    let landed = note.state().expect("the assign reports its landed state");
    assert_ne!(landed, read, "the assign moved the revision");
    assert_eq!(shelbi_state::load_task("s", "t").unwrap().task.branch, None);

    let start = MutationKind::Start {
        workspace: None,
        branch: None,
        reason: None,
        force: false,
        take: false,
    };
    // The read from before the assign is stale, and a refused start leaves
    // no trace: no branch cut, none written.
    let err = apply("s", "t", &start, &mut sink, &mut daemon_recheck("s", "t", read)).unwrap_err();
    assert!(matches!(err, MutateError::Stale { .. }), "{err}");
    assert_eq!(shelbi_state::load_task("s", "t").unwrap().task.branch, None);

    // Start right after, against the state the assign landed at: it cuts and
    // writes the branch, then gets past the recheck to the launch.
    let mut rechecks = 0;
    let mut inner = daemon_recheck("s", "t", landed);
    let mut counted = || {
        rechecks += 1;
        inner()
    };
    let result = apply("s", "t", &start, &mut sink, &mut counted);
    assert!(
        !matches!(result, Err(MutateError::Stale { .. })),
        "the start's own branch write isn't a change made elsewhere: {result:?}"
    );
    assert!(matches!(result, Err(MutateError::LaunchSpawn(_))), "{result:?}");
    assert_eq!(rechecks, 1, "the client's view is checked once, before any write");
    let after = shelbi_state::load_task("s", "t").unwrap().task;
    assert!(after.branch.is_some(), "the branch was cut and written");
    assert_eq!(after.column, Column::todo(), "the failed launch rolled the card back");

    std::env::remove_var("SHELBI_HOME");
    let _ = std::fs::remove_dir_all(&home);
}

/// `start-after-move-refused-stale`: Zen's promote-then-dispatch runs
/// `shelbi issue move <id> --to todo` and then `shelbi issue start <id>
/// --workspace <ws>`, which reads the issue right before it sends the start.
/// The card was never assigned and has no branch, so the start cuts one and
/// writes `branch:` (`lifecycle::ensure_branch_for_in_progress`): that is the
/// write that moved the revision 1-2s after the move (the branch cut is the
/// slow part), and before #2440 the late recheck took it for a change made
/// elsewhere. A real change made after the client's read is still refused,
/// before the start writes anything.
#[test]
fn start_right_after_move_is_not_refused_for_its_own_branch_write() {
    let _g = crate::test_lock::acquire();
    let home = fresh_home();
    std::env::set_var("SHELBI_HOME", &home);
    let _repo = startable_project();
    shelbi_state::save_task("s", &task(Column::backlog(), "t"), "body").unwrap();
    shelbi_state::save_task("s", &task(Column::backlog(), "u"), "body").unwrap();

    let mut sink = RecordingSink::default();
    let promote = MutationKind::Move {
        to: "todo".into(),
        reason: Some("orchestrator:zen-promote category=1".into()),
        skip_transition_actions: false,
    };
    let start = MutationKind::Start {
        workspace: Some("dev".into()),
        branch: None,
        reason: None,
        force: false,
        take: false,
    };

    // `issue move`, then `issue start` reading the issue as the CLI does.
    let read = current_state("s", "t").unwrap();
    apply("s", "t", &promote, &mut sink, &mut daemon_recheck("s", "t", read)).unwrap();
    let read = current_state("s", "t").unwrap();
    assert_eq!(read.status, "todo");
    let mut rechecks = 0;
    let mut inner = daemon_recheck("s", "t", read.clone());
    let mut counted = || {
        rechecks += 1;
        inner()
    };
    let result = apply("s", "t", &start, &mut sink, &mut counted);
    assert!(
        !matches!(result, Err(MutateError::Stale { .. })),
        "the start's own branch write isn't a change made elsewhere: {result:?}"
    );
    assert!(matches!(result, Err(MutateError::LaunchSpawn(_))), "{result:?}");
    assert_eq!(rechecks, 1, "the client's view is checked once, before any write");
    let after = shelbi_state::load_task("s", "t").unwrap().task;
    assert!(after.branch.is_some(), "the branch was cut and written");
    assert_ne!(state_of(&after), read, "the branch write moved the revision");

    // A change made elsewhere between the read and the start is still refused,
    // and leaves no branch behind: the card moved back to another column...
    let read = current_state("s", "u").unwrap();
    apply("s", "u", &promote, &mut sink, &mut daemon_recheck("s", "u", read)).unwrap();
    let read = current_state("s", "u").unwrap();
    shelbi_state::move_task("s", "u", Column::backlog()).unwrap();
    let err = apply("s", "u", &start, &mut sink, &mut daemon_recheck("s", "u", read)).unwrap_err();
    assert!(matches!(err, MutateError::Stale { .. }), "{err}");
    assert_eq!(shelbi_state::load_task("s", "u").unwrap().task.branch, None);

    // ...or someone else took it, in the same column.
    apply("s", "u", &promote, &mut sink, &mut daemon_recheck("s", "u", current_state("s", "u").unwrap())).unwrap();
    let read = current_state("s", "u").unwrap();
    std::thread::sleep(std::time::Duration::from_millis(5));
    store_set_assignee("s", "u", "someone-else");
    let err = apply("s", "u", &start, &mut sink, &mut daemon_recheck("s", "u", read)).unwrap_err();
    match &err {
        MutateError::Stale { expected, actual } => assert_eq!(expected.status, actual.status),
        other => panic!("expected Stale, got {other}"),
    }
    assert_eq!(shelbi_state::load_task("s", "u").unwrap().task.branch, None);

    std::env::remove_var("SHELBI_HOME");
    let _ = std::fs::remove_dir_all(&home);
}

/// Assign `id` out of band, as another client would.
fn store_set_assignee(project: &str, id: &str, workspace: &str) {
    issue_store(project)
        .unwrap()
        .set_fields(
            id,
            shelbi_state::IssueFields {
                assigned_to: Some(Some(workspace.to_string())),
                ..Default::default()
            },
        )
        .unwrap();
}

// --- one board from two stores (`Plans/tracker-per-workflow.md` D6, D8) ------

fn add_spec(title: &str, id: Option<&str>, tracked: Option<bool>) -> MutationKind {
    MutationKind::Add(Box::new(AddSpec {
        title: title.into(),
        id: id.map(str::to_string),
        status: "todo".into(),
        body: None,
        depends_on: vec![],
        prefers_machine: None,
        workflow: None,
        branch: None,
        top: false,
        tracked,
        reason: None,
        review_path: None,
        rule_ask: Default::default(),
    }))
}

#[test]
fn with_no_tracker_local_and_tracked_are_accepted_and_ignored() {
    let _g = crate::test_lock::acquire();
    let home = fresh_home();
    std::env::set_var("SHELBI_HOME", &home);

    let mut sink = RecordingSink::default();
    // `--tracked` with nothing to track in: a plain local issue, and a
    // GitHub-shaped id is fine (no tracker reserves it).
    let note = apply("p", "", &add_spec("Forty two", Some("42"), Some(true)), &mut sink, &mut no_recheck())
        .unwrap();
    assert_eq!(note.id, "42");
    let note = apply("p", "", &add_spec("Plain", None, Some(false)), &mut sink, &mut no_recheck()).unwrap();
    assert_eq!(note.id, "plain");
    assert!(shelbi_state::task_path("p", "42").unwrap().exists());
    assert!(shelbi_state::task_path("p", "plain").unwrap().exists());

    std::env::remove_var("SHELBI_HOME");
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn a_local_issue_on_a_github_project_never_takes_a_github_id() {
    let _g = crate::test_lock::acquire();
    let home = fresh_home();
    std::env::set_var("SHELBI_HOME", &home);
    let projects = shelbi_state::projects_dir().unwrap();
    let yaml = std::fs::read_to_string(projects.join("p.yaml")).unwrap();
    std::fs::write(
        projects.join("p.yaml"),
        format!("{yaml}issue_tracker:\n  backend: github\n  github:\n    repo: owner/repo\n"),
    )
    .unwrap();
    std::fs::create_dir_all(projects.join("p/tasks")).unwrap();
    // GitHub holds one issue, `taken` (#9); nothing else.
    let taken = r#"{"number":9,"title":"Taken","state":"OPEN","stateReason":null,"createdAt":"2026-08-01T00:00:00Z","updatedAt":"2026-08-02T00:00:00Z","body":"","assignees":{"nodes":[]},"labels":{"nodes":[{"name":"shelbi:id/taken"},{"name":"shelbi:status/todo"}]}}"#;
    shelbi_state::set_test_gh_runner(move |args: &[&str]| {
        let joined = args.join(" ");
        if joined.contains("IdSearch") {
            let nodes = if joined.contains("shelbi:id/taken") { r#"[{"number":9}]"# } else { "[]" };
            return Ok(format!(r#"{{"data":{{"rateLimit":{{"remaining":4999}},"search":{{"nodes":{nodes}}}}}}}"#));
        }
        if joined.contains("IssuesByNumber") {
            return Ok(format!(r#"{{"data":{{"rateLimit":{{"remaining":4999}},"repository":{{"i0":{taken}}}}}}}"#));
        }
        if joined.contains("graphql") {
            return Ok(format!(r#"{{"data":{{"rateLimit":{{"remaining":4999}},"repository":{{"issue":{taken}}}}}}}"#));
        }
        if joined.contains("repos/owner/repo/issues/9") {
            return Ok(r#"{"number":9,"title":"Taken","body":"","state":"open","labels":[{"name":"shelbi:id/taken"},{"name":"shelbi:status/todo"}],"created_at":"2026-08-01T00:00:00Z","updated_at":"2026-08-02T00:00:00Z"}"#.to_string());
        }
        Ok(String::new())
    });

    let mut sink = RecordingSink::default();
    // A slug in GitHub's shape gets `-local`.
    let note = apply("p", "", &add_spec("42", None, Some(false)), &mut sink, &mut no_recheck()).unwrap();
    assert_eq!(note.id, "42-local");
    assert!(shelbi_state::task_path("p", "42-local").unwrap().exists());
    // An explicit id in that shape is refused, naming the way out.
    let err = apply("p", "", &add_spec("Forty three", Some("43"), Some(false)), &mut sink, &mut no_recheck())
        .unwrap_err()
        .to_string();
    assert!(err.contains("use `43-local`"), "{err}");
    // One namespace: an id GitHub holds is taken for a local issue too, and a
    // generated one steps past it.
    let err = apply("p", "", &add_spec("Taken", Some("taken"), Some(false)), &mut sink, &mut no_recheck())
        .unwrap_err()
        .to_string();
    assert!(err.contains("already exists"), "{err}");
    let note = apply("p", "", &add_spec("Taken", None, Some(false)), &mut sink, &mut no_recheck()).unwrap();
    assert_eq!(note.id, "taken-2");

    shelbi_state::clear_test_gh_runner();
    std::env::remove_var("SHELBI_HOME");
    let _ = std::fs::remove_dir_all(&home);
}

// --- what a dispatch lands on, and which agent it launches ------------------

fn write_workflow(project: &str, name: &str, yaml: &str) {
    let dir = shelbi_state::workflows_dir(project).unwrap();
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(format!("{name}.yaml")), yaml).unwrap();
}

#[test]
fn start_event_line_carries_agent_segment_via_move_to_round_trip() {
    // Acceptance (a) end-to-end check: the on-disk line shape after
    // emission contains the `_agent=<name>` segment. We exercise the
    // emission path through `append_task_event` directly with the
    // composed reason (mirrors what `start()` writes) so the test
    // doesn't need to stand up a real tmux pane to spawn the
    // workspace.
    let _g = crate::test_lock::acquire();
    let home = fresh_home();
    std::env::set_var("SHELBI_HOME", &home);

    let dispatched =
        start::dispatch_reason_with_agent("orchestrator:auto-dispatch workspace=alpha", "developer");
    shelbi_state::append_task_event(
        "demo",
        "demo-issue",
        "default",
        Column::todo(),
        Column::in_progress(),
        &dispatched,
    )
    .unwrap();

    let log = std::fs::read_to_string(shelbi_state::events_log_path().unwrap()).unwrap();
    assert!(
        log.contains(" reason=orchestrator:auto-dispatch_workspace=alpha_agent=developer "),
        "log: {log}",
    );

    std::env::remove_var("SHELBI_HOME");
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn resolve_active_agent_dispatches_developer_for_default_workflow() {
    // Acceptance criterion (a) from the issue: a default `shelbi issue
    // start` resolves the active status's agent and lands on
    // `developer`. The resolver doesn't care about Zen mode for an
    // `owner: agent` status, so this passes regardless of state.
    let _g = crate::test_lock::acquire();
    let home = fresh_home();
    std::env::set_var("SHELBI_HOME", &home);
    shelbi_state::materialize_default_agents("p").unwrap();
    write_workflow(
        "p",
        "default",
        r#"
name: default
statuses:
  - { id: backlog,     name: Backlog,    category: backlog,  owner: user                       }
  - { id: todo,        name: Todo,       category: ready,    owner: agent, agent: orchestrator }
  - { id: in-progress, name: InProgress, category: active,   owner: agent, agent: developer    }
  - { id: review,      name: Review,     category: handoff,  owner: user,  agent: orchestrator }
  - { id: done,        name: Done,       category: done,     owner: user                       }
"#,
    );

    let issue = task(Column::todo(), "t1");
    let agent = start::resolve_active_agent_for_dispatch("p", &issue, &mut NullSink).unwrap();
    assert_eq!(agent, "developer");

    std::env::remove_var("SHELBI_HOME");
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn resolve_active_agent_falls_back_to_developer_for_workflow_without_active() {
    // A legacy workflow without an `active`-category status (rare,
    // but possible with the historic minimal flow). The resolver
    // can't resolve through the workflow, so it falls back to the
    // bundled `developer` agent — that way the spawn path still
    // mounts agent context, instead of silently dispatching with
    // nothing.
    let _g = crate::test_lock::acquire();
    let home = fresh_home();
    std::env::set_var("SHELBI_HOME", &home);
    shelbi_state::materialize_default_agents("p").unwrap();
    write_workflow(
        "p",
        "default",
        r#"
name: default
statuses:
  - { id: backlog, name: Backlog, category: backlog, owner: user }
  - { id: done,    name: Done,    category: done,    owner: user }
"#,
    );
    let issue = task(Column::todo(), "t2");
    let agent = start::resolve_active_agent_for_dispatch("p", &issue, &mut NullSink).unwrap();
    assert_eq!(agent, shelbi_state::DEVELOPER_AGENT);

    std::env::remove_var("SHELBI_HOME");
    let _ = std::fs::remove_dir_all(&home);
}

/// A workflow with a custom agent-owned active gate (`adversarial-review`)
/// between `in-progress` and `review`, plus an `owner: user` active status
/// (`staging`) to prove that only *agent*-owned active gates auto-keep a
/// card in place. This is the [add-to-workflow] topology the fix targets.
const GATED_WORKFLOW: &str = r#"
name: default
statuses:
  - { id: backlog,            name: Backlog,           category: backlog, owner: user }
  - { id: todo,               name: Todo,              category: ready,   owner: agent, agent: orchestrator }
  - { id: in-progress,        name: InProgress,        category: active,  owner: agent, agent: developer }
  - { id: adversarial-review, name: AdversarialReview, category: active,  owner: agent, agent: adversarial-review }
  - { id: staging,            name: Staging,           category: active,  owner: user,  agent: qa }
  - { id: review,             name: Review,            category: handoff, owner: user }
  - { id: done,               name: Done,              category: done,    owner: user }
"#;

#[test]
fn dispatch_destination_keeps_agent_owned_active_gates_and_falls_through_otherwise() {
    // Pure resolver — the "dispatch path test harness" for criterion (a),
    // asserted without a live pane. No SHELBI_HOME needed.
    let wf = shelbi_core::Workflow::from_yaml_str(GATED_WORKFLOW).unwrap();

    // A card parked in the agent-owned `adversarial-review` gate stays in
    // the gate: that status IS the destination, so the gate's own agent is
    // dispatched onto it in place.
    assert_eq!(
        start::dispatch_destination_status(&wf, &Column::from_status_id("adversarial-review"))
            .map(|s| s.id.as_str()),
        Some("adversarial-review"),
    );

    // A card in `todo` (or any non-active status) resolves to the canonical
    // `in-progress` — a single-active-status dispatch is unchanged (d).
    assert_eq!(
        start::dispatch_destination_status(&wf, &Column::todo()).map(|s| s.id.as_str()),
        Some("in-progress"),
    );

    // An `owner: user` active status must NOT short-circuit: a human-driven
    // column falls through to the canonical resolution, so it never
    // auto-keeps a card in place (criterion c — nothing auto-launches there).
    assert_eq!(
        start::dispatch_destination_status(&wf, &Column::from_status_id("staging"))
            .map(|s| s.id.as_str()),
        Some("in-progress"),
    );
}

/// The `statuses.yaml` catalog for the gated topology — the identity half
/// (id/name/category) the workflow file below references. `load_workflow`
/// requires it to exist and resolves the workflow's categories against it.
const GATED_STATUSES: &str = r#"
statuses:
  - { id: backlog,            name: Backlog,           category: backlog }
  - { id: todo,               name: Todo,              category: ready }
  - { id: in-progress,        name: InProgress,        category: active }
  - { id: adversarial-review, name: AdversarialReview, category: active }
  - { id: review,             name: Review,            category: handoff }
  - { id: done,               name: Done,              category: done }
"#;

/// The workflow file for the gated topology: references only (id + owner +
/// agent), no repeated name/category. `adversarial` and `developer` are
/// materialized by `materialize_default_agents`, so the agent references
/// validate.
const GATED_WORKFLOW_REFS: &str = r#"
name: default
statuses:
  - { id: backlog,            owner: user }
  - { id: todo,               owner: agent, agent: orchestrator }
  - { id: in-progress,        owner: agent, agent: developer }
  - { id: adversarial-review, owner: agent, agent: adversarial }
  - { id: review,             owner: user }
  - { id: done,               owner: user }
"#;

fn write_statuses(project: &str, yaml: &str) {
    let dir = shelbi_state::workflows_dir(project).unwrap();
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("statuses.yaml"), yaml).unwrap();
}

#[test]
fn resolve_active_agent_dispatches_the_gate_agent_for_a_parked_custom_active_status() {
    // Criterion (a), end to end through the real workflow loader: a card
    // already sitting in the agent-owned `adversarial-review` gate resolves
    // to that gate's agent, not the developer of `in-progress`. Asserted
    // through the dispatch resolver, not a spawned pane.
    let _g = crate::test_lock::acquire();
    let home = fresh_home();
    std::env::set_var("SHELBI_HOME", &home);
    shelbi_state::materialize_default_agents("p").unwrap();
    write_statuses("p", GATED_STATUSES);
    write_workflow("p", "default", GATED_WORKFLOW_REFS);

    let parked = task(Column::from_status_id("adversarial-review"), "t-gate");
    assert_eq!(
        start::resolve_active_agent_for_dispatch("p", &parked, &mut NullSink).unwrap(),
        "adversarial",
    );

    // Criterion (d): a card still in `todo` dispatches the canonical
    // developer, exactly as a single-active-status workflow does.
    let queued = task(Column::todo(), "t-queued");
    assert_eq!(
        start::resolve_active_agent_for_dispatch("p", &queued, &mut NullSink).unwrap(),
        "developer",
    );

    std::env::remove_var("SHELBI_HOME");
    let _ = std::fs::remove_dir_all(&home);
}

// --- resume -----------------------------------------------------------------

fn resume_with(
    project: &str,
    id: &str,
    workspace: Option<&str>,
    recheck: Recheck<'_>,
) -> Result<ChangeNote, MutateError> {
    let workspace = workspace.map(str::to_string);
    let kind = MutationKind::Resume { workspace, reason: None, take: false, fresh: false };
    apply(project, id, &kind, &mut NullSink, recheck)
}

/// It needs to know which workspace holds the in-flight work, and fails before
/// touching anything rather than guessing.
#[test]
fn resume_needs_an_assigned_or_named_workspace() {
    let _g = crate::test_lock::acquire();
    let home = fresh_home();
    std::env::set_var("SHELBI_HOME", &home);
    shelbi_state::save_task("p", &task(Column::in_progress(), "orphan"), "").unwrap();

    let err = resume_with("p", "orphan", None, &mut no_recheck()).unwrap_err().to_string();
    assert!(err.contains("no assigned workspace"), "{err}");
    let err = resume_with("p", "orphan", Some("ghost"), &mut no_recheck()).unwrap_err().to_string();
    assert!(err.contains("workspace `ghost` not declared"), "{err}");

    std::env::remove_var("SHELBI_HOME");
    let _ = std::fs::remove_dir_all(&home);
}

/// `fake_github_issue`'s issue is in `todo`, so a resume that got past the gate
/// would move it and say so.
#[test]
fn resume_passes_the_same_ownership_gate_as_a_start() {
    let _g = crate::test_lock::acquire();
    let home = fresh_home();
    std::env::set_var("SHELBI_HOME", &home);
    write_github_project_yaml("gh");

    for (assignees, refusal) in [(&["alice"][..], "assigned to @alice"), (&[], "not assigned to anyone")] {
        let calls = fake_github_issue(assignees);
        let err = resume_with("gh", "t", Some("dev"), &mut no_recheck()).unwrap_err().to_string();
        assert!(err.contains(refusal) && err.contains("--take"), "{err}");
        assert!(!claimed(&calls), "resume never claims on its own");
        assert!(!events_log().contains("task=t "), "a refused resume moves nothing: {}", events_log());
        shelbi_state::clear_test_gh_runner();
    }

    // The launch can't run here, so this may fail later: not at the gate.
    fake_github_issue(&["octocat"]);
    if let Err(e) = resume_with("gh", "t", Some("dev"), &mut no_recheck()) {
        let e = e.to_string();
        assert!(!e.contains("Shelbi only starts issues assigned to you"), "{e}");
        assert!(!e.contains("login could not be resolved"), "{e}");
    }

    shelbi_state::clear_test_gh_runner();
    std::env::remove_var("SHELBI_HOME");
    let _ = std::fs::remove_dir_all(&home);
}

/// A card that had drifted out of `in_progress` goes back where it was when the
/// relaunch fails, and one that moved on since the client looked is left alone.
#[test]
fn a_failed_or_stale_resume_leaves_the_card_where_it_was() {
    let _g = crate::test_lock::acquire();
    let home = fresh_home();
    std::env::set_var("SHELBI_HOME", &home);
    let _repo = startable_project();
    shelbi_state::materialize_default_agents("s").unwrap();
    write_statuses("s", GATED_STATUSES);
    write_workflow("s", "default", GATED_WORKFLOW_REFS);
    shelbi_state::save_task("s", &task(Column::todo(), "t"), "body").unwrap();

    let mut gone = current_state("s", "t").unwrap();
    gone.status = "review".into();
    let err = resume_with("s", "t", Some("dev"), &mut daemon_recheck("s", "t", gone)).unwrap_err();
    assert!(matches!(err, MutateError::Stale { .. }), "{err}");
    assert_eq!(shelbi_state::load_task("s", "t").unwrap().task.assigned_to, None);

    let err = resume_with("s", "t", Some("dev"), &mut no_recheck()).unwrap_err().to_string();
    assert!(err.starts_with("resuming workspace: "), "{err}");
    let after = shelbi_state::load_task("s", "t").unwrap().task;
    assert_eq!((after.column, after.assigned_to), (Column::todo(), None));

    std::env::remove_var("SHELBI_HOME");
    let _ = std::fs::remove_dir_all(&home);
}
