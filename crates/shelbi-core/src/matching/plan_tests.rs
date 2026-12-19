//! Tests for planning a new issue against the board rules.

use super::*;
use crate::matching::{rule_names, BoardRule};

/// The user's three rules, an exclusion, a parked rule and one no creator can
/// hold, on GitHub.
const RULES: &str = "
- name: My work
  match:
    assignee: me
    project: [Shelbi, Desktop]
    label: { none: [wontfix] }
- name: Triage
  match:
    assignee: unassigned
    label: needs-triage
- name: Bugs from support
  match:
    label: { all: [bug, from-support] }
  workflow: bugfix
- name: From Sam
  match:
    author: sam
- name: Private
  exclude: true
  match:
    label: private
- name: Q1 experiment
  enabled: false
  match:
    label: experiment
";

const GH: IssueTrackerBackend = IssueTrackerBackend::Github;

fn rules(s: &str) -> Vec<BoardRule> {
    yaml_serde::from_str(s).unwrap_or_else(|e| panic!("parse failed: {e}\n{s}"))
}

/// GitHub's resolution: every name is its own lowercased id; `me` is `ada`.
fn gh_res(rules: &[BoardRule]) -> Resolution {
    let mut res = Resolution { me: Some("ada".into()), ..Resolution::default() };
    for (field, name) in rule_names(rules) {
        res.insert(field, &name, [name.to_lowercase()]);
    }
    res
}

fn picks(list: &[(Field, &str)]) -> Vec<Pick> {
    list.iter().map(|(f, v)| Pick::parse(*f, v).unwrap()).collect()
}

fn plan(rules: &[BoardRule], rule: Option<&str>, asked: &[(Field, &str)]) -> Result<NewIssuePlan, CreateRefusal> {
    let res = gh_res(rules);
    let picks = picks(asked);
    plan_new_issue(rules, &res, GH, NewIssueAsk { rule, picks: &picks, status: "backlog" })
}

fn need(field: Field, value: &str) -> Need {
    Need { field, value: Pick::parse(field, value).unwrap().value }
}

/// The plan's issue, evaluated against the rules: on the board, and through
/// the rule the plan names.
fn assert_matches(rules: &[BoardRule], plan: &NewIssuePlan) {
    let res = gh_res(rules);
    let facts = facts_for(&plan.set, "backlog", &res);
    let m = evaluate(rules, &facts, &res);
    assert!(m.on_board, "{plan:?} isn't on the board: {m:?}");
    if let Some(rule) = &plan.rule {
        assert!(m.included_by.contains(rule), "{plan:?} doesn't match {rule}: {m:?}");
    }
}

#[test]
fn creating_under_each_rule_yields_an_issue_that_matches_it() {
    let rs = rules(RULES);
    let mine = plan(&rs, Some("My work"), &[(Field::Project, "Desktop")]).unwrap();
    assert_eq!(mine.rule.as_deref(), Some("My work"));
    assert_eq!(mine.names(Field::Project), vec!["Desktop"]);
    assert!(mine.assigns_me());
    assert_matches(&rs, &mine);

    let triage = plan(&rs, Some("triage"), &[]).unwrap();
    assert_eq!(triage.rule.as_deref(), Some("Triage"));
    assert_eq!(triage.names(Field::Label), vec!["needs-triage"]);
    assert!(triage.set.contains(&need(Field::Assignee, "unassigned")));
    assert!(!triage.assigns_me());
    assert_eq!(triage.added, vec![need(Field::Assignee, "unassigned"), need(Field::Label, "needs-triage")]);
    assert_matches(&rs, &triage);

    let bugs = plan(&rs, Some("Bugs from support"), &[]).unwrap();
    assert_eq!(bugs.names(Field::Label), vec!["bug", "from-support"]);
    assert!(bugs.assigns_me(), "a rule silent on the assignee gets the creator");
    assert_matches(&rs, &bugs);
    assert_eq!(
        bugs.note().unwrap(),
        "On the board through rule \u{201c}Bugs from support\u{201d}, which added label bug and label from-support."
    );
}

#[test]
fn the_default_rule_needs_its_either_or_picked() {
    let rs = rules(RULES);
    let err = plan(&rs, None, &[]).unwrap_err();
    let CreateRefusal::Rule { rule, named: false, problem: Problem::NeedsChoice(options), others } = &err else {
        panic!("{err:?}");
    };
    assert_eq!(rule, "My work");
    assert_eq!(options, &vec![vec![need(Field::Project, "Shelbi")], vec![need(Field::Project, "Desktop")]]);
    assert_eq!(others, &vec!["Triage".to_string(), "Bugs from support".to_string()]);
    let msg = err.message(HintStyle::Cli);
    assert!(msg.contains("needs project Shelbi or project Desktop"), "{msg}");
    assert!(msg.contains("Pass `--tracker-project Shelbi` or `--tracker-project Desktop`"), "{msg}");
    assert!(msg.contains("`--rule <name>`: \u{201c}Triage\u{201d}, \u{201c}Bugs from support\u{201d}"), "{msg}");
    assert!(err.message(HintStyle::App).contains("Pick one"));

    // Picking settles it, under the default rule.
    let ok = plan(&rs, None, &[(Field::Project, "Shelbi")]).unwrap();
    assert_eq!(ok.rule.as_deref(), Some("My work"));
    assert_matches(&rs, &ok);
}

#[test]
fn what_was_asked_for_wins_when_it_already_matches_a_rule() {
    let rs = rules(RULES);
    let ok = plan(&rs, None, &[(Field::Label, "bug"), (Field::Label, "from-support")]).unwrap();
    assert_eq!(ok.rule.as_deref(), Some("Bugs from support"));
    assert!(ok.added.is_empty());
    assert!(ok.assigns_me());

    // Contradicting the first rule falls through to one it fits.
    let ok = plan(&rs, None, &[(Field::Assignee, "unassigned")]).unwrap();
    assert_eq!(ok.rule.as_deref(), Some("Triage"));
    assert_eq!(ok.names(Field::Label), vec!["needs-triage"]);
}

#[test]
fn a_value_the_named_rule_keeps_off_is_refused_with_the_fix() {
    let rs = rules(RULES);
    let err = plan(&rs, Some("My work"), &[(Field::Project, "Shelbi"), (Field::Label, "wontfix")]).unwrap_err();
    let msg = err.message(HintStyle::Cli);
    assert!(msg.contains("board rule \u{201c}My work\u{201d} keeps label wontfix off"), "{msg}");
    assert!(msg.contains("Leave off `--label wontfix`"), "{msg}");

    let err = plan(&rs, Some("Triage"), &[(Field::Assignee, "me")]).unwrap_err();
    assert!(
        err.message(HintStyle::Cli).contains("needs unassigned, but assigned to you was asked for"),
        "{}",
        err.message(HintStyle::Cli)
    );
}

#[test]
fn a_rule_no_creator_can_hold_is_refused_by_name() {
    let rs = rules(RULES);
    let err = plan(&rs, Some("From Sam"), &[]).unwrap_err();
    let msg = err.message(HintStyle::Cli);
    assert!(msg.contains("can\u{2019}t hold a new issue: it needs author `sam`"), "{msg}");

    // Skipped as the default: alone, nothing can hold a new issue.
    let only = rules("- name: From Sam\n  match: { author: sam }\n");
    let err = plan(&only, None, &[]).unwrap_err();
    assert!(matches!(&err, CreateRefusal::NoRule(p) if p.len() == 1));
    assert!(err.message(HintStyle::Cli).contains("Create under one with `--rule <name>`"));
}

#[test]
fn unknown_disabled_and_exclude_rules_are_refused() {
    let rs = rules(RULES);
    let err = plan(&rs, Some("Nope"), &[]).unwrap_err();
    assert!(matches!(&err, CreateRefusal::UnknownRule { .. }));
    assert!(err.message(HintStyle::Cli).contains("Pass `--rule` one of: \u{201c}My work\u{201d}"));
    assert!(matches!(plan(&rs, Some("Private"), &[]), Err(CreateRefusal::NotInclude { exclude: true, .. })));
    assert!(matches!(plan(&rs, Some("Q1 experiment"), &[]), Err(CreateRefusal::NotInclude { exclude: false, .. })));
}

#[test]
fn an_exclude_rule_refuses_the_create() {
    let rs = rules(RULES);
    let err = plan(&rs, Some("Bugs from support"), &[(Field::Label, "private")]).unwrap_err();
    assert!(err.message(HintStyle::Cli).contains("would be hidden by the exclude rule \u{201c}Private\u{201d}"));

    // No include rules: everything is on the board but what an exclude rule hides.
    let only = rules("- name: Private\n  exclude: true\n  match: { label: private }\n");
    assert!(plan(&only, None, &[(Field::Label, "bug")]).is_ok());
    let err = plan(&only, None, &[(Field::Label, "private")]).unwrap_err();
    assert_eq!(err, CreateRefusal::Excluded(vec!["Private".into()]));
}

#[test]
fn no_rules_creates_as_asked_assigned_to_the_creator() {
    let ok = plan(&[], None, &[(Field::Label, "bug")]).unwrap();
    assert_eq!(ok.rule, None);
    assert_eq!(ok.set, vec![need(Field::Label, "bug"), need(Field::Assignee, "me")]);
}

#[test]
fn an_any_group_asking_for_the_creator_is_settled_by_default() {
    let rs = rules("- name: Shelbi work\n  match:\n    any:\n      - label: shelbi\n      - assignee: me\n");
    let ok = plan(&rs, None, &[]).unwrap();
    assert_eq!(ok.rule.as_deref(), Some("Shelbi work"));
    assert!(ok.assigns_me());
}

#[test]
fn a_status_condition_needs_the_issue_to_start_there() {
    let rs = rules("- name: Ready\n  match: { status: todo, label: ready }\n");
    let err = plan(&rs, Some("Ready"), &[]).unwrap_err();
    assert!(err.message(HintStyle::Cli).contains("Pass `--status todo`"), "{}", err.message(HintStyle::Cli));
    let res = gh_res(&rs);
    let ok = plan_new_issue(&rs, &res, GH, NewIssueAsk { rule: None, picks: &[], status: "todo" }).unwrap();
    assert_eq!(ok.set, vec![need(Field::Label, "ready"), need(Field::Assignee, "me")]);
}

#[test]
fn an_open_field_needs_a_value() {
    let rs = rules("- name: Planned\n  match: { milestone: any }\n");
    let err = plan(&rs, None, &[]).unwrap_err();
    assert!(err.message(HintStyle::Cli).contains("needs some milestone. Pass `--milestone <name>`"));
    assert!(plan(&rs, None, &[(Field::Milestone, "v2")]).is_ok());
}

#[test]
fn the_dialog_is_offered_each_rule_with_its_choices() {
    let rs = rules(RULES);
    let options = new_issue_options(&rs, &gh_res(&rs), GH);
    let names: Vec<&str> = options.rules.iter().map(|r| r.name.as_str()).collect();
    assert_eq!(names, vec!["My work", "Triage", "Bugs from support", "From Sam"]);
    assert_eq!(options.default_rule(), Some(0));
    let mine = &options.rules[0];
    assert_eq!(mine.gets, "assigned to you \u{00b7} not label wontfix");
    let labels: Vec<&str> = mine.options.iter().map(|o| o.label.as_str()).collect();
    assert_eq!(labels, vec!["project Shelbi", "project Desktop"]);
    assert_eq!(mine.options[1].picks, vec![PickText { field: Field::Project, value: "Desktop".into() }]);
    assert!(options.rules[1].options.is_empty());
    assert_eq!(options.rules[1].gets, "unassigned \u{00b7} label needs-triage");
    assert_eq!(options.rules[3].blocked, vec!["it needs author `sam`".to_string()]);

    // Every option, sent back as picks, plans an issue that matches its rule.
    for rule in options.rules.iter().filter(|r| r.blocked.is_empty()) {
        let sets: Vec<Vec<PickText>> = if rule.options.is_empty() {
            vec![Vec::new()]
        } else {
            rule.options.iter().map(|o| o.picks.clone()).collect()
        };
        for sent in sets {
            let asked: Vec<Pick> = sent.iter().map(|p| Pick::parse(p.field, &p.value).unwrap()).collect();
            let res = gh_res(&rs);
            let plan =
                plan_new_issue(&rs, &res, GH, NewIssueAsk { rule: Some(&rule.name), picks: &asked, status: "backlog" })
                    .unwrap_or_else(|e| panic!("{}: {}", rule.name, e.message(HintStyle::App)));
            assert_matches(&rs, &plan);
        }
    }
}

#[test]
fn nested_choices_are_offered_as_every_combination() {
    let rs = rules(
        "- name: Pickups\n  match:\n    all:\n      - label: [a, b]\n      - any:\n          - milestone: v1\n          - milestone: v2\n",
    );
    let options = new_issue_options(&rs, &gh_res(&rs), GH);
    let labels: Vec<&str> = options.rules[0].options.iter().map(|o| o.label.as_str()).collect();
    assert_eq!(
        labels,
        vec!["label a and milestone v1", "label a and milestone v2", "label b and milestone v1", "label b and milestone v2"]
    );
    let ok = plan(&rs, None, &[(Field::Label, "b"), (Field::Milestone, "v2")]).unwrap();
    assert_matches(&rs, &ok);
}
