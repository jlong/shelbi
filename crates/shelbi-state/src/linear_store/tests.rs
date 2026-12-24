//! `LinearStore` against a small stateful Linear simulator: `Issues` is
//! answered by evaluating the request's filter over an in-memory team, and
//! the mutations apply to it, so every trait method round-trips for real.
//! Workspace reads (viewer, teams, states, members) come from the bundled
//! fixtures (`tests/fixtures/linear/`).

use std::sync::Arc;

use chrono::{Duration as ChronoDuration, Utc};
use serde_json::{json, Value};
use shelbi_core::{Column, IssuePr, LinearConnection};

use super::*;
use crate::issue_store::{IssueFields, NewIssue, PrioMove};
use crate::linear_client::{test_home, LinearResponse, LinearRunner};
use crate::ownership::{OwnershipGate, TrackerOwner};
use crate::SecretToken;

pub(crate) use crate::tracker_sim::linear::{state, t0, user, Fault, Sim};


// --- fixtures -----------------------------------------------------------------

struct Env {
    _home: test_home::Home,
    sim: Sim,
}

fn env() -> Env {
    let home = test_home::fresh();
    std::fs::create_dir_all(home.path.join("projects/p")).unwrap();
    Env {
        _home: home,
        sim: Sim::new(),
    }
}

impl Env {
    fn store(&self, conn: LinearConnection) -> LinearStore {
        LinearStore::with_client("p", conn, self.sim.client())
    }

    fn eng(&self) -> LinearStore {
        self.store(LinearConnection::for_team("ENG"))
    }
}

fn ids(board: &[IssueFile]) -> Vec<String> {
    board.iter().map(|tf| tf.task.id.clone()).collect()
}

fn spec(id: &str, column: Column) -> NewIssue {
    NewIssue::new(id, format!("Title {id}"), column, format!("Body of {id}."))
}

// --- reads ----------------------------------------------------------------------

#[test]
fn the_board_is_exactly_the_issues_matching_the_filters() {
    let env = env();
    let sim = &env.sim;
    let both = json!({ "project": { "id": "proj-shelbi" }, "labels": { "nodes": [{ "id": "label-shelbi" }] } });
    sim.seed("match", "state-todo", 1.0, both.clone());
    sim.seed("other project", "state-todo", 2.0, json!({ "project": { "id": "proj-mobile" }, "labels": { "nodes": [{ "id": "label-shelbi" }] } }));
    sim.seed("no label", "state-todo", 3.0, json!({ "project": { "id": "proj-shelbi" } }));
    let mut grace = both.clone();
    grace["assignee"] = user("user-grace");
    sim.seed("grace's", "state-todo", 4.0, grace);
    sim.seed("other team", "state-todo", 5.0, json!({ "team": { "id": "team-des" } }));
    sim.seed("done", "state-done", 6.0, both);

    let conn = LinearConnection {
        team: "ENG".into(),
        project: Some("Shelbi".into()),
        label: Some("shelbi".into()),
        assignee: Some("me".into()),
        rules: Vec::new(),
    };
    let store = env.store(conn);
    let all = store.list().unwrap();
    assert_eq!(ids(&all), ["eng-1", "eng-6"], "open match + its done history");
    assert_eq!(all[1].task.column, Column::done());
    assert_eq!(ids(&store.list_open().unwrap()), ["eng-1"]);
    assert_eq!(ids(&store.list_closed().unwrap()), ["eng-6"]);

    // The legacy filters are one rule, compiled into the team-scoped query.
    let call = sim.calls("Issues").into_iter().next().unwrap();
    let filter = call.var("filter");
    assert_eq!(filter["team"]["id"]["eq"], "team-eng");
    assert_eq!(term(filter, "project")["id"]["in"], json!(["proj-shelbi"]));
    assert_eq!(term(filter, "labels")["some"]["id"]["in"], json!(["label-shelbi"]));
    assert_eq!(term(filter, "assignee")["id"]["in"], json!(["user-ada"]));
    assert_eq!(call.var("includeArchived"), false);

    // Outside the rules (and never on the board) is absent, even by id.
    assert!(store.get("eng-2").unwrap().is_none());
    assert!(store.get("eng-1").unwrap().is_some());
}

/// The condition on `key` in a compiled filter: a top-level key, or one
/// ANDed in under `and`.
fn term<'a>(filter: &'a Value, key: &str) -> &'a Value {
    if let Some(v) = filter.get(key) {
        return v;
    }
    filter["and"]
        .as_array()
        .into_iter()
        .flatten()
        .find_map(|t| t.get(key))
        .unwrap_or_else(|| panic!("no `{key}` in {filter}"))
}

/// The home every Linear read stamps on `ENG-<n>`.
fn eng_home(n: u32) -> crate::IssueHome {
    crate::IssueHome::Tracker {
        backend: shelbi_core::IssueTrackerBackend::Linear,
        identifier: Some(format!("ENG-{n}")),
        url: Some(format!("https://linear.app/acme/issue/ENG-{n}")),
        rank: None,
    }
}

#[test]
fn every_read_path_says_the_issue_lives_in_linear_with_its_identifier_and_url() {
    let env = env();
    let sim = &env.sim;
    let open = sim.seed("open", "state-todo", 1.0, json!({}));
    sim.seed("done", "state-done", 1.0, json!({}));
    let store = env.eng();
    let check = |path: &str, tf: &IssueFile| {
        let n = if tf.task.id == "eng-1" { 1 } else { 2 };
        assert_eq!(tf.home, eng_home(n), "{path}: {}", tf.task.id);
    };

    for tf in store.list().unwrap() {
        check("list", &tf);
    }
    for tf in store.list_open().unwrap() {
        check("list_open", &tf);
    }
    for tf in store.list_closed().unwrap() {
        check("list_closed", &tf);
    }
    for tf in store.list_in_status(&Column::todo()).unwrap() {
        check("list_in_status", &tf);
    }
    for tf in store.list_state().unwrap().into_issues() {
        check("list_state", &tf);
    }
    check("get", &store.get("eng-1").unwrap().unwrap());
    for tf in store.fetch_many(&["eng-1", "eng-2"]).unwrap() {
        check("fetch_many", &tf);
    }
    for tf in store.fetch_many_partial(&["eng-1"]).unwrap().0 {
        check("fetch_many_partial", &tf);
    }
    let closed = store.closed_page(None).unwrap();
    assert_eq!(ids(&closed.issues), ["eng-2"]);
    check("closed_page", &closed.issues[0]);
    for tf in store.refresh_board(None, &[]).unwrap().board {
        check("refresh_board", &tf);
    }

    let (_, cursor) = store.poll_changes(&Cursor::start()).unwrap();
    sim.edit(&open, |i| i["state"] = state("state-review"));
    let (changes, _) = store.poll_changes(&cursor).unwrap();
    let upserted: Vec<&IssueFile> = changes
        .iter()
        .filter_map(|c| match c {
            IssueChange::Upserted(tf) => Some(&**tf),
            _ => None,
        })
        .collect();
    assert!(!upserted.is_empty(), "the move is reported");
    for tf in upserted {
        check("poll_changes", tf);
    }

    // A write hands back the same home it reads.
    store.add(spec("named", Column::todo())).unwrap();
    let named = store.get("named").unwrap().unwrap();
    assert_eq!(named.home, eng_home(3));
}

#[test]
fn search_is_linears_full_text_search_scoped_by_the_filters_and_pages_by_cursor() {
    let env = env();
    clear_linear_caches_for_test();
    let sim = &env.sim;
    let shelbi = json!({ "project": { "id": "proj-shelbi" } });
    for n in 0..33 {
        sim.seed(&format!("Login bug {n}"), "state-todo", n as f64, shelbi.clone());
    }
    sim.seed("Login, shipped", "state-done", 99.0, shelbi.clone());
    sim.seed("Login on mobile", "state-todo", 1.0, json!({ "project": { "id": "proj-mobile" } }));
    sim.seed("Login elsewhere", "state-todo", 1.0, json!({ "team": { "id": "team-des" } }));
    sim.seed("Unrelated", "state-todo", 1.0, shelbi);
    let store = env.store(LinearConnection {
        project: Some("Shelbi".into()),
        ..LinearConnection::for_team("ENG")
    });

    let first = store.search_issues("  login ", 1).unwrap();
    assert_eq!(first.total_count, 34, "33 open + 1 done, inside the team and the project rule");
    assert_eq!(first.issues.len(), crate::ISSUE_SEARCH_PAGE_SIZE as usize);
    assert_eq!(first.issues[0].task.title, "Login, shipped");
    assert_eq!(first.issues[0].task.column, Column::done(), "closed issues are found too");
    let call = sim.calls("SearchIssues").remove(0);
    assert_eq!(call.var("term"), "login");
    assert_eq!(call.var("filter")["team"]["id"]["eq"], "team-eng");
    assert_eq!(term(call.var("filter"), "project")["id"]["in"], json!(["proj-shelbi"]));
    assert!(call.var("after").is_null());

    // Page 2 resumes from page 1's cursor: one more request, no re-read.
    let second = store.search_issues("login", 2).unwrap();
    assert_eq!(second.issues.len(), 4);
    let calls = sim.calls("SearchIssues");
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[1].var("after"), "30");

    // A cold process asked for page 2 walks from page 1.
    clear_linear_caches_for_test();
    assert_eq!(store.search_issues("login", 2).unwrap().issues.len(), 4);
    assert_eq!(sim.calls("SearchIssues").len(), 4);
    // Past the end: nothing, without a request.
    assert!(store.search_issues("login", 3).unwrap().issues.is_empty());
    assert_eq!(sim.calls("SearchIssues").len(), 4);

    // A rate limit is a typed search failure, so the board falls back.
    sim.fault(
        "SearchIssues",
        Fault::Reply(
            LinearResponse::ok(r#"{"errors":[{"message":"slow down","extensions":{"code":"RATELIMITED"}}]}"#)
                .with_status(400),
        ),
    );
    assert_eq!(store.search_issues("other", 1).unwrap_err(), crate::IssueSearchError::RateLimited);
}

#[test]
fn the_board_paginates_and_ranks_by_sort_order() {
    let env = env();
    for n in 0..130 {
        // Descending sort orders: the last seeded issue sorts first.
        env.sim.seed(&format!("i{n}"), "state-todo", 1000.0 - n as f64, json!({}));
    }
    let board = env.eng().list_open().unwrap();
    assert_eq!(board.len(), 130);
    assert_eq!(env.sim.calls("Issues").len(), 2, "two pages of 100");
    assert_eq!(env.sim.calls("Issues")[1].var("after"), "100");
    assert_eq!(board[0].task.id, "eng-130");
    assert_eq!(board[0].task.priority, 0);
    assert_eq!(board[129].task.id, "eng-1");
    assert_eq!(board[129].task.priority, 129);
}

#[test]
fn states_map_to_statuses_and_issues_carry_their_assignee() {
    let env = env();
    let sim = &env.sim;
    sim.seed("a", "state-review", 1.0, json!({}));
    sim.seed("b", "state-progress", 1.0, json!({ "assignee": null }));
    sim.seed("c", "state-canceled", 1.0, json!({}));
    sim.seed("d", "state-triage", 1.0, json!({}));
    let store = env.eng();
    let by_id: BTreeMap<String, IssueFile> =
        store.list().unwrap().into_iter().map(|tf| (tf.task.id.clone(), tf)).collect();
    assert_eq!(by_id["eng-1"].task.column.as_str(), "in-review");
    assert_eq!(by_id["eng-1"].tracker_assignees, ["ada"]);
    assert_eq!(by_id["eng-2"].task.column, Column::in_progress());
    assert!(by_id["eng-2"].tracker_assignees.is_empty());
    assert_eq!(by_id["eng-3"].task.column, Column::canceled());
    assert_eq!(by_id["eng-4"].task.column.as_str(), "triage");
    assert_eq!(
        ids(&store.list_in_status(&Column::from_status_id("in-review")).unwrap()),
        ["eng-1"]
    );
}

#[test]
fn a_synced_catalog_maps_by_external_id_and_closed_follows_the_state_type() {
    let env = env();
    let path = crate::workflows::statuses_path("p").unwrap();
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(
        &path,
        "managed_by: linear\nstatuses:\n\
         - { id: todo, name: Todo, category: ready, external_id: state-todo }\n\
         - { id: review, name: In Review, category: handoff, external_id: state-review }\n\
         - { id: shipped, name: Done, category: done, external_id: state-done }\n",
    )
    .unwrap();
    let a = env.sim.seed("a", "state-review", 1.0, json!({}));
    env.sim.seed("b", "state-done", 1.0, json!({}));
    let store = env.eng();
    let open = store.list_open().unwrap();
    assert_eq!(ids(&open), ["eng-1"]);
    assert_eq!(open[0].task.column, Column::review(), "by external_id, not `in-review`");
    let closed = store.list_in_status(&Column::from_status_id("shipped")).unwrap();
    assert_eq!(ids(&closed), ["eng-2"], "a synced completed status reads from history");

    store.move_status("eng-1", &Column::todo(), "").unwrap();
    store.move_status("eng-1", &Column::review(), "").unwrap();
    assert_eq!(env.sim.issue(&a)["state"]["id"], "state-review");
    let cold = store.refresh_board(None, &[]).unwrap();
    let since = t0() + ChronoDuration::seconds(env.sim.w().clock);
    store.move_status("eng-1", &Column::from_status_id("shipped"), "").unwrap();
    assert_eq!(env.sim.issue(&a)["state"]["id"], "state-done");
    let warm = store.refresh_board(Some(since), &cold.board).unwrap();
    assert!(warm.board.is_empty(), "a closed card leaves the open board");
}

#[test]
fn a_rate_limit_surfaces_from_reads_and_writes() {
    let env = env();
    env.sim.seed("a", "state-todo", 1.0, json!({}));
    let store = env.eng();
    let limited = || {
        Fault::Reply(
            LinearResponse::ok(
                r#"{"errors":[{"message":"Rate limit exceeded","extensions":{"code":"RATELIMITED"}}]}"#,
            )
            .with_status(400)
            .with_header("X-RateLimit-Requests-Reset", ((Utc::now().timestamp() + 600) * 1000).to_string()),
        )
    };
    env.sim.fault("Issues", limited());
    let err = store.list().unwrap_err().to_string();
    assert!(err.contains("rate limit"), "{err}");
    // Parked: later calls fail fast without reaching Linear.
    let before = env.sim.calls("Issues").len();
    let err = store.move_status("eng-1", &Column::in_progress(), "").unwrap_err().to_string();
    assert!(err.contains("rate limit") && err.contains("paused"), "{err}");
    assert_eq!(env.sim.calls("Issues").len(), before);
}

// --- create ---------------------------------------------------------------------

#[test]
fn add_applies_every_filter_and_shelbi_fields_survive_a_reread() {
    let env = env();
    let conn = LinearConnection {
        team: "ENG".into(),
        project: Some("Shelbi".into()),
        label: Some("shelbi".into()),
        assignee: Some("grace@example.com".into()),
        rules: Vec::new(),
    };
    let store = env.store(conn);
    let mut s = spec("linear-store", Column::todo());
    s.workflow = Some("app".into());
    s.branch = Some("jlong/linear-store".into());
    s.depends_on = vec!["eng-9".into()];
    s.pr = Some(IssuePr::new(42, Some("https://github.com/o/r/pull/42".into())));
    s.params.insert("estimate".into(), yaml_serde::Value::from("2h"));
    let added = store.add_with_assignees(s).unwrap();
    let (issue, assignees) = (added.issue, added.tracker_assignees);
    assert_eq!(issue.id, "linear-store");
    assert_eq!(issue.column, Column::todo());
    assert_eq!(assignees, ["grace"]);

    let create = &env.sim.calls("IssueCreate")[0];
    let input = create.var("input");
    assert_eq!(input["teamId"], "team-eng");
    assert_eq!(input["projectId"], "proj-shelbi");
    assert_eq!(input["labelIds"], json!(["label-shelbi"]));
    assert_eq!(input["assigneeId"], "user-grace");
    assert_eq!(input["stateId"], "state-todo");
    assert_eq!(input["description"], "Body of linear-store.");
    let att = create.var("attachment");
    assert_eq!(att["url"], "https://shelbi.dev/i/ENG/linear-store");
    assert_eq!(att["issueId"], input["id"]);
    assert_eq!(att["title"], "Shelbi");

    // A fresh store (no process cache) finds it by its attachment.
    let fresh = env.store(store.connection().clone());
    let tf = fresh.get("linear-store").unwrap().expect("found by attachment");
    assert_eq!(tf.task.title, "Title linear-store");
    assert_eq!(tf.body, "Body of linear-store.");
    assert_eq!(tf.task.workflow.as_deref(), Some("app"));
    assert_eq!(tf.task.branch.as_deref(), Some("jlong/linear-store"));
    assert_eq!(tf.task.depends_on, ["eng-9"]);
    assert_eq!(tf.task.pr.as_ref().map(|p| p.number), Some(42));
    assert_eq!(tf.task.params["estimate"], yaml_serde::Value::from("2h"));
    assert_eq!(ids(&fresh.list().unwrap()), ["linear-store"]);
}

#[test]
fn add_assigns_the_viewer_without_an_assignee_filter_and_refuses_duplicates() {
    let env = env();
    let store = env.eng();
    let assignees = store.add_with_assignees(spec("x", Column::backlog())).unwrap().tracker_assignees;
    assert_eq!(assignees, ["ada"]);
    let input = env.sim.calls("IssueCreate")[0].var("input").clone();
    assert_eq!(input["assigneeId"], "user-ada");
    assert!(input.get("projectId").is_none() && input.get("labelIds").is_none());

    let err = store.add(spec("x", Column::backlog())).unwrap_err().to_string();
    assert!(err.contains("already exists"), "{err}");
    // A Linear-authored issue's id is taken too.
    env.sim.seed("authored", "state-todo", 1.0, json!({}));
    assert!(store.add(spec("eng-2", Column::todo())).is_err());
    assert_eq!(env.sim.calls("IssueCreate").len(), 1);
}

#[test]
fn add_places_the_card_by_priority_and_appends_by_default() {
    let env = env();
    let store = env.eng();
    store.add(spec("a", Column::todo())).unwrap();
    store.add(spec("b", Column::todo())).unwrap();
    let mut top = spec("c", Column::todo());
    top.priority = Some(0);
    let issue = store.add(top).unwrap();
    assert_eq!(issue.priority, 0);
    let col = store.list_in_status(&Column::todo()).unwrap();
    assert_eq!(ids(&col), ["c", "a", "b"]);
    assert_eq!(col.iter().map(|t| t.task.priority).collect::<Vec<_>>(), [0, 1, 2]);
    let sorts: Vec<f64> = env
        .sim
        .calls("IssueCreate")
        .iter()
        .map(|c| c.var("input")["sortOrder"].as_f64().unwrap())
        .collect();
    assert_eq!(sorts, [0.0, 1000.0, -1000.0]);
}

#[test]
fn an_unknown_outcome_create_is_settled_by_its_id() {
    let env = env();
    let store = env.eng();
    // Landed, response lost: finished, never duplicated.
    env.sim.fault("IssueCreate", Fault::ApplyThenTimeout);
    let issue = store.add(spec("landed", Column::todo())).unwrap();
    assert_eq!(issue.id, "landed");
    assert_eq!(env.sim.w().issues.len(), 1);
    assert!(store.get("landed").unwrap().is_some());

    // Never landed: a typed unknown-outcome error naming the check.
    env.sim.fault("IssueCreate", Fault::Timeout);
    let err = store.add(spec("lost", Column::todo())).unwrap_err();
    assert!(err.is_unknown_write_outcome(), "{err:?}");
    assert!(err.to_string().contains("shelbi issue show lost"), "{err}");
    assert_eq!(env.sim.w().issues.len(), 1);
}

#[test]
fn a_create_whose_attachment_failed_is_repaired() {
    let env = env();
    // The issue lands but the same request's attachmentCreate errors.
    let sim = env.sim.clone();
    let runner_sim = sim.clone();
    let runner: LinearRunner = Arc::new(move |req, _| {
        if req.operation == "IssueCreate" {
            let mut only_issue = req.clone();
            only_issue.variables["attachment"] = Value::Null;
            let _ = runner_sim.answer(&only_issue);
            return Ok(LinearResponse::ok(
                r#"{"data":{"issueCreate":{"success":true}},"errors":[{"message":"attachment failed"}]}"#,
            ));
        }
        runner_sim.answer(req)
    });
    let client = LinearClient::with_runner(
        SecretToken::new("k".into(), crate::issue_auth::TokenSource::Keychain),
        runner,
    );
    let store = LinearStore::with_client("p", LinearConnection::for_team("ENG"), client);
    store.add(spec("repaired", Column::todo())).unwrap();
    let issue = sim.w().issues[0].clone();
    assert_eq!(issue["attachments"]["nodes"][0]["url"], "https://shelbi.dev/i/ENG/repaired");
    assert_eq!(sim.calls("AttachmentCreate").len(), 1);
}

// --- moves, priority, fields ------------------------------------------------------

#[test]
fn moves_cancel_and_done_round_trip_through_linear_states() {
    let env = env();
    let store = env.eng();
    store.add(spec("m", Column::todo())).unwrap();
    crate::set_task_assignment("p", "m", Some("alpha")).unwrap();

    let mv = store.move_status("m", &Column::in_progress(), "").unwrap().unwrap();
    assert_eq!((mv.from, mv.to.clone()), (Column::todo(), Column::in_progress()));
    assert_eq!(mv.workflow, "default");
    assert_eq!(env.sim.calls("IssueUpdate")[0].var("input")["stateId"], "state-progress");
    assert!(store.move_status("m", &Column::in_progress(), "").unwrap().is_none());

    let review = Column::from_status_id("in-review");
    store.move_status("m", &review, "").unwrap();
    assert_eq!(store.get("m").unwrap().unwrap().task.column, review);

    store.move_status("m", &Column::done(), "").unwrap();
    let uuid = env.sim.w().issues[0]["id"].as_str().unwrap().to_string();
    assert_eq!(env.sim.issue(&uuid)["state"]["type"], "completed");
    assert_eq!(ids(&store.list_closed().unwrap()), ["m"]);

    let mv = store.cancel("m", "nope").unwrap().unwrap();
    assert_eq!(mv.to, Column::canceled());
    assert_eq!(env.sim.issue(&uuid)["state"]["id"], "state-canceled");
    assert_eq!(crate::get_task_assignment("p", "m").unwrap(), None, "cancel unassigns");

    let err = store.move_status("m", &Column::review(), "").unwrap_err().to_string();
    assert!(err.contains("no Linear workflow state") && err.contains("`review`"), "{err}");
}

#[test]
fn set_priority_reorders_by_sort_order() {
    let env = env();
    let store = env.eng();
    for id in ["a", "b", "c", "d"] {
        store.add(spec(id, Column::todo())).unwrap();
    }
    let order = |s: &LinearStore| ids(&s.list_in_status(&Column::todo()).unwrap());
    store.set_priority("c", PrioMove::Top).unwrap();
    assert_eq!(order(&store), ["c", "a", "b", "d"]);
    store.set_priority("c", PrioMove::Bottom).unwrap();
    assert_eq!(order(&store), ["a", "b", "d", "c"]);
    store.set_priority("d", PrioMove::Up).unwrap();
    assert_eq!(order(&store), ["a", "d", "b", "c"]);
    store.set_priority("a", PrioMove::Down).unwrap();
    assert_eq!(order(&store), ["d", "a", "b", "c"]);
    store.set_priority("c", PrioMove::Set(1)).unwrap();
    assert_eq!(order(&store), ["d", "c", "a", "b"]);
    let updates = env.sim.calls("IssueUpdate").len();
    store.set_priority("d", PrioMove::Top).unwrap();
    assert_eq!(env.sim.calls("IssueUpdate").len(), updates, "a no-op move writes nothing");
    store.renumber(&Column::todo()).unwrap();
    assert_eq!(env.sim.calls("IssueUpdate").len(), updates, "renumber has nothing to do");
}

#[test]
fn set_priority_respaces_a_column_whose_neighbours_collide() {
    let env = env();
    for id in ["x", "y", "z"] {
        env.sim.seed(id, "state-todo", 5.0, json!({}));
    }
    let store = env.eng();
    store.set_priority("eng-3", PrioMove::Set(1)).unwrap();
    let col = ids(&store.list_in_status(&Column::todo()).unwrap());
    assert_eq!(col, ["eng-1", "eng-3", "eng-2"]);
}

#[test]
fn set_fields_edits_linear_fields_and_the_attachment() {
    let env = env();
    let uuid = env.sim.seed("authored", "state-todo", 1.0, json!({ "description": "Prose." }));
    let store = env.eng();

    let fields = IssueFields {
        title: Some("Renamed".into()),
        body: Some("New prose.".into()),
        workflow: Some(Some("app".into())),
        branch: Some(Some("b".into())),
        ..Default::default()
    };
    store.set_fields("eng-1", fields).unwrap();
    let raw = env.sim.issue(&uuid);
    assert_eq!(raw["title"], "Renamed");
    assert_eq!(raw["description"], "New prose.");
    let att = &raw["attachments"]["nodes"][0];
    assert_eq!(att["url"], "https://shelbi.dev/i/ENG/eng-1", "keeps the id it is known by");
    assert_eq!(att["metadata"]["shelbi"]["id"], "eng-1");
    assert_eq!(att["metadata"]["shelbi"]["workflow"], "app");

    let mut params = BTreeMap::new();
    params.insert("k".to_string(), Some(yaml_serde::Value::from(1)));
    store
        .set_fields("eng-1", IssueFields { params, depends_on: Some(vec!["z".into()]), ..Default::default() })
        .unwrap();
    let tf = env.eng().get("eng-1").unwrap().unwrap();
    assert_eq!(tf.task.title, "Renamed");
    assert_eq!(tf.task.workflow.as_deref(), Some("app"));
    assert_eq!(tf.task.branch.as_deref(), Some("b"));
    assert_eq!(tf.task.depends_on, ["z"]);
    assert_eq!(tf.task.params["k"], yaml_serde::Value::from(1));

    // The review entry point rides the same params, so it round-trips too.
    let mut params = BTreeMap::new();
    params.insert(
        shelbi_core::ISSUE_REVIEW_PATH_KEY.to_string(),
        Some(yaml_serde::Value::from("/about")),
    );
    store.set_fields("eng-1", IssueFields { params, ..Default::default() }).unwrap();
    let tf = env.eng().get("eng-1").unwrap().unwrap();
    assert_eq!(tf.task.review_path().as_deref(), Some("/about"));
    assert_eq!(tf.task.params["k"], yaml_serde::Value::from(1), "other params are kept");

    // Unchanged values write nothing.
    let writes = env.sim.calls("IssueUpdate").len() + env.sim.calls("AttachmentCreate").len();
    store
        .set_fields("eng-1", IssueFields { title: Some("Renamed".into()), ..Default::default() })
        .unwrap();
    assert_eq!(env.sim.calls("IssueUpdate").len() + env.sim.calls("AttachmentCreate").len(), writes);

    // Workspace routing stays local.
    store
        .set_fields("eng-1", IssueFields { assigned_to: Some(Some("alpha".into())), ..Default::default() })
        .unwrap();
    assert_eq!(env.sim.calls("IssueUpdate").len() + env.sim.calls("AttachmentCreate").len(), writes);
    assert_eq!(store.get("eng-1").unwrap().unwrap().task.assigned_to.as_deref(), Some("alpha"));
}

#[test]
fn reject_review_appends_feedback_moves_to_ready_and_unassigns() {
    let env = env();
    let uuid = env.sim.seed("r", "state-review", 1.0, json!({ "description": "Spec." }));
    crate::set_task_assignment("p", "eng-1", Some("review-1")).unwrap();
    let store = env.eng();
    let mv = store.reject_review("eng-1", &Column::todo(), "Needs tests", "2026-11-18").unwrap();
    assert_eq!(mv.unwrap().to, Column::todo());
    let desc = env.sim.issue(&uuid)["description"].as_str().unwrap().to_string();
    assert!(desc.starts_with("Spec.") && desc.contains("Needs tests"), "{desc}");
    assert_eq!(crate::get_task_assignment("p", "eng-1").unwrap(), None);
}

#[test]
fn delete_cancels_and_park_clear_use_local_state() {
    let env = env();
    let uuid = env.sim.seed("d", "state-review", 1.0, json!({}));
    crate::set_task_assignment("p", "eng-1", Some("review-1")).unwrap();
    let store = env.eng();
    assert_eq!(store.park_review("eng-1").unwrap().as_deref(), Some("review-1"));
    store.clear_parked("eng-1").unwrap();
    store.delete("eng-1").unwrap();
    assert_eq!(env.sim.issue(&uuid)["state"]["type"], "canceled");
    store.delete("eng-1").unwrap();
    store.delete("missing").unwrap();
}

// --- comments -------------------------------------------------------------------

#[test]
fn comments_round_trip_with_the_marker_stripped() {
    let env = env();
    env.sim.seed("c", "state-todo", 1.0, json!({}));
    let store = env.eng();
    let posted = store.add_comment("eng-1", "Hello from Shelbi").unwrap();
    assert_eq!(posted.body, "Hello from Shelbi");
    assert_eq!(posted.author.as_deref(), Some("ada"));
    let sent = env.sim.calls("CommentCreate")[0].var("input")["body"].as_str().unwrap().to_string();
    assert!(sent.contains("<!-- shelbi:comment/"), "{sent}");
    let listed = store.list_comments("eng-1").unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].body, "Hello from Shelbi");
    assert!(store.list_comments("missing").unwrap().is_empty());

    // A lost response whose comment landed is found by its id.
    env.sim.fault("CommentCreate", Fault::ApplyThenTimeout);
    assert_eq!(store.add_comment("eng-1", "again").unwrap().body, "again");
    env.sim.fault("CommentCreate", Fault::Timeout);
    assert!(store.add_comment("eng-1", "lost").unwrap_err().is_unknown_write_outcome());
    assert_eq!(store.list_comments("eng-1").unwrap().len(), 2);
}

// --- ownership --------------------------------------------------------------------

#[test]
fn ownership_tokens_and_claim_work_on_linear_issues() {
    let env = env();
    env.sim.seed("mine", "state-todo", 1.0, json!({}));
    env.sim.seed("grace's", "state-todo", 2.0, json!({ "assignee": user("user-grace") }));
    env.sim.seed("nobody's", "state-todo", 3.0, json!({ "assignee": null }));
    let store = env.eng();
    assert_eq!(store.viewer_login().as_deref(), Some("ada"));
    let gate = OwnershipGate::RequireAssignee(store.viewer_login().unwrap());
    let board = store.list_open().unwrap();
    let owners: Vec<String> = board
        .iter()
        .map(|tf| gate.owner(&tf.tracker_assignees).unwrap().token())
        .collect();
    assert_eq!(owners, ["me", "other:grace", "unassigned"]);

    let after = store.claim("eng-2").unwrap();
    assert_eq!(after, ["ada"]);
    assert_eq!(env.sim.calls("IssueUpdate")[0].var("input")["assigneeId"], "user-ada");
    let tf = store.get("eng-2").unwrap().unwrap();
    assert_eq!(gate.owner(&tf.tracker_assignees), Some(TrackerOwner::Me));
}

#[test]
fn the_assigned_only_rule_gates_starting_linear_issues() {
    let env = env();
    env.sim.seed("mine", "state-todo", 1.0, json!({}));
    env.sim.seed("grace's", "state-todo", 2.0, json!({ "assignee": user("user-grace") }));
    env.sim.seed("nobody's", "state-todo", 3.0, json!({ "assignee": null }));
    let store = env.eng();
    let cfg = |assigned_only| shelbi_core::IssueTrackerConfig {
        backend: shelbi_core::IssueTrackerBackend::Linear,
        linear: Some(LinearConnection::for_team("ENG")),
        agent_rules: shelbi_core::AgentRules { assigned_only, ..Default::default() },
        ..Default::default()
    };
    let start = |id: &str, assigned_only| {
        let tf = store.get(id).unwrap().unwrap();
        crate::ownership::ensure_owned_for_dispatch("p", &cfg(assigned_only), &store, &tf, false)
    };
    // On (the default): an unassigned issue is refused, naming the rule.
    let err = start("eng-3", true).unwrap_err();
    assert!(err.contains("\"Only work on issues assigned to me\""), "{err}");
    assert!(env.sim.calls("IssueUpdate").is_empty(), "nothing claimed");
    // A teammate's is refused on and off, and never claimed.
    for assigned_only in [true, false] {
        let err = start("eng-2", assigned_only).unwrap_err();
        assert!(err.contains("assigned to @grace"), "{err}");
    }
    assert!(env.sim.calls("IssueUpdate").is_empty());
    // Off: starting the unassigned issue assigns it to the key's owner.
    assert_eq!(start("eng-3", false), Ok(crate::ownership::Claim::Took { login: "ada".into() }));
    assert_eq!(env.sim.calls("IssueUpdate")[0].var("input")["assigneeId"], "user-ada");
    assert_eq!(start("eng-1", false), Ok(crate::ownership::Claim::AlreadyMine));
}

// --- changes ----------------------------------------------------------------------

#[test]
fn refresh_board_reads_cold_then_folds_deltas_from_linear() {
    let env = env();
    let sim = &env.sim;
    let a = sim.seed("a", "state-todo", 1.0, json!({}));
    let b = sim.seed("b", "state-todo", 2.0, json!({}));
    let c = sim.seed("c", "state-progress", 1.0, json!({}));
    sim.seed("done", "state-done", 1.0, json!({}));
    let conn = LinearConnection { assignee: Some("me".into()), ..LinearConnection::for_team("ENG") };
    let store = env.store(conn);

    let cold = store.refresh_board(None, &[]).unwrap();
    assert_eq!(ids(&cold.board), ["eng-1", "eng-2", "eng-3"]);
    assert_eq!(cold.numbers, [("eng-1".to_string(), 1), ("eng-2".to_string(), 2), ("eng-3".to_string(), 3)]);
    assert_eq!(cold.viewer_login.as_deref(), Some("ada"));
    let since = t0() + ChronoDuration::seconds(sim.w().clock);

    // Quiet: one team-scoped delta read, same board.
    let quiet = store.refresh_board(Some(since), &cold.board).unwrap();
    assert_eq!(ids(&quiet.board), ids(&cold.board));
    let delta = sim.calls("Issues").last().unwrap().clone();
    assert_eq!(delta.var("includeArchived"), true);
    assert!(delta.var("filter").get("assignee").is_none(), "deltas are team-scoped");

    // Moved in Linear, reordered, reassigned away, and closed.
    sim.edit(&a, |i| i["state"] = state("state-progress"));
    sim.edit(&c, |i| i["sortOrder"] = json!(5.0));
    sim.edit(&b, |i| i["assignee"] = user("user-grace"));
    let warm = store.refresh_board(Some(since), &cold.board).unwrap();
    assert_eq!(ids(&warm.board), ["eng-1", "eng-3"]);
    assert_eq!(warm.board[0].task.column, Column::in_progress());
    assert_eq!(warm.board[0].task.priority, 0, "sort 1.0 before 5.0");
    assert_eq!(warm.board[1].task.priority, 1);

    let since2 = t0() + ChronoDuration::seconds(sim.w().clock);
    sim.edit(&a, |i| i["state"] = state("state-done"));
    sim.edit(&c, |i| i["archivedAt"] = json!("2026-11-11T00:00:00Z"));
    let closed = store.refresh_board(Some(since2), &warm.board).unwrap();
    assert!(closed.board.is_empty(), "{:?}", ids(&closed.board));
}

#[test]
fn a_warm_tick_in_a_fresh_process_reads_the_board_whole() {
    let env = env();
    env.sim.seed("a", "state-todo", 1.0, json!({}));
    let cold = env.eng().refresh_board(None, &[]).unwrap();
    let since = t0() + ChronoDuration::seconds(env.sim.w().clock);
    let uuid = env.sim.seed("b", "state-todo", 2.0, json!({}));
    env.sim.edit(&uuid, |_| {});
    // A new store clears the process caches (a restarted daemon).
    let read = env.eng().refresh_board(Some(since), &cold.board).unwrap();
    assert_eq!(ids(&read.board), ["eng-1", "eng-2"]);
}

#[test]
fn poll_changes_reports_a_card_moved_in_linear_and_new_comments() {
    let env = env();
    let sim = &env.sim;
    let a = sim.seed("a", "state-todo", 1.0, json!({}));
    let store = env.eng();
    let (none, cursor) = store.poll_changes(&Cursor::start()).unwrap();
    assert!(none.is_empty());
    assert!(cursor.watermark().is_some());

    let (quiet, same) = store.poll_changes(&cursor).unwrap();
    assert!(quiet.is_empty());
    assert_eq!(same, cursor);

    sim.edit(&a, |i| i["state"] = state("state-review"));
    store.add_comment("eng-1", "from shelbi").unwrap();
    let (changes, next) = store.poll_changes(&cursor).unwrap();
    assert!(next.watermark() > cursor.watermark());
    let moved = changes.iter().find_map(|c| match c {
        IssueChange::Upserted(tf) => Some(tf.task.column.clone()),
        _ => None,
    });
    assert_eq!(moved.map(|c| c.as_str().to_string()).as_deref(), Some("in-review"));
    let comment = changes.iter().find_map(|c| match c {
        IssueChange::CommentAdded { issue_id, comment } => Some((issue_id.clone(), comment.body.clone())),
        _ => None,
    });
    assert_eq!(comment, Some(("eng-1".to_string(), "from shelbi".to_string())));
    let (after, _) = store.poll_changes(&next).unwrap();
    assert!(after.is_empty(), "nothing is reported twice");
}

/// Linear keeps `updatedAt` in milliseconds, so a change later in the
/// millisecond a refresh started reads as older than the refresh.
#[test]
fn a_change_in_the_millisecond_a_refresh_starts_reaches_the_next_one() {
    let env = env();
    let uuid = env.sim.seed("a", "state-todo", 1.0, json!({}));
    let store = env.eng();
    let cold = store.refresh_board(None, &[]).unwrap();
    let started: chrono::DateTime<Utc> = "2026-09-01T12:00:00.300400Z".parse().unwrap();
    // Set directly: `Sim::edit` stamps its own whole-second time.
    let change = |to: &str| {
        let mut w = env.sim.w();
        let issue = w.issues.iter_mut().find(|i| i["id"] == uuid.as_str()).unwrap();
        issue["state"] = state(to);
        issue["updatedAt"] = json!("2026-09-01T12:00:00.300Z");
    };
    change("state-progress");
    let warm = store.refresh_board(Some(started), &cold.board).unwrap();
    assert_eq!(warm.board[0].task.column, Column::in_progress());

    // The next millisecond's refresh doesn't read it again.
    change("state-todo");
    let later = store.refresh_board(Some(started + ChronoDuration::milliseconds(1)), &warm.board).unwrap();
    assert_eq!(later.board[0].task.column, Column::in_progress());
}

#[test]
fn closed_page_reads_history_a_page_at_a_time() {
    let env = env();
    for n in 0..60 {
        env.sim.seed(&format!("d{n}"), "state-done", 1.0, json!({}));
    }
    env.sim.seed("open", "state-todo", 1.0, json!({}));
    let store = env.eng();
    let first = store.closed_page(None).unwrap();
    assert_eq!(first.issues.len(), 50);
    assert_eq!(first.issues[0].task.id, "eng-60", "newest first");
    let cursor = first.next_cursor.expect("more");
    let second = store.closed_page(Some(&cursor)).unwrap();
    assert_eq!(second.issues.len(), 10);
    assert!(second.next_cursor.is_none());
    let call = env.sim.calls("Issues").last().unwrap().clone();
    assert_eq!(call.var("orderBy"), "updatedAt");
    assert_eq!(call.var("filter")["state"]["type"]["in"], json!(["completed", "canceled", "duplicate"]));
}

#[test]
fn fetch_many_reads_known_numbers_in_one_request() {
    let env = env();
    env.sim.seed("a", "state-todo", 1.0, json!({}));
    env.sim.seed("b", "state-todo", 2.0, json!({}));
    let store = env.eng();
    store.add(spec("named", Column::todo())).unwrap();
    let before = env.sim.calls("Issues").len();
    let mut got = ids(&store.fetch_many(&["eng-1", "eng-2", "named", "ghost"]).unwrap());
    got.sort();
    assert_eq!(got, ["eng-1", "eng-2", "named"]);
    let numbered = &env.sim.calls("Issues")[before];
    assert!(numbered.var("filter")["number"]["in"].as_array().unwrap().len() >= 2);
    let (found, failed) = store.fetch_many_partial(&["eng-1", "ghost"]).unwrap();
    assert_eq!(ids(&found), ["eng-1"]);
    assert!(failed.is_empty());
}

#[test]
fn the_index_identity_follows_the_filters() {
    let a = crate::board_index::linear_board_repo(&LinearConnection::for_team("ENG"));
    assert_eq!(a, "linear:eng");
    let b = crate::board_index::linear_board_repo(&LinearConnection {
        team: " ENG ".into(),
        project: Some("Shelbi".into()),
        label: Some("".into()),
        assignee: Some("me".into()),
        rules: Vec::new(),
    });
    assert_eq!(b, "linear:eng/project:shelbi/assignee:me");
    let cfg = shelbi_core::IssueTrackerConfig {
        backend: shelbi_core::IssueTrackerBackend::Linear,
        linear: Some(LinearConnection::for_team("ENG")),
        ..Default::default()
    };
    assert_eq!(crate::expected_board_repo(&cfg).as_deref(), Some("linear:eng"));
}

#[test]
fn a_cached_store_from_config_reaches_the_installed_fake() {
    let _home = test_home::fresh();
    std::fs::create_dir_all(_home.path.join("projects/p")).unwrap();
    let fake = crate::linear_client::FakeLinear::new();
    let _guard = fake.install();
    let cfg = shelbi_core::IssueTrackerConfig {
        backend: shelbi_core::IssueTrackerBackend::Linear,
        linear: Some(LinearConnection::for_team("ENG")),
        ..Default::default()
    };
    let store = crate::issue_store::build_store("p", &cfg).unwrap();
    let board = store.list().unwrap();
    assert_eq!(ids(&board), ["eng-1", "linear-store"]);
    assert_eq!(board[1].task.depends_on, ["eng-1"]);
}

// --- migration onto Linear --------------------------------------------------------

#[test]
fn a_file_system_board_migrates_onto_linear_and_a_rerun_is_a_no_op() {
    use crate::{apply_issue_migration, plan_issue_migration_mapped, FileSystemStore, MigrationControls};
    let env = env();
    clear_linear_caches_for_test();
    let from = FileSystemStore::new("src");
    let mut a = spec("set-up", Column::todo());
    a.workflow = Some("default".into());
    a.branch = Some("jlong/set-up".into());
    a.params.insert("area".into(), "board".into());
    from.add(a).unwrap();
    let mut b = spec("ship-it", Column::review());
    b.depends_on = vec!["set-up".into()];
    from.add(b).unwrap();
    from.add(spec("explore", Column::backlog())).unwrap();
    from.add_comment("ship-it", "Ready for a look.").unwrap();
    let to = env.eng();

    // Dry run first: the plan, mapped onto the team's states, writes nothing.
    let targets = to.status_columns().unwrap();
    let plan = plan_issue_migration_mapped(&from, &to, Some(&targets), &|c: &Column| c.category()).unwrap();
    assert_eq!(plan.to_migrate.len(), 3);
    assert_eq!(env.sim.calls("IssueCreate").len(), 0, "planning never writes");
    // ENG has `In Review` (a started state named like review) for `review`.
    let remap = plan.remapped.iter().find(|r| r.id == "ship-it").expect("review remapped");
    assert_eq!(remap.to.as_str(), "in-review");

    let mut noop = |_: usize, _: usize, _: &Issue| {};
    let mut controls = MigrationControls::silent(&mut noop);
    controls.comments_from = Some(&from);
    apply_issue_migration(&to, &plan, &mut controls).unwrap();
    assert_eq!(controls.comments_copied, 1);

    // Titles, bodies, statuses, Shelbi fields and the comment, read back from Linear.
    let board = to.list().unwrap();
    let get = |id: &str| board.iter().find(|tf| tf.task.id == id).unwrap_or_else(|| panic!("{id} on {board:?}"));
    let set_up = get("set-up");
    assert_eq!(set_up.task.title, "Title set-up");
    assert_eq!(set_up.body, from.get("set-up").unwrap().unwrap().body, "the body verbatim");
    assert_eq!(set_up.task.column, Column::todo());
    assert_eq!(set_up.task.branch.as_deref(), Some("jlong/set-up"));
    assert_eq!(set_up.task.params.get("area").and_then(|v| v.as_str()), Some("board"));
    assert_eq!(get("ship-it").task.column.as_str(), "in-review");
    assert_eq!(get("ship-it").task.depends_on, ["set-up"]);
    assert_eq!(get("explore").task.column, Column::backlog());
    let comments = to.list_comments("ship-it").unwrap();
    assert_eq!(comments.len(), 1);
    assert!(comments[0].body.ends_with("Ready for a look."), "{:?}", comments[0].body);

    // A re-run matches every card by its Shelbi id: nothing to create.
    let replan = plan_issue_migration_mapped(&from, &to, Some(&targets), &|c: &Column| c.category()).unwrap();
    assert!(replan.is_empty());
    assert_eq!(replan.already_present.len(), 3);
}

// --- board rules ------------------------------------------------------------------

/// Before board rules, the legacy filters read the board with this
/// `IssueFilter` (`visible_filter` over the resolved ids).
fn legacy_filter(project: Option<&str>, label: Option<&str>, assignee: Option<&str>) -> Value {
    let mut f = json!({ "team": { "id": { "eq": "team-eng" } } });
    if let Some(p) = project {
        f["project"] = json!({ "id": { "eq": p } });
    }
    if let Some(l) = label {
        f["labels"] = json!({ "some": { "id": { "eq": l } } });
    }
    if let Some(a) = assignee {
        f["assignee"] = json!({ "id": { "eq": a } });
    }
    f
}

/// Every combination of project, labels and assignee, open, plus a closed
/// issue and another team's.
fn seed_mix(sim: &Sim) {
    let projects = [json!(null), json!({ "id": "proj-shelbi" }), json!({ "id": "proj-mobile" })];
    let labels = [
        json!([]),
        json!([{ "id": "label-shelbi" }]),
        json!([{ "id": "label-bug" }]),
        json!([{ "id": "label-shelbi" }, { "id": "label-bug" }]),
    ];
    let assignees = [user("user-ada"), user("user-grace"), json!(null)];
    let mut n = 0.0;
    for p in &projects {
        for l in &labels {
            for a in &assignees {
                n += 1.0;
                let extra = json!({ "project": p, "labels": { "nodes": l }, "assignee": a });
                sim.seed(&format!("mix {n}"), "state-todo", n, extra);
            }
        }
    }
    sim.seed("closed", "state-done", 1.0, json!({ "project": { "id": "proj-shelbi" } }));
    sim.seed("other team", "state-todo", 1.0, json!({ "team": { "id": "team-des" } }));
}

/// The open issues `filter` selects among the simulator's, by number.
fn selected(sim: &Sim, filter: &Value) -> Vec<i64> {
    let open = with(filter.as_object().unwrap().clone(), terminal_filter(false));
    let mut numbers: Vec<i64> = sim
        .w()
        .issues
        .iter()
        .filter(|i| crate::tracker_sim::linear::eval(i, &open))
        .map(|i| i["number"].as_i64().unwrap())
        .collect();
    numbers.sort();
    numbers
}

/// A read's board, by number.
fn sorted(read: &BoardRead) -> Vec<i64> {
    let mut numbers: Vec<i64> = read.numbers.iter().map(|(_, n)| *n).collect();
    numbers.sort();
    numbers
}

/// The acceptance check for legacy configs (plan §2.3): every shape of
/// `project` / `label` / `assignee` compiles to a filter that selects the
/// same issues the old one did, in one query per cold read, written as rules
/// or not; and a create sends exactly the fields it used to.
#[test]
fn legacy_filters_select_and_create_exactly_what_they_did_before_rules() {
    let env = env();
    let sim = &env.sim;
    seed_mix(sim);
    type Shape<'a> = (Option<&'a str>, Option<&'a str>, Option<&'a str>, [Option<&'a str>; 3]);
    let shapes: [Shape; 9] = [
        (None, None, None, [None, None, None]),
        (Some("Shelbi"), None, None, [Some("proj-shelbi"), None, None]),
        (None, Some("shelbi"), None, [None, Some("label-shelbi"), None]),
        (None, None, Some("me"), [None, None, Some("user-ada")]),
        (None, None, Some("grace@example.com"), [None, None, Some("user-grace")]),
        (Some("Shelbi"), Some("shelbi"), None, [Some("proj-shelbi"), Some("label-shelbi"), None]),
        (Some("shelbi"), Some("Shelbi"), Some("Me"), [Some("proj-shelbi"), Some("label-shelbi"), Some("user-ada")]),
        (Some("Mobile"), Some("Bug"), Some("grace@example.com"), [Some("proj-mobile"), Some("label-bug"), Some("user-grace")]),
        (None, Some("bug"), Some("me"), [None, Some("label-bug"), Some("user-ada")]),
    ];
    for (k, (project, label, assignee, [p, l, a])) in shapes.into_iter().enumerate() {
        let legacy = LinearConnection {
            team: "ENG".into(),
            project: project.map(Into::into),
            label: label.map(Into::into),
            assignee: assignee.map(Into::into),
            rules: Vec::new(),
        };
        let migrated = legacy.with_legacy_as_rules().unwrap_or_else(|| legacy.clone());
        let want = selected(sim, &legacy_filter(p, l, a));
        assert!(!want.is_empty(), "shape {k} selects something");
        for conn in [&legacy, &migrated] {
            clear_linear_caches_for_test();
            let store = env.store(conn.clone());
            let before = sim.calls("Issues").len();
            let read = store.refresh_board(None, &[]).unwrap();
            assert_eq!(sim.calls("Issues").len() - before, 1, "shape {k}: one query per cold read");
            assert_eq!(read.numbers.len(), read.board.len());
            assert_eq!(sorted(&read), want, "shape {k}: {conn:?}");
            assert!(read.rules.is_some_and(|r| r.ignored.is_empty()));
        }

        // A create sends the old fields: the project, the label, and the
        // assignee (the key's owner when no assignee filter is set).
        let store = env.store(legacy.clone());
        let added = store.add_with_assignees(spec(&format!("made-{k}"), Column::todo())).unwrap();
        assert!(added.warnings.is_empty(), "shape {k}: {:?}", added.warnings);
        let input = sim.calls("IssueCreate").last().unwrap().var("input").clone();
        let mut keys: Vec<&str> = input.as_object().unwrap().keys().map(String::as_str).collect();
        keys.sort();
        let mut want_keys = vec!["assigneeId", "description", "id", "preserveSortOrderOnCreate", "sortOrder", "stateId", "teamId", "title"];
        if p.is_some() {
            want_keys.push("projectId");
        }
        if l.is_some() {
            want_keys.push("labelIds");
        }
        want_keys.sort();
        assert_eq!(keys, want_keys, "shape {k}");
        assert_eq!(input["teamId"], "team-eng");
        assert_eq!(input["projectId"].as_str(), p, "shape {k}");
        assert_eq!(input["labelIds"], l.map(|l| json!([l])).unwrap_or(Value::Null), "shape {k}");
        assert_eq!(input["assigneeId"], a.unwrap_or("user-ada"), "shape {k}");
    }
}

/// A tiny deterministic generator (SplitMix64) for the property test.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }

    fn pick<T: Clone>(&mut self, items: &[T]) -> T {
        items[self.below(items.len())].clone()
    }
}

/// The compiled filter selects exactly what the evaluator puts on the board,
/// for random rule lists over every field Linear compiles: includes ORed,
/// excludes subtracted, broken names, groups, unset and set values,
/// priority ranges and cycles.
#[test]
fn the_compiled_filter_agrees_with_the_evaluator_on_random_rules() {
    use shelbi_core::matching::{evaluate, BoardRule, Condition, CycleRef, Field, FieldCondition, Priority, Resolution, Value as V};

    let env = env();
    let sim = &env.sim;
    let projects = [json!(null), json!({ "id": "proj-shelbi" }), json!({ "id": "proj-mobile" })];
    let labels = [json!([]), json!([{ "id": "label-shelbi" }]), json!([{ "id": "label-bug" }, { "id": "label-shelbi" }])];
    let assignees = [user("user-ada"), user("user-grace"), json!(null)];
    let states = ["state-todo", "state-progress", "state-review"];
    let cycles = [json!(null), json!({ "id": "cycle-8", "number": 8 }), json!({ "id": "cycle-9", "number": 9 })];
    let mut seed_rng = Rng(7);
    for n in 0..60 {
        let extra = json!({
            "project": seed_rng.pick(&projects),
            "labels": { "nodes": seed_rng.pick(&labels) },
            "assignee": seed_rng.pick(&assignees),
            "priority": seed_rng.below(5),
            "cycle": seed_rng.pick(&cycles),
            "creator": seed_rng.pick(&assignees),
        });
        sim.seed(&format!("p{n}"), seed_rng.pick(&states), n as f64, extra);
    }
    let issues: Vec<Value> = sim.w().issues.clone();

    let mut res = Resolution { me: Some("user-ada".into()), current_cycle: Some("cycle-8".into()), ..Resolution::default() };
    res.insert(Field::Label, "shelbi", ["label-shelbi"]);
    res.insert(Field::Label, "bug", ["label-bug"]);
    res.insert(Field::Label, "group", ["label-bug", "label-shelbi"]);
    res.insert(Field::Assignee, "grace", ["user-grace"]);
    res.insert(Field::Author, "grace", ["user-grace"]);
    res.insert(Field::Project, "shelbi", ["proj-shelbi"]);
    res.insert(Field::Project, "mobile", ["proj-mobile"]);
    res.insert(Field::Status, "todo", ["state-todo"]);
    res.insert(Field::Status, "in-review", ["state-review"]);

    let values = |field: Field| -> Vec<V> {
        match field {
            Field::Label => vec![V::name("shelbi"), V::name("bug"), V::name("group"), V::name("ghost"), V::NoneSet, V::AnySet],
            Field::Assignee => vec![V::Me, V::Unassigned, V::Anyone, V::name("grace"), V::name("ghost")],
            Field::Author => vec![V::Me, V::name("grace")],
            Field::Project => vec![V::name("shelbi"), V::name("mobile"), V::NoneSet, V::AnySet],
            Field::Status => vec![V::name("todo"), V::name("in-review")],
            Field::Cycle => vec![V::Cycle(CycleRef::Current), V::Cycle(CycleRef::Number(9)), V::NoneSet, V::AnySet],
            Field::Priority => vec![V::Priority(Priority::High), V::Priority(Priority::Low), V::NoneSet, V::AnySet],
            _ => unreachable!(),
        }
    };
    let fields = [Field::Label, Field::Assignee, Field::Author, Field::Project, Field::Status, Field::Cycle, Field::Priority];
    let mut rng = Rng(42);
    for case in 0..300 {
        let mut rules = Vec::new();
        for r in 0..1 + rng.below(3) {
            let mut conds = Vec::new();
            for _ in 0..1 + rng.below(2) {
                let field = rng.pick(&fields);
                let cond = match (field, rng.below(5)) {
                    (Field::Priority, 3) => FieldCondition::priority_at_least(rng.pick(&Priority::ALL)),
                    (Field::Priority, 4) => FieldCondition::priority_at_most(rng.pick(&Priority::ALL)),
                    (_, 0) => FieldCondition::none_of(field, [rng.pick(&values(field))]),
                    (Field::Label, 1) => FieldCondition::all_of(field, [rng.pick(&values(field)), rng.pick(&values(field))]),
                    _ => FieldCondition::any_of(field, [rng.pick(&values(field)), rng.pick(&values(field))]),
                };
                conds.push(cond);
            }
            let matcher = Condition::Fields(conds);
            let mut rule = if rng.below(4) == 0 {
                BoardRule::exclude(format!("x{r}"), matcher)
            } else {
                BoardRule::include(format!("r{r}"), matcher)
            };
            rule.enabled = rng.below(8) != 0;
            rules.push(rule);
        }
        let filter = compile::scope_filter("team-eng", &compile::rules_expr(&rules, &res)).map(Value::Object);
        for issue in &issues {
            let linear: LinearIssue = serde_json::from_value(issue.clone()).unwrap();
            let want = evaluate(&rules, &compile::linear_facts(&linear), &res).on_board;
            let got = filter.as_ref().is_some_and(|f| crate::tracker_sim::linear::eval(issue, f));
            assert_eq!(got, want, "case {case}: {} under {rules:#?}\nfilter: {filter:?}", issue["identifier"]);
        }
    }
}

fn rules_conn(yaml: &str) -> LinearConnection {
    yaml_serde::from_str(yaml).unwrap()
}

/// U4: an issue that stops matching stays on the board while work is under
/// way (active or later), and leaves when it hasn't started; deltas run the
/// evaluator, and a rules edit reads the board whole.
#[test]
fn a_delta_holds_started_work_that_stops_matching_and_a_rules_edit_reads_cold() {
    let env = env();
    let sim = &env.sim;
    let bug = json!({ "labels": { "nodes": [{ "id": "label-bug" }] } });
    let waiting = sim.seed("waiting", "state-todo", 1.0, bug.clone());
    let started = sim.seed("started", "state-progress", 2.0, bug.clone());
    sim.seed("feature", "state-todo", 3.0, json!({}));
    let bugs = rules_conn("team: ENG\nrules:\n  - name: Bugs\n    match:\n      label: bug\n");
    let store = env.store(bugs.clone());

    let cold = store.refresh_board(None, &[]).unwrap();
    assert_eq!(ids(&cold.board), ["eng-1", "eng-2"]);
    let rules = cold.rules.as_ref().unwrap();
    assert_eq!(rules.matched["eng-1"], ["Bugs"]);
    let since = t0() + ChronoDuration::seconds(sim.w().clock);
    let reads = sim.calls("Issues").len();

    // Both lose the label: the unstarted one leaves, the started one is held.
    for uuid in [&waiting, &started] {
        sim.edit(uuid, |i| i["labels"] = json!({ "nodes": [] }));
    }
    let warm = store.refresh_board(Some(since), &cold.board).unwrap();
    assert_eq!(sim.calls("Issues").len(), reads + 1, "one delta read");
    assert_eq!(ids(&warm.board), ["eng-2"]);
    let rules = warm.rules.as_ref().unwrap();
    assert!(rules.held.contains("eng-2"));
    assert!(rules.unmatched.contains("eng-1"));
    // A held issue is still found by id.
    assert!(store.get("eng-2").unwrap().is_some());

    // A rules edit (now everything but bugs) reads the board whole: one
    // query that also reads back the previous board's issues.
    let edited = rules_conn("team: ENG\nrules:\n  - name: No bugs\n    exclude: true\n    match:\n      label: bug\n");
    let store = env.store(edited);
    let reads = sim.calls("Issues").len();
    let read = store.refresh_board(Some(since), &warm.board).unwrap();
    let calls = sim.calls("Issues");
    assert_eq!(calls.len(), reads + 1);
    assert_eq!(calls.last().unwrap().var("includeArchived"), false, "a cold read, not a delta");
    let mut on = ids(&read.board);
    on.sort();
    assert_eq!(on, ["eng-1", "eng-2", "eng-3"]);
}

/// A create under a rule sets what the rule needs; one no rule would show is
/// refused before anything is written.
#[test]
fn a_create_meets_the_rule_and_one_no_rule_shows_is_refused() {
    let env = env();
    let conn = rules_conn(
        "team: ENG\nrules:\n  - name: Shelbi bugs\n    match:\n      project: Shelbi\n      label: bug\n      priority: high\n",
    );
    let store = env.store(conn);
    let mut ask = spec("planned", Column::todo());
    ask.rule_ask = Some(crate::RuleAsk::cli());
    let added = store.add_with_assignees(ask).unwrap();
    assert!(added.warnings.is_empty(), "{:?}", added.warnings);
    let input = env.sim.calls("IssueCreate").last().unwrap().var("input").clone();
    assert_eq!(input["projectId"], "proj-shelbi");
    assert_eq!(input["labelIds"], json!(["label-bug"]));
    assert_eq!(input["priority"], 2);
    assert_eq!(input["assigneeId"], "user-ada", "no assignee condition: the viewer's");

    let excluded = rules_conn(
        "team: ENG\nrules:\n  - name: Mine\n    match:\n      assignee: me\n  - name: Not mine\n    exclude: true\n    match:\n      assignee: me\n",
    );
    let creates = env.sim.calls("IssueCreate").len();
    let mut ask = spec("refused", Column::todo());
    ask.rule_ask = Some(crate::RuleAsk::cli());
    assert!(env.store(excluded).add(ask).is_err());
    assert_eq!(env.sim.calls("IssueCreate").len(), creates, "nothing written");
}

/// A `cycle: current` rule compiles to the current cycle's id (the resolver
/// re-reads it once the cycle ends: `linear_client::rules`).
#[test]
fn a_current_cycle_rule_selects_the_current_cycle() {
    let env = env();
    let sim = &env.sim;
    sim.seed("this cycle", "state-todo", 1.0, json!({ "cycle": { "id": "cycle-8", "number": 8 } }));
    sim.seed("next cycle", "state-todo", 2.0, json!({ "cycle": { "id": "cycle-9", "number": 9 } }));
    sim.seed("no cycle", "state-todo", 3.0, json!({}));
    let store = env.store(rules_conn("team: ENG\nrules:\n  - name: Now\n    match:\n      cycle: current\n"));
    assert_eq!(ids(&store.refresh_board(None, &[]).unwrap().board), ["eng-1"]);
    let filter = sim.calls("Issues").last().unwrap().var("filter").clone();
    assert_eq!(term(&filter, "cycle")["id"]["eq"], "cycle-8");
}
