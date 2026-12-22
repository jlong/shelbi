//! The example rule set of `Plans/tracker-matching-rules.md` §1.5 (three
//! include rules, an exclusion and a parked rule) on both trackers, end to
//! end: the `gh` stub and the Linear simulator hold the same nine issues, and
//! must publish the same board, hold and release the same issue, and name the
//! same broken rules. Then a connection's starter rule: the local issues it
//! moves are on the board it starts.

use serde_json::json;
use shelbi_app::tracker_connect::starter::Starter;
use shelbi_app::tracker_connect::TrackerChoice;
use shelbi_core::matching::WhyOutcome;
use shelbi_core::LinearConnection;
use shelbi_state::tracker_sim::linear::{state, t0, user};

use super::rule_settings_tests::{eligible, labels, native, on_board, write_workflows, LinearRig, P};
use super::{gh_issue, why, Rig};

/// §1.5's rules, with the names the trackers have: `[my projects]`, the label
/// that keeps an issue out of My work, Triage's label, and the two of Bugs
/// from support, then Private's.
fn example(projects: &str, wontfix: &str, triage: &str, support: &str, private: &str) -> String {
    [
        "rules:".to_string(),
        "  - name: My work".into(),
        format!("    match: {{ assignee: me, project: {projects}, label: {{ none: [{wontfix}] }} }}"),
        "  - name: Triage".into(),
        format!("    match: {{ assignee: unassigned, label: {triage} }}"),
        "    agent_rules: { require_review: true, assigned_only: false }".into(),
        "  - name: Bugs from support".into(),
        format!("    match: {{ label: {{ all: {support} }} }}"),
        "    workflow: bugfix".into(),
        "  - name: Private".into(),
        "    exclude: true".into(),
        format!("    match: {{ label: {private} }}"),
        "  - name: Q1 experiment".into(),
        "    enabled: false".into(),
        "    match: { label: experiment }".into(),
    ]
    .iter()
    .map(|l| format!("    {l}\n"))
    .collect()
}

/// An include rule and an exclude rule that name what the tracker doesn't
/// have.
const BROKEN: &str = "\
\x20     - name: Renamed
\x20       match: { label: renamed-away }
\x20     - name: Archived
\x20       exclude: true
\x20       match: { label: archived-2019 }
";

/// What either board says of the nine issues, by number: §1.5's expected
/// board.
fn assert_example_board(index: &shelbi_state::board_index::BoardIndex) {
    let mut got: Vec<(i64, Vec<String>)> = index
        .numbers
        .iter()
        .map(|(id, n)| (*n, index.matched.get(id).cloned().unwrap_or_default()))
        .collect();
    got.sort();
    let want = [
        (1, vec!["My work"]),
        (2, vec!["Triage"]),
        (3, vec!["Bugs from support"]),
        (4, vec!["Triage", "Bugs from support"]),
        (5, vec!["My work"]),
    ];
    let want: Vec<(i64, Vec<String>)> =
        want.into_iter().map(|(n, r)| (n, r.into_iter().map(str::to_string).collect())).collect();
    assert_eq!(got, want);
    assert!(index.held.is_empty(), "{:?}", index.held);
}

/// Both broken rules are named, and nothing else is.
fn assert_broken(index: &shelbi_state::board_index::BoardIndex) {
    let mut notices: Vec<_> = index.rule_notices.iter().map(|n| (n.rule.as_str(), n.reason.as_str())).collect();
    notices.sort();
    assert_eq!(notices.iter().map(|n| n.0).collect::<Vec<_>>(), ["Archived", "Renamed"], "{notices:?}");
    assert!(notices[0].1.contains("label `archived-2019`, which doesn't exist"), "{notices:?}");
    assert!(notices[1].1.contains("label `renamed-away`, which doesn't exist"), "{notices:?}");
}

fn numbers(rig: &Rig) -> Vec<i64> {
    let mut out: Vec<i64> = rig.index().numbers.into_values().collect();
    out.sort();
    out
}

fn excluded_by_private(reference: &str) {
    let private = why(reference);
    assert_eq!(private.outcome, WhyOutcome::Excluded { rules: vec!["Private".into()] }, "{}", private.text());
}

#[test]
fn the_example_rules_make_the_expected_github_board() {
    let rules = example("[Shelbi, Desktop]", "wontfix", "needs-triage", "[bug, from-support]", "private");
    let rig = Rig::new("example-gh", &rules);
    write_workflows();
    let project = |n: i64, title: &str| json!({ "number": n, "title": title, "owner": { "login": "owner" } });
    {
        let mut w = rig.world.lock().unwrap();
        w.projects = vec![project(1, "Shelbi"), project(2, "Desktop"), project(3, "Elsewhere")];
        w.labels = vec!["experiment".into()];
        let within = |mut issue: serde_json::Value, p: serde_json::Value| {
            issue["projects"] = json!([p]);
            issue
        };
        w.issues = vec![
            within(gh_issue(1, "mine", "backlog", &[], &["ada"]), project(1, "Shelbi")),
            gh_issue(2, "triage", "backlog", &["needs-triage"], &[]),
            // Made on GitHub: the rule's workflow is its own.
            native(3, &["bug", "from-support", "shelbi:status/backlog"], &["bob"]),
            gh_issue(4, "both", "backlog", &["needs-triage", "bug", "from-support"], &[]),
            within(gh_issue(5, "started", "in-progress", &[], &["ada"]), project(2, "Desktop")),
            // Off the board: excluded (though My work matches it), won't fix,
            // another project, half of Bugs from support.
            within(gh_issue(6, "private", "backlog", &["private"], &["ada"]), project(1, "Shelbi")),
            within(gh_issue(7, "wontfix", "backlog", &["wontfix"], &["ada"]), project(1, "Shelbi")),
            within(gh_issue(8, "elsewhere", "backlog", &["experiment"], &["ada"]), project(3, "Elsewhere")),
            gh_issue(9, "half", "backlog", &["bug"], &["bob"]),
        ];
    }
    rig.tick();
    assert_example_board(&rig.index());
    assert!(rig.index().rule_notices.is_empty(), "{:?}", rig.index().rule_notices);
    excluded_by_private("#6");
    for off in ["#7", "#8", "#9"] {
        assert_eq!(why(off).outcome, WhyOutcome::NotMatched, "{off}");
    }
    // What the rules set: Triage wants a review, Bugs from support a workflow.
    assert_eq!(eligible(), ["mine"]);
    assert_eq!(on_board(3).task.workflow.as_deref(), Some("bugfix"));

    // Started work that becomes private stays, held, until it's done.
    rig.edit(5, |i| i["labels"].as_array_mut().unwrap().push(json!({ "name": "private" })));
    rig.edit(1, |i| i["labels"].as_array_mut().unwrap().push(json!({ "name": "private" })));
    rig.tick();
    assert!(rig.index().held.contains("started") && !rig.ids().contains(&"mine".to_string()), "{:?}", rig.ids());
    assert!(matches!(why("#5").outcome, WhyOutcome::Held { .. }));
    rig.edit(5, |i| {
        i["state"] = json!("closed");
        i["state_reason"] = json!("completed");
    });
    rig.tick();
    assert_eq!(numbers(&rig), [2, 3, 4]);

    // Two broken rules: neither changes the board, both are named.
    rig.write_rules(&format!("{rules}{BROKEN}"));
    // The edit republishes from the scan with no request; the read after it
    // checks the new names.
    rig.tick();
    rig.tick();
    assert_eq!(numbers(&rig), [2, 3, 4]);
    assert_broken(&rig.index());
}

#[test]
fn the_example_rules_make_the_expected_linear_board() {
    let rules = example("[Shelbi, Mobile]", "Improvement", "Improvement", "[Bug, Improvement]", "shelbi");
    let l = LinearRig::new("example-linear", &rules);
    let issue = |who: Option<&str>, project: Option<&str>, ls: &[&str]| {
        json!({ "assignee": who.map(user), "project": project.map(|p| json!({ "id": p })), "labels": labels(ls) })
    };
    let (ada, grace) = (Some("user-ada"), Some("user-grace"));
    let shelbi = Some("proj-shelbi");
    l.sim.seed("mine", "state-backlog", 1.0, issue(ada, shelbi, &[]));
    l.sim.seed("triage", "state-backlog", 2.0, issue(None, None, &["label-improvement"]));
    l.sim.seed("support", "state-backlog", 3.0, issue(grace, None, &["label-bug", "label-improvement"]));
    l.sim.seed("both", "state-backlog", 4.0, issue(None, None, &["label-bug", "label-improvement"]));
    let started = l.sim.seed("started", "state-progress", 5.0, issue(ada, Some("proj-mobile"), &[]));
    l.sim.seed("private", "state-backlog", 6.0, issue(ada, shelbi, &["label-shelbi"]));
    l.sim.seed("wontfix", "state-backlog", 7.0, issue(ada, shelbi, &["label-improvement"]));
    l.sim.seed("elsewhere", "state-backlog", 8.0, issue(ada, None, &[]));
    l.sim.seed("half", "state-backlog", 9.0, issue(grace, None, &["label-bug"]));
    l.tick();
    assert_example_board(&l.rig.index());
    assert!(l.rig.index().rule_notices.is_empty(), "{:?}", l.rig.index().rule_notices);
    excluded_by_private("ENG-6");
    for off in ["ENG-7", "ENG-8", "ENG-9"] {
        assert_eq!(why(off).outcome, WhyOutcome::NotMatched, "{off}");
    }
    assert_eq!(eligible(), ["eng-1"]);
    assert_eq!(l.card("eng-3").task.workflow.as_deref(), Some("bugfix"));

    // Edits from here on are newer than the board just read.
    l.sim.w().clock = (chrono::Utc::now() - t0()).num_seconds() + 60;
    l.sim.edit(&started, |i| i["labels"] = labels(&["label-shelbi"]));
    l.tick();
    assert!(l.rig.index().held.contains("eng-5"), "{:?}", l.rig.ids());
    assert!(matches!(why("ENG-5").outcome, WhyOutcome::Held { .. }));
    l.sim.edit(&started, |i| i["state"] = state("state-done"));
    l.tick();
    assert_eq!(l.rig.ids(), ["eng-1", "eng-2", "eng-3", "eng-4"]);

    let file = shelbi_state::projects_dir_in(&l.rig.home).join("proj.yaml");
    let yaml = std::fs::read_to_string(&file).unwrap();
    std::fs::write(&file, format!("{yaml}{BROKEN}")).unwrap();
    l.tick();
    assert_eq!(l.rig.ids(), ["eng-1", "eng-2", "eng-3", "eng-4"]);
    assert_broken(&l.rig.index());
}

/// A project on the local board with one issue, moved to `choice`, and
/// found there on a second move whatever the rule.
#[cfg(test)]
fn move_local_issue(choice: TrackerChoice) {
    let file = shelbi_state::projects_dir().unwrap().join("proj.yaml");
    let yaml = std::fs::read_to_string(&file).unwrap();
    let (before, _) = yaml.split_once("issue_tracker:").unwrap();
    std::fs::write(&file, before).unwrap();
    let now = chrono::Utc::now();
    let card = shelbi_core::Issue {
        id: "local-a".into(),
        title: "A local issue".into(),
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
    shelbi_state::save_task(P, &card, "Text.").unwrap();
    let service = shelbi_orchestrator::tracker_connect::local_service(P);
    let moved = (service.move_issues)(choice.clone()).map_err(|e| e.reason).unwrap();
    assert_eq!(moved.moved.len(), 1, "{moved:?}");
    // Moving again finds it there, whatever the rule.
    let again = (service.move_issues)(choice).map_err(|e| e.reason).unwrap();
    assert_eq!((again.moved.len(), again.already), (0, 1), "{again:?}");
}

fn labelled(label: &str) -> Starter {
    let mut starter = Starter::default();
    starter.set_label(label);
    starter
}

#[test]
fn moved_issues_are_on_the_github_board_a_starter_rule_starts() {
    let rig = Rig::new("starter-gh", "");
    write_workflows();
    let choice = labelled("needs-triage").github("owner/repo");
    move_local_issue(choice.clone());
    // Write the connection as Connect does; its preflight runs the real `gh`,
    // so the orchestrator's own tests cover it with a fake.
    let mut project = shelbi_state::load_project(P).unwrap();
    project.issue_tracker = choice.config(&project.issue_tracker);
    shelbi_state::save_project(&project).unwrap();
    rig.tick();
    // The two that had the label, or got it with the move; not the others.
    assert_eq!(rig.ids(), ["local-a", "triage-b"]);

    // A label the repository doesn't have moves nothing and connects nothing.
    let service = shelbi_orchestrator::tracker_connect::local_service(P);
    let gone = labelled("gone").github("owner/repo");
    let err = (service.move_issues)(gone).unwrap_err();
    assert!(err.reason.contains("board rule `Labelled gone` names label `gone`, which doesn't exist"), "{}", err.reason);
}

#[test]
fn moved_issues_are_on_the_linear_board_a_starter_rule_starts() {
    let l = LinearRig::new("starter-linear", "");
    l.sim.seed("no label", "state-backlog", 1.0, json!({}));
    let choice = labelled("bug").linear(&LinearConnection::for_team("ENG"));
    move_local_issue(choice.clone());
    let service = shelbi_orchestrator::tracker_connect::local_service(P);
    let request = shelbi_app::tracker_connect::ConnectTracker::new(choice, true);
    let summary = (service.connect)(request).unwrap().summary;
    assert!(summary.ends_with(" · Labelled bug"), "{summary}");
    l.tick();
    let board = l.rig.index().board;
    assert_eq!(board.iter().map(|tf| tf.task.title.as_str()).collect::<Vec<_>>(), ["A local issue"]);
}
