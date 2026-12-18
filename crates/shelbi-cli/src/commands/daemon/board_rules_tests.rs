//! Board rules on the daemon's GitHub board refresh, end to end on the `gh`
//! stub (`Plans/tracker-matching-rules.md`, task `tmr-github-board`): the
//! user's three include rules plus an exclusion decide the published index;
//! an issue relabelled out of every rule leaves (backlog/ready) or is held
//! (work started) and is released when done; a rules edit republishes with no
//! `gh` call; a broken exclude rule is ignored with its reason recorded; and
//! a quiet board still costs one request per tick.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use serde_json::json;
use shelbi_state::board_index::{self, BoardIndex};
use shelbi_state::tracker_sim::github::{install_gh_world, GhShared, GhWorld};

use super::refresh_with_store;

/// The user's rules from the plan (§1.5), on GitHub: three include rules and
/// an exclusion.
const RULES: &str = "\
\x20   rules:
\x20     - name: My work
\x20       match:
\x20         assignee: me
\x20         label: { none: [wontfix] }
\x20     - name: Triage
\x20       match:
\x20         assignee: unassigned
\x20         label: needs-triage
\x20     - name: Bugs from support
\x20       match:
\x20         label: { all: [bug, from-support] }
\x20     - name: Private
\x20       exclude: true
\x20       match:
\x20         label: private
";

/// An isolated home with the `gh` stub installed for every store in the
/// process; both are undone on drop.
struct Rig {
    _lock: std::sync::MutexGuard<'static, ()>,
    prev: Option<String>,
    home: PathBuf,
    world: GhShared,
}

impl Rig {
    fn new(tag: &str, rules: &str) -> Self {
        let lock = crate::commands::test_support::ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let home = std::env::temp_dir().join(format!(
            "shelbi-board-rules-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
        ));
        std::fs::create_dir_all(&home).unwrap();
        let prev = std::env::var("SHELBI_HOME").ok();
        std::env::set_var("SHELBI_HOME", &home);
        let world: GhShared = Arc::new(Mutex::new(world()));
        install_gh_world(world.clone());
        let rig = Rig { _lock: lock, prev, home, world };
        rig.write_rules(rules);
        rig
    }

    /// (Re)write the project's YAML with `rules` under `issue_tracker.github`.
    fn write_rules(&self, rules: &str) {
        let projects = shelbi_state::projects_dir_in(&self.home);
        std::fs::create_dir_all(projects.join("proj")).unwrap();
        std::fs::write(
            projects.join("proj.yaml"),
            format!(
                "name: proj\nrepo: /tmp/proj\ndefault_branch: main\norchestrator:\n  runner: claude\n\
                 agent_runners:\n  claude:\n    command: claude\n    flags: []\n\
                 machines:\n  - name: local\n    kind: local\n    work_dir: /tmp/proj\nworkspaces: []\n\
                 issue_tracker:\n  backend: github\n  refresh_secs: 30\n  github:\n    repo: owner/repo\n{rules}"
            ),
        )
        .unwrap();
    }

    /// One daemon tick, through a store built from the project's config (as
    /// the daemon builds it).
    fn tick(&self) {
        let store = shelbi_state::raw_issue_store_for("proj").unwrap();
        refresh_with_store("proj", store.as_ref(), Some(30)).unwrap();
    }

    fn index(&self) -> BoardIndex {
        board_index::read_board_index("proj").expect("index written")
    }

    fn ids(&self) -> Vec<String> {
        let mut ids: Vec<String> = self.index().board.into_iter().map(|f| f.task.id).collect();
        ids.sort();
        ids
    }

    fn calls(&self) -> Vec<String> {
        self.world.lock().unwrap().graphql_calls.clone()
    }

    fn events(&self) -> String {
        std::fs::read_to_string(shelbi_state::events_log_path().unwrap()).unwrap_or_default()
    }

    /// Change issue `n` on "GitHub" and mark it touched.
    fn edit(&self, n: i64, f: impl FnOnce(&mut serde_json::Value)) {
        let mut w = self.world.lock().unwrap();
        let issue = w.issues.iter_mut().find(|i| i["number"] == n).expect("issue exists");
        f(issue);
        w.touch(n);
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        shelbi_state::clear_test_gh_runner();
        match self.prev.take() {
            Some(v) => std::env::set_var("SHELBI_HOME", v),
            None => std::env::remove_var("SHELBI_HOME"),
        }
        let _ = std::fs::remove_dir_all(&self.home);
    }
}

/// One open issue in the stub: `shelbi:id/<id>`, a status label, `labels`,
/// and `assignees` (the stub's viewer is `ada`).
fn gh_issue(n: i64, id: &str, status: &str, labels: &[&str], assignees: &[&str]) -> serde_json::Value {
    let mut all: Vec<serde_json::Value> =
        vec![json!({ "name": format!("shelbi:id/{id}") }), json!({ "name": format!("shelbi:status/{status}") })];
    all.extend(labels.iter().map(|l| json!({ "name": l })));
    json!({
        "number": n, "title": id, "body": "", "state": "open",
        "labels": all,
        "assignees": assignees.iter().map(|a| json!({ "login": a })).collect::<Vec<_>>(),
        "user": { "login": "sam" },
        "created_at": "2026-08-01T00:00:00Z", "updated_at": "2026-08-01T00:00:00Z",
    })
}

fn world() -> GhWorld {
    let mut world = GhWorld::default();
    world.issues = vec![
            gh_issue(1, "mine-a", "todo", &[], &["ada"]),
            gh_issue(2, "triage-b", "backlog", &["needs-triage"], &[]),
            gh_issue(3, "support-c", "backlog", &["bug", "from-support"], &[]),
            gh_issue(4, "private-d", "todo", &["private"], &["ada"]),
            gh_issue(5, "other-e", "todo", &["enhancement"], &["bob"]),
            gh_issue(6, "wontfix-f", "todo", &["wontfix"], &["ada"]),
            gh_issue(7, "active-g", "in-progress", &[], &["ada"]),
    ];
    world
}

#[test]
fn three_include_rules_and_an_exclusion_publish_exactly_their_issues() {
    let rig = Rig::new("membership", RULES);
    rig.tick();
    assert_eq!(rig.ids(), ["active-g", "mine-a", "support-c", "triage-b"]);
    let idx = rig.index();
    assert_eq!(idx.matched.get("mine-a"), Some(&vec!["My work".to_string()]));
    assert_eq!(idx.matched.get("triage-b"), Some(&vec!["Triage".to_string()]));
    assert_eq!(idx.matched.get("support-c"), Some(&vec!["Bugs from support".to_string()]));
    assert!(idx.held.is_empty());
    assert!(idx.rule_notices.is_empty(), "{:?}", idx.rule_notices);
    assert!(idx.rules_fingerprint.is_some());
    // The numbers cover exactly the published board.
    assert_eq!(idx.numbers.keys().cloned().collect::<Vec<_>>(), rig.ids());
    // The scan cache holds every open issue, matched or not.
    let scan = shelbi_state::board_rules::read_tracker_scan("proj").expect("scan written");
    assert_eq!(scan.issues.len(), 7);
}

#[test]
fn no_rules_publishes_every_open_issue_and_writes_no_membership_lines() {
    let rig = Rig::new("no-rules", "");
    rig.tick();
    assert_eq!(rig.ids().len(), 7);
    assert!(rig.index().matched.is_empty());
    rig.edit(1, |i| i["labels"].as_array_mut().unwrap().push(json!({ "name": "wontfix" })));
    rig.tick();
    assert_eq!(rig.ids().len(), 7);
    let events = rig.events();
    assert!(!events.contains("issue-left-board") && !events.contains("issue-joined-board"), "{events}");
    // No rule names anything, so no name check is ever made.
    assert!(!rig.calls().iter().any(|c| c.starts_with("BoardRules")), "{:?}", rig.calls());
}

#[test]
fn an_issue_relabelled_out_of_every_rule_leaves_in_ready_and_is_held_once_started() {
    let rig = Rig::new("relabel", RULES);
    rig.tick();
    // `mine-a` is in todo (ready): relabelled wontfix, it leaves on the next delta.
    rig.edit(1, |i| i["labels"].as_array_mut().unwrap().push(json!({ "name": "wontfix" })));
    // `active-g` is in progress: relabelled wontfix, it is held with its note.
    rig.edit(7, |i| i["labels"].as_array_mut().unwrap().push(json!({ "name": "wontfix" })));
    rig.tick();
    assert_eq!(rig.calls().last().map(String::as_str), Some("BoardIndexDelta"));
    assert_eq!(rig.ids(), ["active-g", "support-c", "triage-b"]);
    let idx = rig.index();
    assert!(idx.held.contains("active-g"), "work started: held");
    assert!(!idx.matched.contains_key("active-g"));
    assert!(idx.left_unmatched("mine-a"), "left unmatched, not deleted: {:?}", idx.left);
    let events = rig.events();
    assert!(events.contains("project=proj issue-left-board id=mine-a reason=unmatched"), "{events}");
    assert!(!events.contains("issue-left-board id=active-g"), "{events}");

    // Done: the issue closes on GitHub and the hold is released.
    rig.edit(7, |i| {
        i["state"] = json!("closed");
        i["state_reason"] = json!("completed");
    });
    rig.tick();
    assert_eq!(rig.ids(), ["support-c", "triage-b"]);
    assert!(rig.index().held.is_empty());
}

#[test]
fn a_started_issue_moved_back_to_backlog_while_unmatched_drops_off() {
    let rig = Rig::new("hold-ends", RULES);
    rig.tick();
    rig.edit(7, |i| i["labels"].as_array_mut().unwrap().push(json!({ "name": "wontfix" })));
    rig.tick();
    assert!(rig.index().held.contains("active-g"));
    rig.edit(7, |i| {
        let labels = i["labels"].as_array_mut().unwrap();
        labels.retain(|l| !l["name"].as_str().unwrap().starts_with("shelbi:status/"));
        labels.push(json!({ "name": "shelbi:status/backlog" }));
    });
    rig.tick();
    assert!(!rig.ids().contains(&"active-g".to_string()));
    assert!(rig.events().contains("issue-left-board id=active-g reason=unmatched"));
}

#[test]
fn an_issue_that_starts_matching_joins_with_its_rule() {
    let rig = Rig::new("join", RULES);
    rig.tick();
    rig.edit(5, |i| i["labels"].as_array_mut().unwrap().push(json!({ "name": "needs-triage" })));
    rig.edit(5, |i| i["assignees"] = json!([]));
    rig.tick();
    assert!(rig.ids().contains(&"other-e".to_string()));
    let events = rig.events();
    assert!(events.contains(r#"project=proj issue-joined-board id=other-e rule="Triage""#), "{events}");
}

#[test]
fn a_rules_edit_republishes_from_the_scan_without_a_gh_call() {
    let rig = Rig::new("edit", RULES);
    rig.tick();
    let before = rig.calls().len();
    let fetched_at = rig.index().fetched_at;
    // Turn the Private exclusion off and drop the Triage rule.
    let edited = RULES
        .replace("        exclude: true\n", "        exclude: true\n        enabled: false\n")
        .replace(
            "      - name: Triage\n        match:\n          assignee: unassigned\n          label: needs-triage\n",
            "",
        );
    assert_ne!(edited, RULES);
    rig.write_rules(&edited);
    rig.tick();
    assert_eq!(rig.calls().len(), before, "no gh call: {:?}", &rig.calls()[before..]);
    assert_eq!(rig.ids(), ["active-g", "mine-a", "private-d", "support-c"]);
    let idx = rig.index();
    assert_eq!(idx.fetched_at, fetched_at, "a republish keeps the delta watermark");
    let events = rig.events();
    assert!(events.contains("project=proj board-rules-changed joined=1 left=1"), "{events}");
    assert!(!events.contains("issue-joined-board"), "a rules edit writes one summary: {events}");
    // The next tick is an ordinary delta.
    rig.tick();
    assert_eq!(rig.calls()[before..], ["BoardIndexDelta".to_string()]);
}

#[test]
fn a_broken_exclude_rule_is_ignored_with_its_reason_and_the_board_keeps_refreshing() {
    let rules = format!(
        "{RULES}\x20     - name: Archived\n\x20       exclude: true\n\x20       match:\n\x20         label: archived-2019\n"
    );
    let rig = Rig::new("broken", &rules);
    rig.tick();
    assert_eq!(rig.ids(), ["active-g", "mine-a", "support-c", "triage-b"]);
    let idx = rig.index();
    assert_eq!(idx.rule_notices.len(), 1, "{:?}", idx.rule_notices);
    assert_eq!(idx.rule_notices[0].rule, "Archived");
    assert!(idx.rule_notices[0].reason.contains("label `archived-2019`, which doesn't exist"));
    let notice = idx.rules_notice().unwrap();
    assert!(notice.starts_with("Rule `Archived` is ignored"), "{notice}");
    let check = shelbi_state::board_rules::read_github_rules_cache("proj").expect("name check cached");
    assert!(check.missing.iter().any(|m| m.name == "archived-2019"));
    // The board keeps refreshing: a later change still lands.
    rig.edit(5, |i| i["labels"].as_array_mut().unwrap().push(json!({ "name": "from-support" })));
    rig.edit(5, |i| i["labels"].as_array_mut().unwrap().push(json!({ "name": "bug" })));
    rig.tick();
    assert!(rig.ids().contains(&"other-e".to_string()));
    assert_eq!(rig.index().rule_notices.len(), 1);
    // The banner carries it as a non-blocking notice.
    let report = shelbi_state::read_board_report("proj").unwrap();
    let banner = report.freshness.banner().unwrap();
    assert!(banner.contains("Rule `Archived` is ignored"), "{banner}");
}

#[test]
fn a_quiet_board_costs_one_request_per_tick_with_rules_as_without() {
    let quiet = |rules: &str| {
        let rig = Rig::new("quiet", rules);
        rig.tick();
        rig.tick();
        let settled = rig.calls().len();
        for _ in 0..5 {
            rig.tick();
        }
        rig.calls()[settled..].to_vec()
    };
    let with_rules = quiet(RULES);
    let without = quiet("");
    assert_eq!(with_rules, vec!["BoardIndexDelta".to_string(); 5]);
    assert_eq!(with_rules, without);
}

#[test]
fn project_conditions_without_read_project_are_reported_and_the_board_still_reads() {
    let rules = "\
\x20   rules:
\x20     - name: Roadmap
\x20       match:
\x20         project: Roadmap
\x20     - name: Bugs
\x20       match:
\x20         label: bug
";
    let rig = Rig::new("no-scope", rules);
    rig.world.lock().unwrap().no_project_scope = true;
    rig.tick();
    assert_eq!(rig.ids(), ["support-c"], "the label rule still works");
    let idx = rig.index();
    assert_eq!(idx.rule_notices.len(), 1, "{:?}", idx.rule_notices);
    let notice = idx.rule_notices[0].describe();
    assert!(notice.starts_with("Rule `Roadmap` can't match"), "{notice}");
    assert!(notice.contains("read:project"), "{notice}");
    let check = shelbi_state::board_rules::read_github_rules_cache("proj").unwrap();
    assert!(check.projects_scope_missing);
    // The board query never asked for project membership (which the stub
    // refuses), so the read stayed on GraphQL rather than the REST fallback.
    assert!(!idx.rest_fallback);
    rig.tick();
    assert_eq!(rig.calls().last().map(String::as_str), Some("BoardIndexDelta"));
}

#[test]
fn project_conditions_match_through_project_membership() {
    let rules = "\
\x20   rules:
\x20     - name: Roadmap
\x20       match:
\x20         project: Roadmap
";
    let rig = Rig::new("projects", rules);
    {
        let mut w = rig.world.lock().unwrap();
        let roadmap = json!({ "number": 3, "title": "Roadmap", "owner": { "login": "owner" } });
        w.projects = vec![roadmap.clone()];
        w.issues[4]["projects"] = json!([roadmap]);
    }
    rig.tick();
    assert_eq!(rig.ids(), ["other-e"]);
    assert_eq!(rig.index().matched.get("other-e"), Some(&vec!["Roadmap".to_string()]));
    let scan = shelbi_state::board_rules::read_tracker_scan("proj").unwrap();
    assert!(scan.with_projects);
}

#[test]
fn done_history_is_the_matched_sets_history() {
    let rig = Rig::new("history", RULES);
    {
        let mut w = rig.world.lock().unwrap();
        for (n, id, labels) in [(20, "done-bug", vec!["bug", "from-support"]), (21, "done-other", vec!["enhancement"])] {
            let mut issue = gh_issue(n, id, "done", &labels, &[]);
            issue["state"] = json!("closed");
            issue["state_reason"] = json!("completed");
            w.issues.push(issue);
        }
    }
    let store = shelbi_state::raw_issue_store_for("proj").unwrap();
    let page = store.closed_page(None).unwrap();
    let ids: Vec<String> = page.issues.into_iter().map(|f| f.task.id).collect();
    assert_eq!(ids, ["done-bug"]);
    assert!(page.next_cursor.is_none());
}
