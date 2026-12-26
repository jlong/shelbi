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

/// Answer deltas as GitHub does: every issue whose `updatedAt`, in whole
/// seconds, is at or after `since` as sent. Records how many each one returned.
fn honest_deltas(world: &GhShared) -> Arc<Mutex<Vec<usize>>> {
    let returned = Arc::new(Mutex::new(Vec::new()));
    let answer = shelbi_state::tracker_sim::github::gh_world_runner(world.clone());
    let (world, counts) = (world.clone(), returned.clone());
    shelbi_state::set_test_gh_runner(move |args| {
        if args.iter().any(|a| a.contains("query BoardIndexDelta")) {
            let parse = |s: &str| chrono::DateTime::parse_from_rfc3339(s).unwrap();
            let since = parse(args.iter().find_map(|a| a.strip_prefix("since=")).expect("a delta sends since"));
            let mut w = world.lock().unwrap();
            w.touched = w
                .issues
                .iter()
                .filter(|i| parse(i["updated_at"].as_str().unwrap()) >= since)
                .filter_map(|i| i["number"].as_i64())
                .collect();
            counts.lock().unwrap().push(w.touched.len());
        }
        answer(args)
    });
    returned
}

/// A dispatch written in the same second a refresh started (2026-12-24, issue
/// #2964): the refresh had already read, and the next one asked for changes
/// since a fraction of a second after the write's whole-second `updatedAt`, so
/// GitHub left it out and the published board went back to `todo` until the
/// next cold read.
#[test]
fn a_change_in_the_second_a_refresh_starts_reaches_the_next_one() {
    let rig = Rig::new("same-second", "");
    rig.tick();
    let returned = honest_deltas(&rig.world);
    let column = || {
        let board = rig.index().board;
        board.iter().find(|f| f.task.id == "mine-a").expect("on the board").task.column.to_string()
    };
    assert_eq!(column(), "todo");
    let refreshed_lines = || rig.events().matches("board refreshed=").count();

    // The refresh started at 0.3 s into a second; the write lands later in it.
    let second = chrono::SubsecRound::trunc_subsecs(chrono::Utc::now(), 0);
    let started = second + chrono::Duration::milliseconds(300);
    let mut idx = rig.index();
    idx.fetched_at = started.to_rfc3339();
    board_index::write_board_index("proj", &idx).unwrap();
    let store = shelbi_state::raw_issue_store_for("proj").unwrap();
    store.move_status("mine-a", &shelbi_core::Column::in_progress(), "test").unwrap();
    rig.world.lock().unwrap().issues[0]["updated_at"] = json!(second.format("%Y-%m-%dT%H:%M:%SZ").to_string());
    assert_eq!(column(), "in_progress", "the write publishes itself");
    let before = refreshed_lines();

    rig.tick();
    assert_eq!(column(), "in_progress", "the next refresh keeps it");
    assert_eq!(*returned.lock().unwrap(), [1], "it returned the changed issue and no other");
    assert_eq!(refreshed_lines(), before, "nothing changed since the write, so nothing is announced");

    // Asked again within that second, it comes back once more and is still not
    // news; a refresh from any later second doesn't read it at all.
    for (since, reads) in [(started, 1), (second + chrono::Duration::milliseconds(1300), 0)] {
        let mut idx = rig.index();
        idx.fetched_at = since.to_rfc3339();
        board_index::write_board_index("proj", &idx).unwrap();
        rig.tick();
        assert_eq!(returned.lock().unwrap().last(), Some(&reads));
        assert_eq!(refreshed_lines(), before);
    }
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

// --- `shelbi issue why` (`Plans/tracker-matching-rules.md` §5, task `tmr-why`) ---

use shelbi_core::matching::{HeldBy, IssueWhy, WhyOutcome};

fn why(reference: &str) -> IssueWhy {
    shelbi_state::issue_why::issue_why("proj", reference).unwrap()
}

fn why_json(reference: &str) -> serde_json::Value {
    serde_json::to_value(why(reference)).unwrap()
}

#[test]
fn issue_why_explains_matched_excluded_and_unmatched_issues_without_a_gh_call() {
    let rig = Rig::new("why", RULES);
    rig.tick();
    let calls = rig.calls().len();

    // Matched, by number, by id and by URL.
    let mine = why("#1");
    assert_eq!(mine.outcome, WhyOutcome::Matched { rules: vec!["My work".into()] });
    assert_eq!(why("mine-a").outcome, mine.outcome);
    assert_eq!(why("https://github.com/owner/repo/issues/1").outcome, mine.outcome);
    let text = mine.text();
    assert!(text.starts_with("#1  mine-a"), "{text}");
    assert!(text.lines().next().unwrap().ends_with("on the board"), "{text}");
    assert!(text.contains("  on the board through My work\n"), "{text}");
    assert!(text.contains("✓ My work") && text.contains("assignee is me") && text.contains("✓ (ada)"), "{text}");
    let j = why_json("#1");
    assert_eq!(j["outcome"], json!({ "kind": "matched", "rules": ["My work"] }));
    assert_eq!(j["reason"], "on the board through My work");
    assert_eq!(j["id"], "mine-a");
    assert_eq!(j["tracker_ref"], "#1");
    assert_eq!(j["trace"]["rules"][0]["condition"]["fields"][0]["actual"], json!(["ada"]));

    // Excluded.
    let private = why("#4");
    assert_eq!(private.outcome, WhyOutcome::Excluded { rules: vec!["Private".into()] });
    assert!(private.text().contains("  not on the board: hidden by Private\n"), "{}", private.text());
    assert!(private.text().contains("→ hides it"), "{}", private.text());
    let j = why_json("#4");
    assert_eq!(j["outcome"], json!({ "kind": "excluded", "rules": ["Private"] }));
    assert_eq!(j["reason"], "not on the board: hidden by Private");
    assert_eq!(j["on_board"], false);

    // No rule matches.
    let other = why("other-e");
    assert_eq!(other.outcome, WhyOutcome::NotMatched);
    assert!(other.text().contains("  not on the board: no board rule matches it\n"));
    assert_eq!(why_json("other-e")["outcome"], json!({ "kind": "not_matched" }));

    // All of it from the scan cache: no request.
    assert_eq!(rig.calls().len(), calls, "{:?}", rig.calls());
}

#[test]
fn issue_why_says_a_held_issue_is_kept_while_work_is_under_way() {
    let rig = Rig::new("why-held", RULES);
    rig.tick();
    rig.edit(7, |i| i["labels"].as_array_mut().unwrap().push(json!({ "name": "wontfix" })));
    rig.tick();
    assert!(rig.index().held.contains("active-g"));

    let held = why("#7");
    assert_eq!(held.outcome, WhyOutcome::Held { by: HeldBy::Status("In Progress".into()) });
    assert!(held.on_board);
    let text = held.text();
    assert!(text.lines().next().unwrap().ends_with("held on the board"), "{text}");
    assert!(text.contains("  held: no longer matches, kept while it is In Progress\n"), "{text}");
    assert!(text.contains("label has none of wontfix") && text.contains("✗ (has wontfix)"), "{text}");
    let j = why_json("#7");
    assert_eq!(j["outcome"], json!({ "kind": "held", "by": { "kind": "status", "name": "In Progress" } }));
    assert_eq!(j["reason"], "held: no longer matches, kept while it is In Progress");

    // A workspace on it is named instead.
    shelbi_state::set_task_assignment("proj", "active-g", Some("alpha")).unwrap();
    assert_eq!(why("active-g").reason, "held: no longer matches, kept while alpha is working on it");
    assert_eq!(why_json("active-g")["outcome"]["by"], json!({ "kind": "workspace", "name": "alpha" }));

    // The index carries what the pane needs to say the same with no read.
    let idx = rig.index();
    let tf = idx.board.iter().find(|f| f.task.id == "active-g").unwrap();
    let pane = idx.membership().expect("rules").why(tf, "In Progress").expect("facts stamped");
    assert_eq!(pane.outcome, WhyOutcome::Held { by: HeldBy::Status("In Progress".into()) });
}

#[test]
fn issue_why_reads_a_closed_issue_a_pull_request_and_a_missing_number_fresh() {
    let rig = Rig::new("why-fresh", RULES);
    {
        let mut w = rig.world.lock().unwrap();
        let mut done = gh_issue(20, "done-bug", "done", &["bug", "from-support"], &[]);
        done["state"] = json!("closed");
        done["state_reason"] = json!("completed");
        w.issues.push(done);
        // A pull request: never in a board read (neither open nor closed).
        let mut pr = gh_issue(21, "a-pr", "todo", &[], &["ada"]);
        pr["state"] = json!("merged");
        pr["pull_request"] = json!({ "url": "https://api.github.com/repos/owner/repo/pulls/21" });
        w.issues.push(pr);
    }
    rig.tick();

    let done = why("#20");
    assert!(done.closed);
    assert_eq!(done.outcome, WhyOutcome::Matched { rules: vec!["Bugs from support".into()] });
    assert!(done.text().lines().next().unwrap().ends_with("closed · on the board"), "{}", done.text());
    assert_eq!(why_json("#20")["closed"], true);
    assert_eq!(rig.calls().last().map(String::as_str), Some("IssueWhy"));

    let pr = why("#21");
    assert_eq!(pr.outcome, WhyOutcome::PullRequest);
    assert!(pr.text().contains("  a pull request: the board shows issues only\n"), "{}", pr.text());
    assert_eq!(why_json("#21")["outcome"], json!({ "kind": "pull_request" }));
    // A pull request URL needs no read at all.
    let before = rig.calls().len();
    assert_eq!(why("https://github.com/owner/repo/pull/21").outcome, WhyOutcome::PullRequest);
    assert_eq!(rig.calls().len(), before);

    let missing = why("#999");
    assert_eq!(missing.outcome, WhyOutcome::Unresolved { problem: "no issue #999 in owner/repo".into() });
    assert!(missing.text().contains("  unresolved reference: no issue #999 in owner/repo\n"), "{}", missing.text());
    let j = why_json("#999");
    assert_eq!(j["outcome"], json!({ "kind": "unresolved", "problem": "no issue #999 in owner/repo" }));
    assert_eq!(j["reason"], "unresolved reference: no issue #999 in owner/repo");
}

#[test]
fn issue_why_names_out_of_scope_and_local_issues() {
    let rig = Rig::new("why-scope", RULES);
    rig.tick();

    let other = why("octo/elsewhere#3");
    assert_eq!(other.outcome, WhyOutcome::OutOfScope { place: "octo/elsewhere".into() });
    assert!(other.text().contains("  out of scope: in octo/elsewhere, which this project doesn't read\n"));
    assert_eq!(why_json("octo/elsewhere#3")["outcome"], json!({ "kind": "out_of_scope", "place": "octo/elsewhere" }));
    assert_eq!(why("https://linear.app/acme/issue/ENG-4/x").outcome, WhyOutcome::OutOfScope { place: "Linear".into() });

    let now = chrono::Utc::now();
    let local = shelbi_core::Issue {
        id: "notes".into(),
        title: "Release notes".into(),
        column: shelbi_core::Column::backlog(),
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
        params: Default::default(),
    };
    shelbi_state::save_task("proj", &local, "").unwrap();
    let notes = why("notes");
    assert_eq!(notes.outcome, WhyOutcome::Local);
    assert!(notes.text().starts_with("notes  Release notes"), "{}", notes.text());
    assert!(notes.text().contains("  a local issue: board rules don't apply\n"));
    let j = why_json("notes");
    assert_eq!(j["outcome"], json!({ "kind": "local" }));
    assert_eq!(j["reason"], "a local issue: board rules don't apply");
}

#[test]
fn issue_why_shows_an_exclude_rule_naming_a_missing_label_as_ignored() {
    let rules = "\
\x20   rules:
\x20     - name: Mine
\x20       match:
\x20         assignee: me
\x20     - name: Secret
\x20       exclude: true
\x20       match:
\x20         label: nope
";
    let rig = Rig::new("why-broken", rules);
    rig.tick();
    let mine = why("#1");
    assert_eq!(mine.outcome, WhyOutcome::Matched { rules: vec!["Mine".into()] });
    let text = mine.text();
    assert!(text.contains("! Secret  exclude") && text.contains("ignored: it names label `nope`, which doesn't exist"), "{text}");
    let j = why_json("#1");
    assert_eq!(j["trace"]["rules"][1]["outcome"], "ignored");
    assert_eq!(j["trace"]["rules"][1]["broken"][0], json!({ "field": "label", "name": "nope", "problem": { "kind": "unknown" } }));
}

#[test]
fn issue_why_prints_text_and_json() {
    use crate::commands::issue::{render_why, WhyFormat};
    let rig = Rig::new("why-cli", RULES);
    rig.tick();
    let answer = why("#4");
    let text = render_why(&answer, WhyFormat::Text).unwrap();
    assert!(text.contains("  not on the board: hidden by Private\n"), "{text}");
    let printed: serde_json::Value = serde_json::from_str(&render_why(&answer, WhyFormat::Json).unwrap()).unwrap();
    assert_eq!(printed["outcome"], json!({ "kind": "excluded", "rules": ["Private"] }));
    assert_eq!(printed["reason"], "not on the board: hidden by Private");
    // Show the whole answer when run with --nocapture.
    println!("{text}");
    println!("{}", why("#1").text());
}

// --- search pushdown for large repositories (task `tmr-github-search`) --------

/// The default world plus `extra` filler issues no rule matches, numbered on
/// from 8: past the search threshold at 1,493 (1,500 open issues).
fn grow(rig: &Rig, extra: i64) {
    let mut w = rig.world.lock().unwrap();
    for n in 8..8 + extra {
        w.issues.push(gh_issue(n, &format!("filler-{n}"), "backlog", &["chore"], &["bob"]));
    }
}

impl Rig {
    /// Make the next tick a cold read (the ten-minute reconcile is due).
    fn age_cold_read(&self) {
        let mut idx = self.index();
        idx.last_cold_read = Some((chrono::Utc::now() - chrono::Duration::hours(1)).to_rfc3339());
        shelbi_state::write_board_index("proj", &idx).unwrap();
    }

    fn searches(&self) -> Vec<String> {
        self.world.lock().unwrap().searches.clone()
    }

    fn strategy(&self) -> shelbi_state::board_rules::StrategyRead {
        self.index().read_strategy.expect("the index records its read strategy")
    }
}

#[test]
fn a_repo_with_1500_open_issues_uses_one_search_per_cold_read() {
    use shelbi_state::board_rules::Strategy;
    let rig = Rig::new("search-large", RULES);
    grow(&rig, 1_493);

    // The first cold read: one page of the scan counts 1,500 open issues,
    // and the read switches to one search for the rules' issues.
    rig.tick();
    assert_eq!(rig.ids(), ["active-g", "mine-a", "support-c", "triage-b"]);
    assert_eq!(rig.searches().len(), 1, "{:?}", rig.searches());
    assert_eq!(
        rig.searches()[0],
        "repo:owner/repo is:issue is:open \
         ((assignee:@me -label:wontfix) OR (no:assignee label:needs-triage) OR (label:bug label:from-support)) \
         -label:private sort:updated-desc"
    );
    let strategy = rig.strategy();
    assert_eq!(strategy.strategy, Strategy::Search);
    assert_eq!(strategy.open_count, Some(1_500));
    assert!(strategy.capped.is_empty());
    assert!(rig.index().rules_notice().is_none(), "nothing cut: no banner");
    // The scan cache holds only what search returned.
    let scan = shelbi_state::board_rules::read_tracker_scan("proj").unwrap();
    assert_eq!(scan.issues.len(), 4, "the four open issues the search matched");
    let events = rig.events();
    assert!(
        events.contains("project=proj board-strategy strategy=search open_issues=1500 searches=1"),
        "{events}"
    );

    // The ten-minute reconcile: straight to search, no scan page first.
    rig.age_cold_read();
    let before = rig.calls().len();
    rig.tick();
    let calls = rig.calls()[before..].to_vec();
    assert_eq!(calls, ["BoardSearch"], "one search, no scan");
    assert_eq!(rig.searches().len(), 2, "one search per cold read");
    assert_eq!(rig.events().matches("board-strategy").count(), 1, "the strategy didn't change again");

    // Between cold reads, deltas stay repo-wide and evaluated here: an issue
    // the search never returned joins the moment it matches.
    rig.edit(900, |i| {
        let labels = i["labels"].as_array_mut().unwrap();
        labels.push(json!({ "name": "bug" }));
        labels.push(json!({ "name": "from-support" }));
    });
    rig.tick();
    assert_eq!(rig.calls().last().map(String::as_str), Some("BoardIndexDelta"));
    assert!(rig.ids().contains(&"filler-900".to_string()));
    assert_eq!(rig.searches().len(), 2, "a delta never searches");
}

#[test]
fn a_rule_list_past_five_nesting_levels_splits_into_per_rule_searches_and_deduplicates() {
    // Combined, these nest seven parentheses deep: one search per include
    // rule. `both-x` matches both rules, and is on the board once.
    let rules = "\
\x20   rules:
\x20     - name: Deep
\x20       match:
\x20         all:
\x20           - label: deep
\x20           - any:
\x20               - label: d
\x20               - all:
\x20                   - label: [e, f]
\x20                   - any:
\x20                       - label: g
\x20                       - { label: [h, i], assignee: me }
\x20     - name: Mine
\x20       match: { assignee: me }
";
    let rig = Rig::new("search-split", rules);
    grow(&rig, 1_493);
    {
        let mut w = rig.world.lock().unwrap();
        w.issues.push(gh_issue(2_001, "both-x", "todo", &["deep", "e", "h"], &["ada"]));
        w.issues.push(gh_issue(2_002, "deep-y", "todo", &["deep", "d"], &[]));
    }
    rig.tick();
    let searches = rig.searches();
    assert_eq!(searches.len(), 2, "{searches:?}");
    assert!(searches[0].contains("label:deep"), "{searches:?}");
    assert_eq!(searches[1], "repo:owner/repo is:issue is:open assignee:@me sort:updated-desc");
    let ids = rig.ids();
    assert_eq!(ids, ["active-g", "both-x", "deep-y", "mine-a", "private-d", "wontfix-f"]);
    let idx = rig.index();
    assert_eq!(idx.board.len(), ids.len(), "no issue twice");
    assert_eq!(idx.matched.get("both-x"), Some(&vec!["Deep".to_string(), "Mine".to_string()]));
    assert_eq!(rig.strategy().searches, 2);
    assert!(rig.events().contains("board-strategy strategy=search open_issues=1502 searches=2"));
}

#[test]
fn a_search_past_the_1000_cap_shows_the_banner() {
    let rig = Rig::new("search-cap", "    rules:\n      - name: Chores\n        match: { label: chore }\n");
    grow(&rig, 1_340);
    rig.tick();
    assert_eq!(rig.ids().len(), 1_000, "GitHub returns the 1,000 most recently updated");
    let notice = "Your rules match 1,340 issues; Shelbi shows the 1,000 most recently updated. Narrow the rules.";
    assert_eq!(rig.index().rules_notice().as_deref(), Some(notice));
    let report = shelbi_state::read_board_report("proj").unwrap();
    let banner = report.freshness.banner().expect("a banner");
    assert!(banner.ends_with(notice), "{banner}");
    assert!(rig.events().contains("board-strategy strategy=search open_issues=1347 searches=1 capped=1340"));
}

#[test]
fn a_search_cold_read_holds_a_started_issue_that_stopped_matching() {
    let rig = Rig::new("search-held", RULES);
    grow(&rig, 1_493);
    rig.tick();
    assert!(rig.ids().contains(&"active-g".to_string()));
    // Relabelled out of every rule without the delta seeing it (a change the
    // reconcile is there to catch): the search no longer returns it, so the
    // cold read reads it back by number and holds it.
    {
        let mut w = rig.world.lock().unwrap();
        let issue = w.issues.iter_mut().find(|i| i["number"] == 7).unwrap();
        issue["labels"].as_array_mut().unwrap().push(json!({ "name": "wontfix" }));
    }
    rig.age_cold_read();
    rig.tick();
    assert!(rig.calls().contains(&"BoardIssues".to_string()), "{:?}", rig.calls());
    let idx = rig.index();
    assert!(idx.held.contains("active-g"), "work started: held, {:?}", rig.ids());
    // `mine-a` (todo) left nothing behind to hold, and no other issue was read back.
    assert_eq!(rig.ids(), ["active-g", "mine-a", "support-c", "triage-b"]);
}

#[test]
fn a_rules_edit_under_search_reads_cold_unless_the_search_is_unchanged() {
    let rig = Rig::new("search-edit", RULES);
    grow(&rig, 1_493);
    rig.tick();
    assert_eq!(rig.searches().len(), 1);
    // A rename compiles to the same search: republished from the scan, no call.
    let before = rig.calls().len();
    rig.write_rules(&RULES.replace("name: Triage", "name: Needs triage"));
    rig.tick();
    assert_eq!(rig.calls().len(), before, "{:?}", &rig.calls()[before..]);
    assert_eq!(rig.index().matched.get("triage-b"), Some(&vec!["Needs triage".to_string()]));
    // Dropping the exclusion changes the search: the scan holds only the old
    // search's results, so the board reads cold through the new one.
    let edited = RULES.replace("        exclude: true\n", "        exclude: true\n        enabled: false\n");
    rig.write_rules(&edited.replace("name: Triage", "name: Needs triage"));
    rig.tick();
    assert_eq!(rig.searches().len(), 2, "{:?}", rig.searches());
    assert!(!rig.searches()[1].contains("-label:private"));
    assert!(rig.ids().contains(&"private-d".to_string()));
}

#[test]
fn a_repo_that_shrinks_under_the_threshold_switches_back_to_the_scan() {
    use shelbi_state::board_rules::Strategy;
    let rig = Rig::new("search-shrink", RULES);
    grow(&rig, 1_493);
    rig.tick();
    assert_eq!(rig.strategy().strategy, Strategy::Search);
    rig.world.lock().unwrap().issues.retain(|i| i["number"].as_i64().unwrap() < 900);
    rig.age_cold_read();
    let before = rig.calls().len();
    rig.tick();
    assert_eq!(rig.calls()[before..].to_vec(), ["BoardSearch", "BoardIndex"]);
    assert_eq!(rig.strategy().strategy, Strategy::Scan);
    assert_eq!(rig.strategy().open_count, Some(899));
    assert_eq!(rig.ids(), ["active-g", "mine-a", "support-c", "triage-b"]);
    assert!(rig.events().contains("project=proj board-strategy strategy=scan open_issues=899"));
    // Back on the scan, the scan cache holds every open issue again.
    assert_eq!(shelbi_state::board_rules::read_tracker_scan("proj").unwrap().issues.len(), 899);
}

#[test]
fn a_small_repo_never_searches() {
    let rig = Rig::new("search-small", RULES);
    rig.tick();
    rig.age_cold_read();
    rig.tick();
    assert!(rig.searches().is_empty());
    assert_eq!(rig.strategy().open_count, Some(7));
    assert!(!rig.events().contains("board-strategy"), "scan to scan is no change");
}

/// The orchestrator's shipped instructions carry a reaction rule for each
/// membership line this module writes, spelled as the emitter spells it (the
/// tests above pin the emitter's side), so the orchestrator reads them.
#[test]
fn the_orchestrator_template_reacts_to_every_membership_line() {
    let template = shelbi_state::DEFAULT_ORCHESTRATOR_INSTRUCTIONS;
    for line in [
        "- `project=<you> issue-joined-board id=<id> [rule=<name>]`",
        "- `project=<you> issue-left-board id=<id> reason=unmatched`",
        "- `project=<you> board-rules-changed joined=<n> left=<m>`",
    ] {
        assert!(template.contains(line), "the orchestrator template has no reaction rule for {line}");
    }
}

#[path = "rule_settings_tests.rs"]
mod rule_settings_tests;

#[path = "example_rules_tests.rs"]
mod example_rules_tests;

#[path = "issue_id_tests.rs"]
mod issue_id_tests;
