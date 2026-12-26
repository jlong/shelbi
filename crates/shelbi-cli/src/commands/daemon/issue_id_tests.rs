//! Which Shelbi id a GitHub issue has, end to end on the `gh` stub: the
//! `shelbi:id/*` label decides, an issue without one goes by its number and is
//! under the board rules whatever its text says, and an id two open issues
//! share is reported and acted on by nobody until it is fixed.

use serde_json::json;
use shelbi_core::Column;
use shelbi_state::{IssueFields, IssueStore, NewIssue, PrioMove};

use super::rule_settings_tests::{native, on_board, write_workflows, P};
use super::{gh_issue, Rig};

/// 60 characters: its label is shortened, and the text carries the whole id.
const LONG: &str = "rework-the-settings-page-so-every-section-loads-on-its-own-a";

const BUG_RULES: &str = "    rules:\n      - name: Bugs\n        match: { label: bug }\n        workflow: bugfix\n";

fn block(yaml: &str) -> String {
    format!("Text.\n\n<!-- shelbi:begin -->\n```yaml\n{yaml}\n```\n<!-- shelbi:end -->\n")
}

/// An issue with `labels` and a settings block in its text.
fn with_block(n: i64, labels: &[&str], yaml: &str) -> serde_json::Value {
    let mut issue = native(n, labels, &["ada"]);
    issue["body"] = json!(block(yaml));
    issue
}

fn rig(tag: &str, rules: &str, issues: Vec<serde_json::Value>) -> Rig {
    let rig = Rig::new(tag, rules);
    write_workflows();
    rig.world.lock().unwrap().issues = issues;
    rig.tick();
    rig
}

fn store() -> Box<dyn IssueStore> {
    shelbi_state::raw_issue_store_for(P).unwrap()
}

fn labels(rig: &Rig, n: i64) -> Vec<String> {
    let w = rig.world.lock().unwrap();
    let issue = w.issues.iter().find(|i| i["number"] == n).unwrap();
    issue["labels"].as_array().unwrap().iter().map(|l| l["name"].as_str().unwrap().to_string()).collect()
}

fn body(rig: &Rig, n: i64) -> String {
    let w = rig.world.lock().unwrap();
    w.issues.iter().find(|i| i["number"] == n).unwrap()["body"].as_str().unwrap().to_string()
}

fn comments(rig: &Rig, n: i64) -> usize {
    rig.world.lock().unwrap().comments.get(&n).map_or(0, Vec::len)
}

fn new_issue(id: &str) -> NewIssue {
    NewIssue::new(id, id, Column::todo(), "Text.")
}

/// What `shelbi issue start <id>` is refused with.
fn start_error(id: &str) -> String {
    let kind = shelbi_proto::control::MutationKind::Start {
        workspace: Some("alpha".into()),
        branch: None,
        reason: None,
        force: false,
        take: false,
    };
    shelbi_orchestrator::mutate::apply(P, id, &kind, &mut shelbi_orchestrator::mutate::NullSink, &mut || Ok(()))
        .unwrap_err()
        .to_string()
}

#[test]
fn an_id_only_in_the_text_is_not_the_issues_id_whichever_loads_first() {
    for swap in [false, true] {
        let mut issues =
            vec![gh_issue(1, "fix-login", "in-progress", &[], &["ada"]), with_block(2, &[], "id: fix-login\nbranch: x/y")];
        if swap {
            issues.reverse();
        }
        let rig = rig("text-id", "", issues);
        assert_eq!(rig.ids(), ["2", "fix-login"]);
        assert_eq!(rig.index().numbers["fix-login"], 1);
        assert_eq!(rig.index().numbers["2"], 2);

        let store = store();
        assert_eq!(store.get("fix-login").unwrap().unwrap().home.identifier(), Some("#1"));
        assert_eq!(store.get("2").unwrap().unwrap().home.identifier(), Some("#2"));
        store.move_status("fix-login", &Column::review(), "test").unwrap();
        store.add_comment("fix-login", "hi").unwrap();
        assert!(labels(&rig, 1).contains(&"shelbi:status/review".to_string()));
        assert!(labels(&rig, 2).is_empty());
        assert_eq!((comments(&rig, 1), comments(&rig, 2)), (1, 0));
    }
}

#[test]
fn an_id_in_the_text_that_the_label_does_not_match_leaves_the_issue_its_number() {
    let rig = rig("mismatch", "", vec![with_block(7, &["shelbi:id/one"], "id: another")]);
    assert_eq!(rig.ids(), ["7"]);
    let store = store();
    assert_eq!(store.get("7").unwrap().unwrap().task.id, "7");
    assert!(store.get("another").unwrap().is_none());
    // The label is taken, so no second issue is made under it.
    assert!(store.add(new_issue("one")).is_err());
}

#[test]
fn a_block_without_an_id_label_leaves_the_issue_under_the_rules() {
    let rig = rig("block-rules", BUG_RULES, vec![with_block(1, &["bug"], "workflow: other\nbranch: x/y\npriority: 4")]);
    let card = on_board(1);
    assert_eq!(card.task.id, "1");
    assert_eq!(card.task.workflow.as_deref(), Some("bugfix"));
    assert_eq!(card.task.column, Column::todo(), "bugfix starts at todo");
    assert_eq!(card.task.branch, None);
    assert_eq!(card.task.priority, 0);
    assert!(card.body.contains("workflow: other"), "the text shows it: {}", card.body);
    let read = store().get("1").unwrap().unwrap();
    assert_eq!((read.task.workflow, read.task.column, read.body), (card.task.workflow, card.task.column, card.body));
    assert_eq!(rig.ids(), ["1"]);
}

#[test]
fn an_id_two_open_issues_share_is_reported_and_refused_whichever_loads_first() {
    for (id, swap) in [("fix-login", false), ("fix-login", true), (LONG, false), (LONG, true)] {
        let rig = rig("shared", "", vec![gh_issue(9, "other", "todo", &[], &["ada"])]);
        store().add(new_issue(id)).unwrap();
        let first = rig.index().numbers[id];
        // Known by number before the second one shows up.
        assert!(store().get(id).unwrap().is_some());
        {
            let mut w = rig.world.lock().unwrap();
            let mut copy = w.issues.iter().find(|i| i["number"] == first).unwrap().clone();
            copy["number"] = json!(30);
            w.issues.push(copy);
            if swap {
                w.issues.reverse();
            }
            w.touch(30);
        }
        rig.tick();

        let index = rig.index();
        assert_eq!(rig.ids(), ["other"], "neither is on the board");
        let notice = index.rules_notice().unwrap();
        let named = |text: &str| {
            assert!(text.contains(&format!("#{first}")) && text.contains("#30") && text.contains(id), "{text}");
            assert!(text.contains("shelbi:id/") && text.contains("label"), "it says how to fix it: {text}");
        };
        named(&notice);
        assert!(rig.events().contains("shared-id"), "{}", rig.events());

        for reference in [id, "#30"] {
            named(&format!("{:?}", super::why(reference).outcome));
        }

        let store = store();
        named(&store.get(id).unwrap_err().to_string());
        named(&store.move_status(id, &Column::review(), "test").unwrap_err().to_string());
        named(&store.add_comment(id, "hi").unwrap_err().to_string());
        named(&store.list_comments(id).unwrap_err().to_string());
        named(&store.claim(id).unwrap_err().to_string());
        named(&store.delete(id).unwrap_err().to_string());
        named(&store.add(new_issue(id)).unwrap_err().to_string());
        let assign = IssueFields { assigned_to: Some(Some("alpha".into())), ..Default::default() };
        named(&store.set_fields(id, assign).unwrap_err().to_string());
        assert_eq!(shelbi_state::get_task_assignment(P, id).unwrap(), None);
        named(&start_error(id));
        assert_eq!((comments(&rig, first), comments(&rig, 30)), (0, 0));
        assert!(!labels(&rig, first).contains(&"shelbi:status/review".to_string()));
        // The other issues are not caught up in it.
        store.set_priority("other", PrioMove::Top).unwrap();

        // One label removed: the id works at once, and the board follows.
        rig.edit(30, |i| i["labels"] = json!([]));
        assert_eq!(store.get(id).unwrap().unwrap().home.identifier(), Some(format!("#{first}").as_str()));
        rig.tick();
        let mut want = vec!["30".to_string(), id.to_string(), "other".to_string()];
        want.sort();
        assert_eq!(rig.ids(), want);
        assert_eq!(rig.index().rules_notice(), None);
    }
}

#[test]
fn issues_shelbi_made_keep_their_ids_on_every_path() {
    let rig = rig("made", "", vec![native(1, &["bug"], &["ada"])]);
    let store = store();
    for id in ["fix-login", LONG] {
        store.add(NewIssue { branch: Some("x/y".into()), ..new_issue(id) }).unwrap();
        rig.tick();
        let number = rig.index().numbers[id];
        assert!(labels(&rig, number).iter().all(|l| l.len() <= 50));
        assert_eq!(rig.ids().iter().filter(|i| *i == id).count(), 1);

        // By the index's number, then by the label alone.
        for known in [true, false] {
            if !known {
                shelbi_state::github_store::clear_issue_caches_for_test();
                std::fs::remove_file(shelbi_state::board_index_path(P).unwrap()).unwrap();
            }
            let read = store.get(id).unwrap().unwrap();
            assert_eq!((read.task.id.as_str(), read.task.branch.as_deref()), (id, Some("x/y")));
            assert_eq!(store.fetch_many(&[id]).unwrap()[0].task.id, id);
            store.add_comment(id, "hi").unwrap();
            let to = if known { Column::in_progress() } else { Column::review() };
            store.move_status(id, &to, "test").unwrap().unwrap();
            store.set_fields(id, IssueFields { prefers_machine: Some(Some("m".into())), ..Default::default() }).unwrap();
            assert_eq!(store.get(id).unwrap().unwrap().task.id, id);
        }
        assert_eq!(comments(&rig, number), 2);
        rig.tick();
        assert_eq!(rig.index().numbers[id], number);
    }
}

#[test]
fn the_first_settings_shelbi_writes_bring_an_id_label_and_leave_an_older_block_as_text() {
    let mut old = with_block(1, &["bug", "shelbi:id/one"], "id: another\nworkflow: other\nlaunch: { model: opus }");
    // More labels than one page of the read carries.
    old["labels"].as_array_mut().unwrap().extend((0..12).map(|n| json!({ "name": format!("area-{n}") })));
    let rig = rig("first-write", BUG_RULES, vec![old, with_block(2, &["bug"], "branch: old/branch")]);
    let store = store();
    for n in [1, 2] {
        let id = n.to_string();
        store.set_fields(&id, IssueFields { branch: Some(Some("fix/it".into())), ..Default::default() }).unwrap();
        for tick in [false, true] {
            if tick {
                rig.tick();
            }
            let card = on_board(n);
            assert_eq!(card.task.id, id);
            assert_eq!(card.task.branch.as_deref(), Some("fix/it"));
            assert_eq!(card.task.workflow.as_deref(), Some("bugfix"), "the rule's, now its own");
            assert_eq!(card.task.launch, None);
        }
        assert!(body(&rig, n).contains("shelbi:unused"), "{}", body(&rig, n));
        let ids: Vec<String> = labels(&rig, n).into_iter().filter(|l| l.starts_with("shelbi:id/")).collect();
        assert_eq!(ids, [format!("shelbi:id/{n}")]);
        // A second write finds its own block.
        store.set_fields(&id, IssueFields { prefers_machine: Some(Some("m".into())), ..Default::default() }).unwrap();
        let read = store.get(&id).unwrap().unwrap().task;
        assert_eq!((read.branch.as_deref(), read.prefers_machine.as_deref()), (Some("fix/it"), Some("m")));
    }
    assert_eq!(labels(&rig, 1).iter().filter(|l| l.starts_with("area-")).count(), 12);
}

#[test]
fn an_id_label_on_an_issue_with_an_older_block_puts_its_settings_in_use() {
    let rig = rig("restore", BUG_RULES, vec![with_block(1, &["bug"], "workflow: other\nbranch: old/branch")]);
    assert_eq!(on_board(1).task.branch, None);
    rig.edit(1, |i| i["labels"] = json!([{ "name": "bug" }, { "name": "shelbi:id/1" }]));
    rig.tick();
    let card = on_board(1);
    assert_eq!((card.task.id.as_str(), card.task.branch.as_deref()), ("1", Some("old/branch")));
    assert_eq!(card.task.workflow.as_deref(), Some("other"));
}

#[test]
fn a_refresh_makes_one_request_whatever_the_ids_are() {
    let shared = |n| gh_issue(n, "shared", "todo", &[], &["ada"]);
    let rig = rig("requests", "", vec![shared(1), shared(2), with_block(3, &[], "id: shared"), native(4, &[], &[])]);
    let before = rig.calls().len();
    rig.tick();
    rig.tick();
    assert_eq!(rig.calls()[before..], ["BoardIndexDelta", "BoardIndexDelta"]);
    assert_eq!(rig.events().matches("shared-id").count(), 1, "said once");
    assert_eq!(rig.ids(), ["3", "4"]);
}
