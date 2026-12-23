//! `SplitStore` over a real tracker store and the local board: the Linear
//! simulator (`linear_store::tests::Sim`) and a stateful `gh` stub driving a
//! real `GitHubStore`, each beside a `tasks/` directory under a throwaway home.

use std::sync::{Arc, Mutex};

use serde_json::json;
use shelbi_core::{Column, LinearConnection};

use super::*;
use crate::github_store::tests::{rest_to_graphql, HomeGuard};
use crate::github_store::GitHubStore;
use crate::issue_store::{IssueStore, NewIssue, PrioMove};
use crate::linear_client::test_home;
use crate::linear_store::tests::Sim;
use crate::LinearStore;

fn ids(board: &[IssueFile]) -> Vec<String> {
    board.iter().map(|tf| tf.task.id.clone()).collect()
}

fn column(store: &dyn IssueStore, status: &Column) -> Vec<String> {
    ids(&store.list_in_status(status).unwrap())
}

fn spec(id: &str, status: Column, tracked: bool) -> NewIssue {
    let mut spec = NewIssue::new(id, format!("Title {id}"), status, format!("Body of {id}."));
    spec.tracked = Some(tracked);
    spec
}

fn issue(id: &str, status: &str) -> IssueFile {
    let task: Issue = yaml_serde::from_str(&format!(
        "id: {id}\ntitle: {id}\ncolumn: {status}\npriority: 0\n\
         created_at: 2026-01-01T00:00:00Z\nupdated_at: 2026-01-01T00:00:00Z\n"
    ))
    .expect("issue fixture parses");
    IssueFile {
        task,
        body: String::new(),
        tracker_assignees: Vec::new(),
        home: IssueHome::Local,
    }
}

fn rank(project: &str, id: &str) -> Option<f64> {
    crate::load_task(project, id).unwrap().task.rank()
}

/// The Linear team behind the process cache, whose background refresh can't
/// run (it builds a store from a backend with none), so a stale board stays
/// stale: what a loaded machine does for a moment, held still.
fn cached_store(env: &LinearEnv) -> SplitStore {
    let linear = LinearStore::with_client("p", LinearConnection::for_team("ENG"), env.sim.client());
    let cfg = shelbi_core::IssueTrackerConfig {
        backend: shelbi_core::IssueTrackerBackend::Jira,
        ..Default::default()
    };
    SplitStore::new("p", Box::new(crate::issue_cache::CachedIssueStore::new(Box::new(linear), "p", &cfg)))
}

// --- rank planning ---------------------------------------------------------------

#[test]
fn a_run_keeps_the_ranks_that_fit_and_spreads_the_rest() {
    // Everything fits: nothing changes.
    assert_eq!(plan_ranks(Some(1.0), Some(5.0), &[Some(2.0), Some(3.0)]), [2.0, 3.0]);
    // One card moved out of order: only it is respaced.
    assert_eq!(plan_ranks(Some(1.0), Some(5.0), &[Some(2.0), Some(9.0), Some(3.0)]), [2.0, 2.5, 3.0]);
    // Unranked cards between two anchors split the gap evenly.
    assert_eq!(plan_ranks(Some(0.0), Some(3.0), &[None, None]), [1.0, 2.0]);
    // Past an open edge, one apart.
    assert_eq!(plan_ranks(Some(4.0), None, &[None, None]), [5.0, 6.0]);
    assert_eq!(plan_ranks(None, Some(4.0), &[None, None]), [2.0, 3.0]);
    assert_eq!(plan_ranks(None, None, &[None, None]), [0.0, 1.0]);
    // A rank outside the bounds is out of place, however ordered.
    assert_eq!(plan_ranks(Some(1.0), Some(2.0), &[Some(7.0)]), [1.5]);
}

#[test]
fn merged_order_puts_unranked_local_cards_after_every_ranked_one() {
    let mut a = issue("a", "todo");
    a.home = IssueHome::Tracker {
        backend: shelbi_core::IssueTrackerBackend::Linear,
        identifier: Some("ENG-1".into()),
        url: None,
        rank: Some(10.0),
    };
    let mut ranked = issue("ranked", "todo");
    ranked.task.set_rank(Some(5.0));
    let old = issue("old", "todo");
    let board = merge_halves(vec![old, ranked], vec![a]);
    assert_eq!(ids(&board), ["ranked", "a", "old"]);
    assert_eq!(
        board.iter().map(|tf| tf.task.priority).collect::<Vec<_>>(),
        [0, 1, 2],
        "priorities restamped in merged order"
    );
}

#[test]
fn a_local_card_is_placed_around_tracker_cards_the_cache_has_not_seen() {
    let env = linear_env();
    env.sim.seed("One", "state-todo", 1000.0, json!({}));
    let store = cached_store(&env);
    assert_eq!(column(&store, &Column::todo()), ["eng-1"], "the cache is warm");

    // A card lands at the bottom in Linear; the new local card goes after it.
    env.sim.seed("Two", "state-todo", 2000.0, json!({}));
    store.add(spec("mine", Column::todo(), false)).unwrap();
    assert_eq!(column(&env.store(), &Column::todo()), ["eng-1", "eng-2", "mine"]);

    // One lands at the top; the local card still goes above it.
    env.sim.seed("Three", "state-todo", -1000.0, json!({}));
    store.set_priority("mine", PrioMove::Set(0)).unwrap();
    assert_eq!(column(&env.store(), &Column::todo()), ["mine", "eng-3", "eng-1", "eng-2"]);

    // And a local card moved into the column goes to its end.
    env.sim.seed("Four", "state-todo", 3000.0, json!({}));
    store.add(spec("other", Column::backlog(), false)).unwrap();
    store.move_status("other", &Column::todo(), "user:cli").unwrap();
    assert_eq!(column(&env.store(), &Column::todo()), ["mine", "eng-3", "eng-1", "eng-2", "eng-4", "other"]);

    // The write's own read is what the next cached read serves.
    assert_eq!(column(&store, &Column::todo()), column(&env.store(), &Column::todo()));
}

#[test]
fn a_local_card_is_ordered_by_the_last_known_board_when_the_tracker_is_down() {
    let env = linear_env();
    env.sim.seed("One", "state-todo", 1000.0, json!({}));
    let store = cached_store(&env);
    store.add(spec("mine", Column::todo(), false)).unwrap();
    // Every try of the live read times out.
    for _ in 0..2 {
        env.sim.fault("Issues", crate::linear_store::tests::Fault::Timeout);
    }
    store.set_priority("mine", PrioMove::Top).unwrap();
    assert_eq!(column(&env.store(), &Column::todo()), ["mine", "eng-1"]);
}

// --- a Linear project --------------------------------------------------------------

struct LinearEnv {
    _home: test_home::Home,
    sim: Sim,
}

fn linear_env() -> LinearEnv {
    let home = test_home::fresh();
    std::fs::create_dir_all(home.path.join("projects/p/tasks")).unwrap();
    LinearEnv {
        _home: home,
        sim: Sim::new(),
    }
}

impl LinearEnv {
    fn store(&self) -> SplitStore {
        let linear = LinearStore::with_client("p", LinearConnection::for_team("ENG"), self.sim.client());
        SplitStore::new("p", Box::new(linear))
    }
}

#[test]
fn a_mixed_linear_board_lists_moves_comments_and_orders_across_both_halves() {
    let env = linear_env();
    env.sim.seed("Linear one", "state-todo", 1.0, json!({}));
    env.sim.seed("Linear two", "state-todo", 2.0, json!({}));
    let store = env.store();

    // One of each home.
    let local = store.add(spec("design-lab-header", Column::todo(), false)).unwrap();
    assert_eq!(local.id, "design-lab-header");
    assert!(crate::task_path("p", "design-lab-header").unwrap().exists(), "local lives in tasks/");
    let tracked = store.add(spec("tracked-one", Column::backlog(), true)).unwrap();
    assert!(!crate::task_path("p", &tracked.id).unwrap().exists(), "tracked lives in Linear");
    assert!(!store.get(&tracked.id).unwrap().unwrap().home.is_local());

    // Listed together; the local card lands at the end of its column.
    let all = store.list().unwrap();
    for id in ["eng-1", "eng-2", tracked.id.as_str(), "design-lab-header"] {
        assert!(ids(&all).contains(&id.to_string()), "{id} in {:?}", ids(&all));
    }
    assert_eq!(column(&store, &Column::todo()), ["eng-1", "eng-2", "design-lab-header"]);
    assert!(store.get("design-lab-header").unwrap().unwrap().home.is_local());
    assert!(!store.get("eng-1").unwrap().unwrap().home.is_local());

    // A local card above a Linear one, between two, and back.
    store.set_priority("design-lab-header", PrioMove::Top).unwrap();
    assert_eq!(column(&store, &Column::todo()), ["design-lab-header", "eng-1", "eng-2"]);
    assert!(rank("p", "design-lab-header").unwrap() < 1.0);
    store.set_priority("design-lab-header", PrioMove::Down).unwrap();
    assert_eq!(column(&store, &Column::todo()), ["eng-1", "design-lab-header", "eng-2"]);
    let r = rank("p", "design-lab-header").unwrap();
    assert!(r > 1.0 && r < 2.0, "between its neighbours' sortOrders: {r}");

    // Moving a Linear card keeps the local one between the same neighbours'
    // successor: eng-2 to the top leaves eng-1 then the local card.
    store.set_priority("eng-2", PrioMove::Top).unwrap();
    assert_eq!(column(&store, &Column::todo()), ["eng-2", "eng-1", "design-lab-header"]);
    store.set_priority("eng-1", PrioMove::Bottom).unwrap();
    assert_eq!(column(&store, &Column::todo()), ["eng-2", "design-lab-header", "eng-1"]);
    let board = store.list_in_status(&Column::todo()).unwrap();
    assert_eq!(
        board.iter().map(|tf| tf.task.priority).collect::<Vec<_>>(),
        [0, 1, 2],
        "one order per column, restamped"
    );

    // Moves go to each issue's home.
    store
        .move_status("design-lab-header", &Column::in_progress(), "user:cli")
        .unwrap();
    store.move_status("eng-2", &Column::in_progress(), "user:cli").unwrap();
    assert_eq!(
        crate::load_task("p", "design-lab-header").unwrap().task.column,
        Column::in_progress()
    );
    let progress = column(&store, &Column::in_progress());
    assert_eq!(progress.len(), 2, "{progress:?}");
    assert_eq!(column(&store, &Column::todo()), ["eng-1"]);

    // Comments too.
    store.add_comment("design-lab-header", "local note").unwrap();
    store.add_comment("eng-1", "linear note").unwrap();
    let local_comments = store.list_comments("design-lab-header").unwrap();
    assert_eq!(local_comments.len(), 1);
    assert!(local_comments[0].body.contains("local note"));
    let linear_comments = store.list_comments("eng-1").unwrap();
    assert_eq!(linear_comments.len(), 1);
    assert!(linear_comments[0].body.contains("linear note"));
    assert!(env.sim.w().comments.values().flatten().all(|c| c["body"] != "local note"));

    // Batch reads route by home.
    let got = store.fetch_many(&["eng-1", "design-lab-header", tracked.id.as_str()]).unwrap();
    assert_eq!(got.len(), 3);
}

/// Delete follows the home (plan D14): a local card's file goes and the
/// tracker is never touched; a Linear card is canceled there, as on an
/// all-Linear board.
#[test]
fn deleting_a_local_card_removes_its_file_and_leaves_the_tracker_alone() {
    let env = linear_env();
    let uuid = env.sim.seed("Linear one", "state-todo", 1.0, json!({}));
    let store = env.store();
    store.add(spec("scratch", Column::todo(), false)).unwrap();
    let before = env.sim.issue(&uuid);

    store.delete("scratch").unwrap();
    assert!(!crate::task_path("p", "scratch").unwrap().exists(), "the local file is gone");
    assert!(store.get("scratch").unwrap().is_none());
    assert_eq!(env.sim.issue(&uuid), before, "the Linear issue is untouched");
    assert_eq!(env.sim.w().issues.len(), 1, "nothing was created or removed in Linear");

    store.delete("eng-1").unwrap();
    assert_eq!(env.sim.issue(&uuid)["state"]["type"], "canceled", "a tracked card is canceled");
}

#[test]
fn ids_are_one_namespace_across_both_halves() {
    let env = linear_env();
    env.sim.seed("Linear one", "state-todo", 1.0, json!({}));
    let store = env.store();
    // The tracker's id shape is reserved.
    assert!(store.is_native_id("eng-12"));
    assert!(store.is_native_id("ENG-12"));
    assert!(!store.is_native_id("eng-12-local"));
    assert!(!store.is_native_id("engine-1"));
    // A local add can't take an id the tracker holds.
    let err = store.add(spec("eng-1", Column::todo(), false)).unwrap_err();
    assert!(err.to_string().contains("already exists"), "{err}");
    // A local file that shadows a tracker id wins the board (D8).
    let mut shadow = issue("eng-1", "todo").task;
    shadow.title = "Local copy".into();
    crate::save_task("p", &shadow, "").unwrap();
    let board = store.list_open().unwrap();
    assert_eq!(ids(&board), ["eng-1"]);
    assert!(board[0].home.is_local());
    assert_eq!(store.get("eng-1").unwrap().unwrap().task.title, "Local copy");
}

#[test]
fn dependencies_resolve_across_both_halves() {
    let env = linear_env();
    env.sim.seed("Linear one", "state-todo", 1.0, json!({}));
    let store = env.store();
    let mut local = spec("needs-linear", Column::todo(), false);
    local.depends_on = vec!["eng-1".into()];
    store.add(local).unwrap();
    let mut tracked = spec("x", Column::todo(), true);
    tracked.depends_on = vec!["needs-linear".into()];
    let made = store.add(tracked).unwrap();
    assert_eq!(made.depends_on, ["needs-linear"]);
    let mut missing = spec("orphan", Column::todo(), false);
    missing.depends_on = vec!["nowhere".into()];
    assert!(store.add(missing).is_err(), "an unknown dependency is refused");
}

#[test]
fn a_tracked_subtask_under_a_local_parent_is_warned_about() {
    let env = linear_env();
    let store = env.store();
    store.add(spec("design-lab-header", Column::todo(), false)).unwrap();
    let child = store.add(spec("x", Column::todo(), true)).unwrap();
    let mut tf = store.get(&child.id).unwrap().unwrap();
    assert_eq!(local_parent_warning("p", &tf), None, "no parent");
    tf.task.params.insert("task".into(), "design-lab-header".into());
    assert_eq!(
        local_parent_warning("p", &tf).as_deref(),
        Some(
            "warning: the parent design-lab-header is local; teammates on Linear will see a \
             dependency they can't open"
        )
    );
    let local = store.get("design-lab-header").unwrap().unwrap();
    assert_eq!(local_parent_warning("p", &local), None, "a local child is fine");
}

#[test]
fn the_change_feed_carries_both_halves_on_their_own_watermarks() {
    let env = linear_env();
    env.sim.seed("Linear one", "state-todo", 1.0, json!({}));
    let store = env.store();
    let board = store.list().unwrap();
    let cursor = store.seed_cursor(&board);
    store.add(spec("local-one", Column::todo(), false)).unwrap();
    let (changes, next) = store.poll_changes(&cursor).unwrap();
    let upserted: Vec<&str> = changes
        .iter()
        .filter_map(|c| match c {
            crate::issue_store::IssueChange::Upserted(tf) => Some(tf.task.id.as_str()),
            _ => None,
        })
        .collect();
    assert!(upserted.contains(&"local-one"), "{upserted:?}");
    let (again, _) = store.poll_changes(&next).unwrap();
    assert!(
        !again.iter().any(|c| matches!(c, crate::issue_store::IssueChange::Upserted(tf) if tf.task.id == "local-one")),
        "the local watermark advanced"
    );
}

// --- a GitHub project --------------------------------------------------------------

/// One stub issue: `(id, number, status, priority)`.
type GhRow = (String, i64, String, u32);

/// A `gh` stub over a mutable table: reads answer from it, a priority PATCH
/// rewrites it, so `GitHubStore`'s reorder and renumber round-trip.
fn gh_stub(rows: Arc<Mutex<Vec<GhRow>>>) -> GitHubStore {
    let line = |(id, num, status, prio): &GhRow| {
        format!(
            r#"{{"number":{num},"title":"{id}","body":"<!-- shelbi:begin -->\n```yaml\npriority: {prio}\n```\n<!-- shelbi:end -->","state":"open","labels":[{{"name":"shelbi:id/{id}"}},{{"name":"shelbi:status/{status}"}}],"created_at":"2026-08-01T00:00:00Z","updated_at":"2026-08-02T00:00:00Z"}}"#
        )
    };
    GitHubStore::with_runner("owner/repo", move |args| {
        let joined = args.join(" ");
        let mut rows = rows.lock().unwrap();
        let by_num = |rows: &[GhRow], n: i64| rows.iter().find(|r| r.1 == n).map(line).unwrap_or_default();
        if args.contains(&"graphql") {
            let hit = rows
                .iter()
                .find(|(id, num, _, _)| {
                    joined.contains(&format!("shelbi:id/{id}\"")) || joined.contains(&format!("shelbi:id/{id} "))
                        || joined.ends_with(&format!("shelbi:id/{id}"))
                        || joined.contains(&format!("number={num}"))
                })
                .map(line)
                .unwrap_or_default();
            return Ok(rest_to_graphql(args, &hit));
        }
        let method = args
            .iter()
            .position(|a| *a == "-X")
            .and_then(|i| args.get(i + 1))
            .copied()
            .unwrap_or("GET");
        let num = args
            .iter()
            .find_map(|a| a.strip_prefix("repos/owner/repo/issues/"))
            .and_then(|s| s.split(['/', '?']).next())
            .and_then(|s| s.parse::<i64>().ok());
        if method != "GET" {
            let n = num.unwrap_or(0);
            if let Some(p) = joined
                .split("priority: ")
                .nth(1)
                .and_then(|rest| rest.split(|c: char| !c.is_ascii_digit()).next())
                .and_then(|d| d.parse::<u32>().ok())
            {
                if let Some(row) = rows.iter_mut().find(|r| r.1 == n) {
                    row.3 = p;
                }
            }
            return Ok(by_num(&rows, n));
        }
        if joined.contains("/labels") {
            return Ok(String::new());
        }
        if let Some(n) = num {
            return Ok(by_num(&rows, n));
        }
        if let Some(row) = rows.iter().find(|(id, ..)| args.iter().any(|a| *a == format!("labels=shelbi:id/{id}"))) {
            return Ok(line(row));
        }
        Ok(rows.iter().map(line).collect::<Vec<_>>().join("\n"))
    })
}

#[test]
fn a_local_card_keeps_its_place_through_a_github_renumber() {
    let _home = HomeGuard::new("split-gh-renumber");
    let home = std::path::PathBuf::from(std::env::var("SHELBI_HOME").unwrap());
    std::fs::create_dir_all(home.join("projects/test-project/tasks")).unwrap();
    // A gappy GitHub column: a(0) b(5) c(10).
    let rows: Arc<Mutex<Vec<GhRow>>> = Arc::new(Mutex::new(vec![
        ("a".into(), 1, "todo".into(), 0),
        ("b".into(), 2, "todo".into(), 5),
        ("c".into(), 3, "todo".into(), 10),
    ]));
    let store = SplitStore::new("test-project", Box::new(gh_stub(rows.clone())));
    assert!(store.is_native_id("42"));
    assert!(!store.is_native_id("42-local"));

    store.add(spec("mine", Column::todo(), false)).unwrap();
    assert_eq!(column(&store, &Column::todo()), ["a", "b", "c", "mine"]);
    // Above a GitHub card, then between b and c.
    store.set_priority("mine", PrioMove::Top).unwrap();
    assert_eq!(column(&store, &Column::todo()), ["mine", "a", "b", "c"]);
    store.set_priority("mine", PrioMove::Set(2)).unwrap();
    assert_eq!(column(&store, &Column::todo()), ["a", "b", "mine", "c"]);
    let r = rank("test-project", "mine").unwrap();
    assert!(r > 5.0 && r < 10.0, "in GitHub's priority space: {r}");

    // The renumber rewrites GitHub's column to 0..N; the local card stays
    // between b and c.
    store.renumber(&Column::todo()).unwrap();
    let prios: Vec<u32> = rows.lock().unwrap().iter().map(|r| r.3).collect();
    assert_eq!(prios, [0, 1, 2], "GitHub renumbered");
    assert_eq!(column(&store, &Column::todo()), ["a", "b", "mine", "c"]);
    let r = rank("test-project", "mine").unwrap();
    assert!(r > 1.0 && r < 2.0, "re-anchored: {r}");

    // A GitHub card moved past the local one rewrites GitHub's column too
    // (0..N); the local card keeps its neighbours.
    store.set_priority("c", PrioMove::Top).unwrap();
    assert_eq!(column(&store, &Column::todo()), ["c", "a", "b", "mine"]);
}
