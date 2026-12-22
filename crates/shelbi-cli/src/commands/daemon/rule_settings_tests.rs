//! What a board rule sets on its issues, end to end on the `gh` stub and the
//! Linear simulator (`Plans/tracker-matching-rules.md` D6, D7, D8, task
//! `tmr-rule-effects`): the workflow of an issue with no Shelbi metadata,
//! `require_review` against Zen, and `assigned_only` against starting,
//! claiming, the owner shown and the event tokens. Every answer is read from
//! the board a daemon tick published.

use serde_json::json;
use shelbi_core::matching::WhyOutcome;
use shelbi_core::Column;
use shelbi_state::ownership::{ensure_owned_for_dispatch, event_owner_token, Claim};
use shelbi_state::tracker_sim::linear::{user, Sim};
use shelbi_state::{IssueFields, IssueFile, StartPolicy, TrackerOwner};

use super::{gh_issue, refresh_with_store, why, Rig};

pub(super) const P: &str = "proj";

/// Bugs run on `bugfix` and may be claimed; support issues want a review and
/// would run on `other`; anything labelled `open` or assigned to me is there
/// with nothing set.
fn rules(pad: &str, bug: &str) -> String {
    [
        "rules:".to_string(),
        "  - name: Bugs".into(),
        format!("    match: {{ label: {bug} }}"),
        "    workflow: bugfix".into(),
        "    agent_rules: { assigned_only: false }".into(),
        "  - name: Support".into(),
        "    match: { label: shelbi }".into(),
        "    workflow: other".into(),
        "    agent_rules: { require_review: true, assigned_only: true }".into(),
        "  - name: Plain".into(),
        "    match: { label: Improvement }".into(),
        "  - name: Off".into(),
        "    enabled: false".into(),
        "    match: { label: Improvement }".into(),
        "    workflow: other".into(),
        "    agent_rules: { require_review: true }".into(),
    ]
    .iter()
    .map(|l| format!("{pad}{l}\n"))
    .collect()
}

/// `bugfix` starts at `todo`, the others at `backlog`.
pub(super) fn write_workflows() {
    shelbi_state::save_project_statuses(P, &shelbi_core::default_project_statuses()).unwrap();
    let dir = shelbi_state::workflows_dir(P).unwrap();
    std::fs::create_dir_all(&dir).unwrap();
    let write = |name: &str, extra: &str| {
        std::fs::write(
            dir.join(format!("{name}.yaml")),
            format!(
                "name: {name}\n{extra}statuses:\n\
                 - {{ id: backlog, owner: user, agent: orchestrator }}\n\
                 - {{ id: todo, owner: agent, agent: orchestrator }}\n\
                 - {{ id: in-progress, owner: agent, agent: developer }}\n\
                 - {{ id: done, owner: user }}\n\
                 - {{ id: canceled, owner: user }}\n"
            ),
        )
        .unwrap();
    };
    write("default", "");
    write("bugfix", "initial_status: todo\n");
    write("other", "");
    write("local-lab", "tracked: false\n");
}

/// An issue made on GitHub: no `shelbi:*` label but the ones in `labels`, and
/// no metadata block.
pub(super) fn native(n: i64, labels: &[&str], assignees: &[&str]) -> serde_json::Value {
    let mut issue = gh_issue(n, &format!("native {n}"), "x", &[], assignees);
    issue["labels"] = labels.iter().map(|l| json!({ "name": l })).collect();
    issue
}

const IN_BACKLOG: &str = "shelbi:status/backlog";

fn gh_rig(tag: &str, rules: &str, issues: Vec<serde_json::Value>) -> Rig {
    let rig = Rig::new(tag, rules);
    write_workflows();
    rig.world.lock().unwrap().issues = issues;
    rig.tick();
    rig
}

fn gh_rules() -> String {
    rules("    ", "bug")
}

/// Set the project-wide agent rules in the YAML the rig wrote.
fn set_project_rules(require_review: bool, assigned_only: bool) {
    let mut p = shelbi_state::load_project(P).unwrap();
    p.issue_tracker.agent_rules = shelbi_core::AgentRules { require_review, assigned_only };
    shelbi_state::save_project(&p).unwrap();
}

pub(super) fn on_board(rig_number: i64) -> IssueFile {
    let idx = shelbi_state::board_index::read_board_index(P).unwrap();
    let id = idx.numbers.iter().find(|(_, n)| **n == rig_number).map(|(id, _)| id.clone()).expect("on the board");
    idx.board.into_iter().find(|tf| tf.task.id == id).unwrap()
}

pub(super) fn eligible() -> Vec<String> {
    shelbi_orchestrator::zen::mechanically_eligible(&shelbi_state::load_project(P).unwrap()).unwrap()
}

fn start(id: &str) -> Result<Claim, String> {
    let store = shelbi_state::raw_issue_store_for(P).unwrap();
    let cfg = shelbi_state::load_project(P).unwrap().issue_tracker;
    let tf = store.get(id).unwrap().unwrap();
    ensure_owned_for_dispatch(P, &cfg, store.as_ref(), &tf, false)
}

fn owner(tf: &IssueFile) -> Option<TrackerOwner> {
    let cfg = shelbi_state::load_project(P).unwrap().issue_tracker;
    let policy = StartPolicy::from_index(P, &cfg).unwrap();
    // The board both clients draw asks the same thing of its own copy.
    let project = shelbi_app::board::read_open_board(P);
    if let Some(p) = project.project {
        let board = StartPolicy { gate: p.ownership, rules: p.start_rules };
        assert_eq!(board.owner(tf), policy.owner(tf), "the board's owner agrees");
    }
    policy.owner(tf)
}

#[test]
fn a_native_issue_takes_the_rules_workflow_and_one_with_its_own_keeps_it() {
    let mut own = gh_issue(3, "own-c", "backlog", &["bug"], &["ada"]);
    own["body"] = json!("Text.");
    let rig = gh_rig(
        "wf",
        &gh_rules(),
        vec![native(1, &["bug"], &["ada"]), native(2, &["bug", IN_BACKLOG], &["ada"]), own, native(4, &["Improvement"], &[])],
    );
    let store = shelbi_state::raw_issue_store_for(P).unwrap();
    store
        .set_fields("own-c", IssueFields { workflow: Some(Some("other".into())), ..Default::default() })
        .unwrap();
    rig.tick();

    // On the board: the rule's workflow, and where it starts when the issue has
    // no status of its own.
    let entering = on_board(1);
    assert_eq!(entering.task.workflow.as_deref(), Some("bugfix"));
    assert_eq!(entering.task.column, Column::todo(), "bugfix starts at todo");
    let placed = on_board(2);
    assert_eq!(placed.task.workflow.as_deref(), Some("bugfix"));
    assert_eq!(placed.task.column, Column::backlog(), "it has a status already");
    // A workflow someone set stays, and so does the default with no rule.
    assert_eq!(on_board(3).task.workflow.as_deref(), Some("other"));
    assert_eq!(on_board(4).task.workflow, None, "the rule that sets one is off");

    // At dispatch: the single-issue read says the same.
    for n in 1..=4 {
        let card = on_board(n);
        let read = store.get(&card.task.id).unwrap().unwrap();
        assert_eq!(read.task.workflow, card.task.workflow, "#{n}");
        assert_eq!(read.task.column, card.task.column, "#{n}");
    }

    // In `issue why`.
    let text = why("#1").text();
    assert!(text.contains("Workflow: bugfix") && text.contains("Bugs"), "{text}");
    let text = why("#3").text();
    assert!(text.contains("Workflow: other (its own)"), "{text}");
}

#[test]
fn the_first_metadata_write_records_the_rules_workflow() {
    let rig = gh_rig("wf-keep", &gh_rules(), vec![native(1, &["bug"], &["ada"])]);
    let id = on_board(1).task.id;
    let store = shelbi_state::raw_issue_store_for(P).unwrap();
    store.set_fields(&id, IssueFields { branch: Some(Some("fix/it".into())), ..Default::default() }).unwrap();
    let body = rig.world.lock().unwrap().issues[0]["body"].as_str().unwrap().to_string();
    assert!(body.contains("workflow: bugfix"), "{body}");

    // From here on it is the issue's own: another rule's workflow, or none,
    // doesn't change it.
    rig.write_rules(&gh_rules().replace("workflow: bugfix", "workflow: other"));
    rig.tick();
    rig.tick();
    assert_eq!(on_board(1).task.workflow.as_deref(), Some("bugfix"));
}

#[test]
fn a_rules_untracked_workflow_never_moves_the_issue_off_github() {
    let rules = gh_rules().replace("workflow: bugfix", "workflow: local-lab");
    let _rig = gh_rig("wf-untracked", &rules, vec![native(1, &["bug"], &["ada"])]);
    let card = on_board(1);
    assert_eq!(card.task.workflow.as_deref(), Some("local-lab"));
    assert!(!card.home.is_local());
    assert!(!shelbi_state::task_path(P, &card.task.id).unwrap().exists());
    let text = why("#1").text();
    assert!(text.contains("It stays in GitHub"), "{text}");
}

#[test]
fn require_review_holds_a_matching_issue_back_from_zen_and_a_rule_can_turn_it_off() {
    let rig = gh_rig(
        "review",
        &gh_rules(),
        vec![
            gh_issue(1, "support-a", "backlog", &["shelbi"], &["ada"]),
            gh_issue(2, "plain-b", "backlog", &["Improvement"], &["ada"]),
        ],
    );
    assert_eq!(eligible(), ["plain-b"], "Support wants a review; the rule that is off sets nothing");
    // The digest counts what the scan lists.
    let count = |want: usize| assert_eq!(eligible().len(), want);
    count(1);

    // The project wants a review everywhere; one rule turns it off.
    set_project_rules(true, true);
    assert_eq!(eligible(), Vec::<String>::new());
    rig.write_rules(&gh_rules().replace("agent_rules: { require_review: true, assigned_only: true }", "agent_rules: { require_review: false }"));
    set_project_rules(true, true);
    rig.tick();
    assert_eq!(eligible(), ["support-a"]);
}

#[test]
fn assigned_only_follows_the_rule_both_ways_for_start_claim_owner_and_events() {
    let rig = gh_rig(
        "assigned",
        &gh_rules(),
        vec![
            gh_issue(1, "bug-a", "todo", &["bug"], &[]),
            gh_issue(2, "support-b", "todo", &["shelbi"], &[]),
            gh_issue(3, "bug-theirs", "todo", &["bug"], &["bob"]),
            gh_issue(4, "plain-d", "todo", &["Improvement"], &[]),
        ],
    );
    // The project's own rule is on, and Bugs turns it off.
    assert_eq!(owner(&on_board(1)), Some(TrackerOwner::ClaimOnStart));
    assert_eq!(event_owner_token(P, "bug-a").as_deref(), Some("unassigned claim=on_start"));
    assert_eq!(owner(&on_board(4)), Some(TrackerOwner::Unassigned));
    assert_eq!(event_owner_token(P, "plain-d").as_deref(), Some("unassigned"));
    let refused = start("plain-d").unwrap_err();
    assert!(refused.contains("the project's agent rule"), "{refused}");
    // A teammate's stays off limits.
    assert!(start("bug-theirs").unwrap_err().contains("assigned to @bob"));
    assert_eq!(start("bug-a"), Ok(Claim::Took { login: "ada".into() }));
    assert_eq!(rig.world.lock().unwrap().issues[0]["assignees"][0]["login"], "ada");

    // The project's is off, and Support turns it on.
    set_project_rules(false, false);
    assert_eq!(owner(&on_board(2)), Some(TrackerOwner::Unassigned));
    assert_eq!(event_owner_token(P, "support-b").as_deref(), Some("unassigned"));
    let refused = start("support-b").unwrap_err();
    assert!(refused.contains("the board rule `Support`"), "{refused}");
    assert_eq!(owner(&on_board(4)), Some(TrackerOwner::ClaimOnStart));
    assert_eq!(start("plain-d"), Ok(Claim::Took { login: "ada".into() }));
}

#[test]
fn each_setting_comes_from_the_first_rule_that_sets_it() {
    let _rig = gh_rig("first", &gh_rules(), vec![native(1, &["Improvement", "shelbi", "bug", IN_BACKLOG], &[])]);
    let card = on_board(1);
    // Bugs is first, and sets the workflow and assigned_only; it says nothing
    // of a review, so Support's applies.
    assert_eq!(card.task.workflow.as_deref(), Some("bugfix"));
    assert_eq!(owner(&card), Some(TrackerOwner::ClaimOnStart));
    assert!(eligible().is_empty(), "Support's require_review");
}

#[test]
fn a_held_issue_keeps_the_settings_it_is_worked_under() {
    let rig = gh_rig("held", &gh_rules(), vec![native(1, &["bug", "shelbi:status/in-progress"], &[])]);
    rig.edit(1, |i| i["labels"] = json!([{ "name": "shelbi:status/in-progress" }]));
    // Twice: the second tick reads the settings the first one kept.
    for _ in 0..2 {
        rig.tick();
        let card = on_board(1);
        assert!(rig.index().held.contains(&card.task.id));
        assert_eq!(card.task.workflow.as_deref(), Some("bugfix"));
        assert_eq!(owner(&card), Some(TrackerOwner::ClaimOnStart));
    }
    let held = why("#1");
    assert!(matches!(held.outcome, WhyOutcome::Held { .. }), "{:?}", held.outcome);
    assert!(held.text().contains("Workflow: bugfix"), "{}", held.text());
}

#[test]
fn until_a_rules_edit_is_published_zen_starts_nothing_on_the_tracker() {
    let rig = gh_rig("unapplied", &gh_rules(), vec![gh_issue(1, "plain-a", "backlog", &["Improvement"], &["ada"])]);
    assert_eq!(eligible(), ["plain-a"]);
    // Now every plain issue wants a review, and no tick has run yet.
    rig.write_rules(&gh_rules().replace("        enabled: false\n", ""));
    assert!(eligible().is_empty(), "not known yet");
    rig.tick();
    assert!(eligible().is_empty(), "and it does");
    // Rules that can't be read at all hold it back too.
    rig.write_rules(&gh_rules());
    rig.tick();
    assert_eq!(eligible(), ["plain-a"]);
    std::fs::remove_file(shelbi_state::board_index::board_index_path(P).unwrap()).unwrap();
    assert!(shelbi_orchestrator::zen::mechanically_eligible(&shelbi_state::load_project(P).unwrap())
        .map_or(true, |ids| ids.is_empty()));
}

#[test]
fn without_rules_nothing_is_stamped_and_no_request_is_added() {
    let issues = || {
        vec![
            gh_issue(1, "mine-a", "backlog", &["bug"], &["ada"]),
            gh_issue(2, "nobody-b", "backlog", &["shelbi"], &[]),
            native(3, &["bug"], &["ada"]),
        ]
    };
    let run = |tag: &str, rules: &str| {
        let rig = gh_rig(tag, rules, issues());
        rig.tick();
        let settled = rig.calls().len();
        rig.tick();
        for n in 1..=3 {
            if rig.index().numbers.values().any(|have| *have == n) {
                owner(&on_board(n));
                event_owner_token(P, &on_board(n).task.id);
            }
        }
        assert_eq!(rig.calls()[settled..], ["BoardIndexDelta"], "one request a tick, and none to read a setting");
        // Zen also reads the finished issues, for dependencies, rules or not.
        let ids = eligible();
        let calls = rig.calls()[settled + 1..].to_vec();
        (rig.index(), ids, calls)
    };
    let (index, ids, calls) = run("none", "");
    assert!(index.settings.is_empty());
    assert!(index.board.iter().all(|tf| tf.task.workflow.is_none()));
    assert!(ids.contains(&"mine-a".to_string()) && !ids.contains(&"nobody-b".to_string()), "{ids:?}");
    assert_eq!(ids.len(), 2, "mine, whoever made it: {ids:?}");
    let (_, _, with_rules) = run("some", &gh_rules());
    assert_eq!(with_rules, calls, "and rules that set something add none");
}

// --- Linear ----------------------------------------------------------------------

pub(super) struct LinearRig {
    pub(super) sim: Sim,
    _guard: shelbi_state::linear_client::FakeLinearGuard,
    pub(super) rig: Rig,
}

impl LinearRig {
    pub(super) fn new(tag: &str, rules: &str) -> Self {
        let rig = Rig::new(tag, "");
        shelbi_state::linear_store::clear_linear_caches_for_test();
        let sim = Sim::new();
        let _guard = sim.install();
        let file = shelbi_state::projects_dir_in(&rig.home).join("proj.yaml");
        let yaml = std::fs::read_to_string(&file).unwrap().replace(
            "  backend: github\n  refresh_secs: 30\n  github:\n    repo: owner/repo\n",
            &format!("  backend: linear\n  linear:\n    team: ENG\n{rules}"),
        );
        std::fs::write(&file, yaml).unwrap();
        write_workflows();
        LinearRig { sim, _guard, rig }
    }

    pub(super) fn tick(&self) {
        let store = shelbi_state::raw_issue_store_for(P).unwrap();
        refresh_with_store(P, store.as_ref(), Some(60)).unwrap();
    }

    pub(super) fn card(&self, id: &str) -> IssueFile {
        self.rig.index().board.into_iter().find(|tf| tf.task.id == id).unwrap_or_else(|| panic!("{id} on the board"))
    }
}

pub(super) fn labels(ids: &[&str]) -> serde_json::Value {
    json!({ "nodes": ids.iter().map(|id| json!({ "id": id })).collect::<Vec<_>>() })
}

#[test]
fn on_linear_the_rules_settings_reach_the_board_zen_and_the_start() {
    let l = LinearRig::new("linear", &rules("    ", "Bug"));
    let nobody = |ls: &[&str]| json!({ "assignee": null, "labels": labels(ls) });
    let mine = |ls: &[&str]| json!({ "assignee": user("user-ada"), "labels": labels(ls) });
    l.sim.seed("bug", "state-backlog", 1.0, nobody(&["label-bug"]));
    l.sim.seed("support", "state-backlog", 2.0, mine(&["label-shelbi"]));
    l.sim.seed("plain", "state-backlog", 3.0, mine(&["label-improvement"]));
    l.sim.seed("both", "state-backlog", 4.0, nobody(&["label-shelbi", "label-bug"]));
    l.sim.seed("nobody's", "state-backlog", 5.0, nobody(&["label-improvement"]));
    l.tick();

    // The workflow, on the board, on a warm tick and in the single read.
    l.tick();
    let store = shelbi_state::raw_issue_store_for(P).unwrap();
    for (id, workflow) in [("eng-1", Some("bugfix")), ("eng-2", Some("other")), ("eng-3", None), ("eng-4", Some("bugfix"))] {
        assert_eq!(l.card(id).task.workflow.as_deref(), workflow, "{id}");
        assert_eq!(store.get(id).unwrap().unwrap().task.workflow.as_deref(), workflow, "{id}");
    }
    assert!(why("eng-1").text().contains("Workflow: bugfix"), "{}", why("eng-1").text());

    // Review: Support's two are held back. The unassigned bug is claimable.
    assert_eq!(eligible(), ["eng-1", "eng-3"]);

    // assigned_only, off by the rule and on by the project.
    assert_eq!(owner(&l.card("eng-1")), Some(TrackerOwner::ClaimOnStart));
    assert_eq!(event_owner_token(P, "eng-1").as_deref(), Some("unassigned claim=on_start"));
    assert_eq!(owner(&l.card("eng-5")), Some(TrackerOwner::Unassigned));
    assert!(start("eng-5").unwrap_err().contains("the project's agent rule"));
    assert_eq!(start("eng-1"), Ok(Claim::Took { login: "ada".into() }));

    // The project the other way: review on, turned off by nothing here; and
    // claiming on, turned off by nothing for a plain issue.
    set_project_rules(true, false);
    assert!(eligible().is_empty());
    assert_eq!(owner(&l.card("eng-5")), Some(TrackerOwner::ClaimOnStart));

    // The first metadata write records the rule's workflow; an edit of the
    // rule doesn't change it after that.
    store.set_fields("eng-1", IssueFields { branch: Some(Some("fix/it".into())), ..Default::default() }).unwrap();
    let file = shelbi_state::projects_dir_in(&l.rig.home).join("proj.yaml");
    let yaml = std::fs::read_to_string(&file).unwrap();
    assert!(yaml.contains("workflow: bugfix"), "{yaml}");
    std::fs::write(&file, yaml.replace("workflow: bugfix", "workflow: other")).unwrap();
    l.tick();
    l.tick();
    assert_eq!(l.card("eng-1").task.workflow.as_deref(), Some("bugfix"), "its own now");
    assert_eq!(l.card("eng-4").task.workflow.as_deref(), Some("other"), "still the rule's");
}

#[test]
fn on_linear_a_rule_turns_the_projects_review_off() {
    let set = rules("    ", "Bug").replace("require_review: true, assigned_only: true", "require_review: false");
    let l = LinearRig::new("linear-off", &set);
    set_project_rules(true, true);
    let mine = |ls: &[&str]| json!({ "assignee": user("user-ada"), "labels": labels(ls) });
    l.sim.seed("support", "state-backlog", 1.0, mine(&["label-shelbi"]));
    l.sim.seed("plain", "state-backlog", 2.0, mine(&["label-improvement"]));
    l.tick();
    assert_eq!(eligible(), ["eng-1"]);
}
