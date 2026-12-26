//! Tests for board rules.

use std::collections::BTreeSet;

use super::*;
use crate::model::{IssueTrackerBackend, IssueTrackerConfig, LinearConnection};

// --- helpers -------------------------------------------------------------------

fn yaml(s: &str) -> yaml_serde::Value {
    yaml_serde::from_str(s).unwrap()
}

fn tracker(s: &str) -> IssueTrackerConfig {
    yaml_serde::from_str(s).unwrap_or_else(|e| panic!("parse failed: {e}\n{s}"))
}

/// Shorthand in, same shorthand out: the serialized config is the same YAML
/// tree as the input.
fn assert_round_trips(s: &str) -> IssueTrackerConfig {
    let cfg = tracker(s);
    let out = yaml_serde::to_value(&cfg).unwrap();
    assert_eq!(out, yaml(s), "round trip changed the YAML:\n{}", yaml_serde::to_string(&cfg).unwrap());
    let again: IssueTrackerConfig = yaml_serde::from_value(out).unwrap();
    assert_eq!(again, cfg);
    cfg
}

fn rules_of(s: &str) -> Vec<BoardRule> {
    yaml_serde::from_str(s).unwrap_or_else(|e| panic!("parse failed: {e}\n{s}"))
}

fn rule(s: &str) -> BoardRule {
    yaml_serde::from_str(s).unwrap_or_else(|e| panic!("parse failed: {e}\n{s}"))
}

fn rule_err(s: &str) -> String {
    yaml_serde::from_str::<BoardRule>(s).unwrap_err().to_string()
}

fn cond_yaml(c: &Condition) -> String {
    yaml_serde::to_string(c).unwrap()
}

/// Every name resolves to `id-<lowercased name>`; `me` is `id-me`.
fn resolve_all(rules: &[BoardRule]) -> Resolution {
    let mut res = Resolution { me: Some("id-me".into()), ..Resolution::default() };
    for (field, name) in rule_names(rules) {
        res.insert(field, &name, [format!("id-{}", name.to_lowercase())]);
    }
    res
}

fn r(name: &str) -> FactRef {
    FactRef::new(format!("id-{}", name.to_lowercase()), name)
}

fn me() -> FactRef {
    FactRef::new("id-me", "John Long")
}

fn errors(diags: &[RuleDiagnostic]) -> Vec<&'static str> {
    diags.iter().filter(|d| d.level == DiagnosticLevel::Error).map(|d| d.code).collect()
}

fn codes(diags: &[RuleDiagnostic]) -> Vec<&'static str> {
    diags.iter().map(|d| d.code).collect()
}

// --- plan §1.5 examples ----------------------------------------------------------

const MY_WORK: &str = "
backend: linear
linear:
  team: ENG
  rules:
    - name: My work
      match:
        assignee: me
        project: [Shelbi, Desktop]
        label: { none: [wontfix] }
";

const SHELBI_WORK: &str = "
backend: github
github:
  repo: jlong/shelbi
  rules:
    - name: Shelbi work
      match:
        any:
          - label: shelbi
          - assignee: me
";

const TWO_RULES: &str = "
backend: github
github:
  repo: jlong/shelbi
  rules:
    - name: Labelled shelbi
      match: { label: shelbi }
    - name: Mine
      match: { assignee: me }
";

const USERS_RULES: &str = "
backend: linear
linear:
  team: ENG
  rules:
    - name: My work
      match:
        assignee: me
        project: [Shelbi, Desktop]
        label: { none: [wontfix] }
    - name: Triage
      match:
        assignee: unassigned
        label: needs-triage
      agent_rules: { require_review: true, assigned_only: false }
    - name: Bugs from support
      match:
        label: { all: [bug, from-support] }
      workflow: bugfix
    - name: Private
      exclude: true
      match:
        label: private
    - name: Q1 experiment
      enabled: false
      match:
        label: experiment
agent_rules:
  require_review: true
";

const SHELBI_PICKUPS: &str = "
backend: linear
linear:
  team: ENG
  rules:
    - name: Shelbi pickups
      match:
        all:
          - project: Shelbi
          - any:
              - assignee: me
              - all:
                  - assignee: unassigned
                  - label: good-first-issue
";

const EXCEPT_PRIVATE: &str = "
backend: github
github:
  repo: jlong/shelbi
  rules:
    - name: Private
      exclude: true
      match: { label: private }
";

const THIS_CYCLE: &str = "
backend: linear
linear:
  team: ENG
  rules:
    - name: This cycle
      match:
        cycle: current
        priority: { at_least: high }
        status: { none: [Triage] }
";

const EXAMPLES: [&str; 7] =
    [MY_WORK, SHELBI_WORK, TWO_RULES, USERS_RULES, SHELBI_PICKUPS, EXCEPT_PRIVATE, THIS_CYCLE];

#[test]
fn every_plan_example_round_trips_inside_its_tracker_block() {
    for example in EXAMPLES {
        let cfg = assert_round_trips(example);
        cfg.validate().unwrap();
        assert!(!cfg.rules().is_empty());
        let diags = cfg.rule_diagnostics(Some(&["task".into(), "bugfix".into()]), None);
        assert_eq!(errors(&diags), Vec::<&str>::new(), "{example}");
    }
}

#[test]
fn the_examples_parse_to_the_model_they_mean() {
    let cfg = tracker(MY_WORK);
    let rules = cfg.rules();
    assert_eq!(rules.len(), 1);
    assert_eq!(
        rules[0].matcher,
        Condition::Fields(vec![
            FieldCondition::any_of(Field::Assignee, [Value::Me]),
            FieldCondition::any_of(Field::Project, [Value::name("Shelbi"), Value::name("Desktop")]),
            FieldCondition::none_of(Field::Label, [Value::name("wontfix")]),
        ])
    );

    let cfg = tracker(USERS_RULES);
    let rules = cfg.rules();
    assert_eq!(rules[1].agent_rules, AgentRulesOverride { require_review: Some(true), assigned_only: Some(false) });
    assert_eq!(rules[1].matcher.field_conditions()[0].any, Some(vec![Value::Unassigned]));
    assert_eq!(rules[2].workflow.as_deref(), Some("bugfix"));
    assert!(rules[3].exclude && rules[3].enabled);
    assert!(!rules[4].enabled && !rules[4].exclude);

    let cfg = tracker(THIS_CYCLE);
    let fields = cfg.rules()[0].matcher.field_conditions();
    assert_eq!(fields[0].any, Some(vec![Value::Cycle(CycleRef::Current)]));
    assert_eq!(fields[1].at_least, Some(Priority::High));
    assert_eq!(fields[2].none, Some(vec![Value::name("Triage")]));
}

#[test]
fn a_config_without_rules_serializes_unchanged() {
    let cfg = tracker("backend: linear\nlinear:\n  team: ENG\n  label: shelbi\n");
    assert!(cfg.linear.as_ref().unwrap().rules.is_empty());
    assert_eq!(
        yaml_serde::to_string(&cfg).unwrap(),
        "backend: linear\nlinear:\n  team: ENG\n  label: shelbi\n"
    );
    let gh = tracker("backend: github\ngithub:\n  repo: o/r\n");
    assert_eq!(yaml_serde::to_string(&gh).unwrap(), "backend: github\ngithub:\n  repo: o/r\n");
    assert!(IssueTrackerConfig::default().is_default());
}

// --- shorthand ---------------------------------------------------------------------

#[test]
fn values_are_written_in_their_shortest_form() {
    let c = Condition::field(FieldCondition::any_of(Field::Label, [Value::name("bug")]));
    assert_eq!(cond_yaml(&c), "label: bug\n");
    let c = rule("name: x\nmatch: { label: { any: [bug] } }").matcher;
    assert_eq!(cond_yaml(&c), "label: bug\n");
    let c = rule("name: x\nmatch: { label: [bug] }").matcher;
    assert_eq!(cond_yaml(&c), "label: bug\n");
    let c = rule("name: x\nmatch: { label: { any: [bug, regression] } }").matcher;
    assert_eq!(cond_yaml(&c), "label:\n- bug\n- regression\n");
    let c = rule("name: x\nmatch: { label: { any: [bug], none: [wontfix] } }").matcher;
    assert_eq!(cond_yaml(&c), "label:\n  any:\n  - bug\n  none:\n  - wontfix\n");
    let c = rule("name: x\nmatch: { cycle: 12 }").matcher;
    assert_eq!(cond_yaml(&c), "cycle: 12\n");
}

#[test]
fn reserved_words_are_words_bare_and_names_in_explicit_lists() {
    let fc = |s: &str| rule(s).matcher.field_conditions()[0].clone();
    assert_eq!(fc("name: x\nmatch: { assignee: unassigned }").any, Some(vec![Value::Unassigned]));
    assert_eq!(fc("name: x\nmatch: { assignee: [me, unassigned] }").any, Some(vec![Value::Me, Value::Unassigned]));
    assert_eq!(fc("name: x\nmatch: { assignee: Anyone }").any, Some(vec![Value::Anyone]));
    assert_eq!(fc("name: x\nmatch: { assignee: { none: [me] } }").none, Some(vec![Value::Me]));
    assert_eq!(fc("name: x\nmatch: { project: none }").any, Some(vec![Value::NoneSet]));
    assert_eq!(fc("name: x\nmatch: { milestone: any }").any, Some(vec![Value::AnySet]));
    // A real project called "none" is written in an explicit list.
    let named = fc("name: x\nmatch: { project: { any: [none] } }");
    assert_eq!(named.any, Some(vec![Value::name("none")]));
    assert_eq!(cond_yaml(&Condition::field(named)), "project:\n  any:\n  - none\n");
    // Label has no reserved words; `me` is only a word for people.
    assert_eq!(fc("name: x\nmatch: { label: none }").any, Some(vec![Value::name("none")]));
    assert_eq!(fc("name: x\nmatch: { label: me }").any, Some(vec![Value::name("me")]));
    assert_eq!(fc("name: x\nmatch: { priority: [urgent, none] }").any, Some(vec![Value::Priority(Priority::Urgent), Value::NoneSet]));
    assert_eq!(fc("name: x\nmatch: { cycle: { none: [previous, \"3\"] } }").none, Some(vec![Value::Cycle(CycleRef::Previous), Value::Cycle(CycleRef::Number(3))]));
}

#[test]
fn a_value_an_explicit_list_cant_hold_is_refused_on_write() {
    let c = Condition::field(FieldCondition {
        none: Some(vec![Value::name("x")]),
        ..FieldCondition::any_of(Field::Assignee, [Value::Unassigned])
    });
    let err = yaml_serde::to_string(&c).unwrap_err().to_string();
    assert!(err.contains("can't hold `unassigned`"), "{err}");
}

#[test]
fn malformed_rules_are_refused_with_the_reason() {
    assert!(rule_err("name: x\nmatch: { lable: bug }").contains("unknown field `lable`"));
    assert!(rule_err("name: x\nmatch: { label: bug, any: [{ assignee: me }] }").contains("can't share its map"));
    assert!(rule_err("name: x\nmatch: { any: { label: bug } }").contains("takes a list of conditions"));
    assert!(rule_err("name: x\nmatch: { label: { at_least: high } }").contains("applies only to `priority`"));
    assert!(rule_err("name: x\nmatch: { priority: hgh }").contains("not `hgh`"));
    assert!(rule_err("name: x\nmatch: { cycle: soon }").contains("cycle number"));
    assert!(rule_err("name: x\nmatch: { label: { some: [a] } }").contains("unknown key `some`"));
    assert!(rule_err("name: x\nmatch: { label: ~ }").contains("needs a value"));
    assert!(rule_err("name: x\nmatch: { label: [[a]] }").contains("single words or names"));
    // A typo'd rule key must not quietly turn an exclude rule into an include.
    assert!(rule_err("name: x\nexlude: true\nmatch: { label: a }").contains("exlude"));
}

#[test]
fn rules_also_travel_as_json() {
    let cfg = tracker(USERS_RULES);
    let json = serde_json_like(&cfg);
    let back: IssueTrackerConfig = yaml_serde::from_str(&json).unwrap();
    assert_eq!(back, cfg);
}

/// JSON is a YAML subset: write flow-style JSON by hand through the generic
/// `Serialize` (no serde_json dependency in this crate).
fn serde_json_like(cfg: &IssueTrackerConfig) -> String {
    fn emit(v: &yaml_serde::Value, out: &mut String) {
        use yaml_serde::Value as Y;
        match v {
            Y::Null => out.push_str("null"),
            Y::Bool(b) => out.push_str(&b.to_string()),
            Y::Number(n) => out.push_str(&n.to_string()),
            Y::String(s) => out.push_str(&format!("{s:?}")),
            Y::Sequence(items) => {
                out.push('[');
                for (i, item) in items.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    emit(item, out);
                }
                out.push(']');
            }
            Y::Mapping(map) => {
                out.push('{');
                for (i, (k, v)) in map.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    emit(k, out);
                    out.push(':');
                    emit(v, out);
                }
                out.push('}');
            }
            Y::Tagged(_) => unreachable!(),
        }
    }
    let mut out = String::new();
    emit(&yaml_serde::to_value(cfg).unwrap(), &mut out);
    out
}

// --- membership (D2, U2, U10) ---------------------------------------------------

#[test]
fn no_include_rules_means_everything_in_scope() {
    let facts = IssueFacts { labels: vec![r("bug")], ..IssueFacts::default() };
    let res = Resolution::default();
    assert!(evaluate(&[], &facts, &res).on_board);
    let only_exclude = rules_of("- name: Private\n  exclude: true\n  match: { label: private }");
    let res = resolve_all(&only_exclude);
    assert!(evaluate(&only_exclude, &facts, &res).on_board);
    let private = IssueFacts { labels: vec![r("private")], ..IssueFacts::default() };
    let m = evaluate(&only_exclude, &private, &res);
    assert!(!m.on_board);
    assert_eq!(m.excluded_by, vec!["Private"]);
    // Every include rule off: everything in scope again.
    let off = rules_of("- name: Mine\n  enabled: false\n  match: { assignee: me }");
    assert!(evaluate(&off, &facts, &resolve_all(&off)).on_board);
}

#[test]
fn an_issue_is_on_the_board_when_any_include_rule_matches() {
    let rules = tracker(TWO_RULES).rules().to_vec();
    let res = resolve_all(&rules);
    let labelled = IssueFacts { labels: vec![r("shelbi")], ..IssueFacts::default() };
    let mine = IssueFacts { assignees: vec![me()], ..IssueFacts::default() };
    let both = IssueFacts { labels: vec![r("shelbi")], assignees: vec![me()], ..IssueFacts::default() };
    let neither = IssueFacts { labels: vec![r("bug")], ..IssueFacts::default() };
    assert_eq!(evaluate(&rules, &labelled, &res).included_by, vec!["Labelled shelbi"]);
    assert_eq!(evaluate(&rules, &mine, &res).included_by, vec!["Mine"]);
    assert_eq!(evaluate(&rules, &both, &res).included_by, vec!["Labelled shelbi", "Mine"]);
    assert!(!evaluate(&rules, &neither, &res).on_board);
}

#[test]
fn exclude_wins_whatever_its_place_in_the_list() {
    let include = BoardRule::include("Mine", Condition::field(FieldCondition::any_of(Field::Assignee, [Value::Me])));
    let exclude = BoardRule::exclude("Private", Condition::field(FieldCondition::any_of(Field::Label, [Value::name("private")])));
    let facts = IssueFacts { assignees: vec![me()], labels: vec![r("private")], ..IssueFacts::default() };
    for rules in [vec![include.clone(), exclude.clone()], vec![exclude.clone(), include.clone()]] {
        let res = resolve_all(&rules);
        let m = evaluate(&rules, &facts, &res);
        assert!(!m.on_board);
        assert_eq!(m.included_by, vec!["Mine"]);
        assert_eq!(m.excluded_by, vec!["Private"]);
    }
}

#[test]
fn disabled_rules_are_ignored() {
    let rules = tracker(USERS_RULES).rules().to_vec();
    let res = resolve_all(&rules);
    // Only the disabled "Q1 experiment" rule would take it.
    let experiment = IssueFacts { labels: vec![r("experiment")], ..IssueFacts::default() };
    assert!(!evaluate(&rules, &experiment, &res).on_board);
    // A disabled exclude rule hides nothing.
    let mut rules = rules;
    rules[3].enabled = false;
    let mine_private = IssueFacts {
        assignees: vec![me()],
        projects: vec![r("Shelbi")],
        labels: vec![r("private")],
        ..IssueFacts::default()
    };
    assert!(evaluate(&rules, &mine_private, &res).on_board);
}

#[test]
fn a_broken_exclude_rule_is_ignored_and_reported() {
    let rules = tracker(USERS_RULES).rules().to_vec();
    let mut res = resolve_all(&rules);
    res.names.remove("label:private");
    let facts = IssueFacts {
        assignees: vec![me()],
        projects: vec![r("Desktop")],
        labels: vec![r("private")],
        ..IssueFacts::default()
    };
    let m = evaluate(&rules, &facts, &res);
    assert!(m.on_board, "the broken exclude rule must not hide anything");
    assert_eq!(m.ignored.len(), 1);
    assert_eq!(m.ignored[0].name, "Private");
    assert_eq!(m.ignored[0].broken[0].problem, BrokenProblem::Unknown);
    assert!(m.ignored[0].broken[0].describe().contains("label `private`"));
    let trace = explain(&rules, &facts, &res);
    assert_eq!(trace.rules[3].outcome, RuleOutcome::Ignored);
    assert!(trace.on_board);

    // An ambiguous name is broken the same way.
    res.insert_ambiguous(Field::Label, "private", ["l1", "l2"]);
    let m = evaluate(&rules, &facts, &res);
    assert!(m.on_board);
    assert!(matches!(m.ignored[0].broken[0].problem, BrokenProblem::Ambiguous(_)));
}

#[test]
fn a_broken_include_reference_matches_nothing_it_needed() {
    let rules = rules_of("- name: Bugs\n  match: { label: bug }\n- name: Not wontfix\n  match: { label: { none: [wontfix] } }");
    let res = Resolution::default();
    let facts = IssueFacts { labels: vec![FactRef::new("id-bug", "bug")], ..IssueFacts::default() };
    let m = evaluate(&rules, &facts, &res);
    // `bug` is unknown, so "Bugs" can't match; nothing has the unknown
    // `wontfix`, so "Not wontfix" does.
    assert_eq!(m.included_by, vec!["Not wontfix"]);
    assert!(m.ignored.is_empty());
    let trace = explain(&rules, &facts, &res);
    assert_eq!(trace.rules[0].broken.len(), 1);
    assert_eq!(trace.rules[0].outcome, RuleOutcome::NotMatched);
}

#[test]
fn group_labels_match_their_children_and_names_ignore_case() {
    let rules = rules_of("- name: Area\n  match: { label: Area }");
    let mut res = Resolution::default();
    res.insert(Field::Label, "AREA", ["l-area-ui", "l-area-api"]);
    let facts = IssueFacts { labels: vec![FactRef::new("l-area-api", "Area/API")], ..IssueFacts::default() };
    assert!(evaluate(&rules, &facts, &res).on_board);
}

#[test]
fn field_forms_mean_what_the_plan_says() {
    let res = |rules: &[BoardRule]| resolve_all(rules);
    let on = |rule_yaml: &str, facts: &IssueFacts| {
        let rules = rules_of(rule_yaml);
        evaluate(&rules, facts, &res(&rules)).on_board
    };
    let bug_support = IssueFacts { labels: vec![r("bug"), r("from-support")], ..IssueFacts::default() };
    let bug = IssueFacts { labels: vec![r("bug")], ..IssueFacts::default() };
    let none = IssueFacts::default();
    let all = "- name: x\n  match: { label: { all: [bug, from-support] } }";
    assert!(on(all, &bug_support));
    assert!(!on(all, &bug));
    let unassigned = "- name: x\n  match: { assignee: unassigned }";
    assert!(on(unassigned, &none));
    assert!(!on(unassigned, &IssueFacts { assignees: vec![me()], ..IssueFacts::default() }));
    let anyone = "- name: x\n  match: { assignee: anyone }";
    assert!(on(anyone, &IssueFacts { assignees: vec![r("sam")], ..IssueFacts::default() }));
    assert!(!on(anyone, &none));
    let not_mine = "- name: x\n  match: { assignee: { none: [me] } }";
    assert!(on(not_mine, &none));
    assert!(!on(not_mine, &IssueFacts { assignees: vec![me(), r("sam")], ..IssueFacts::default() }));
    let no_project = "- name: x\n  match: { project: none }";
    assert!(on(no_project, &none));
    assert!(!on(no_project, &IssueFacts { projects: vec![r("Shelbi")], ..IssueFacts::default() }));
    let high = "- name: x\n  match: { priority: { at_least: high } }";
    assert!(on(high, &IssueFacts { priority: Some(Priority::Urgent), ..IssueFacts::default() }));
    assert!(on(high, &IssueFacts { priority: Some(Priority::High), ..IssueFacts::default() }));
    assert!(!on(high, &IssueFacts { priority: Some(Priority::Medium), ..IssueFacts::default() }));
    assert!(!on(high, &none), "no priority is unranked");
    let low_end = "- name: x\n  match: { priority: { at_most: medium } }";
    assert!(on(low_end, &IssueFacts { priority: Some(Priority::Low), ..IssueFacts::default() }));
    assert!(!on(low_end, &IssueFacts { priority: Some(Priority::High), ..IssueFacts::default() }));
}

#[test]
fn cycles_match_relative_to_the_resolved_cycles() {
    let rules = rules_of("- name: Now\n  match: { cycle: current }\n- name: Twelve\n  match: { cycle: 12 }");
    let mut res = resolve_all(&rules);
    res.current_cycle = Some("cy-12".into());
    let in_12 = IssueFacts { cycle: Some(CycleFact { id: "cy-12".into(), number: 12 }), ..IssueFacts::default() };
    assert_eq!(evaluate(&rules, &in_12, &res).included_by, vec!["Now", "Twelve"]);
    res.current_cycle = Some("cy-13".into());
    assert_eq!(evaluate(&rules, &in_12, &res).included_by, vec!["Twelve"]);
    assert!(!evaluate(&rules, &IssueFacts::default(), &res).on_board);
}

// --- attributes (D8) ---------------------------------------------------------------

#[test]
fn each_attribute_comes_from_the_first_matching_rule_that_sets_it() {
    let rules = rules_of(
        "
- name: Mine
  match: { assignee: me }
- name: Triage
  match: { label: needs-triage }
  agent_rules: { require_review: true, assigned_only: false }
- name: Bugs
  match: { label: bug }
  workflow: bugfix
  agent_rules: { require_review: false }
- name: Off
  enabled: false
  match: { label: bug }
  workflow: never
",
    );
    let res = resolve_all(&rules);
    let facts = IssueFacts { assignees: vec![me()], labels: vec![r("bug"), r("needs-triage")], native: true, ..IssueFacts::default() };
    let m = evaluate(&rules, &facts, &res);
    assert_eq!(m.attrs.workflow, Some(Sourced { value: "bugfix".into(), rule: "Bugs".into() }));
    assert_eq!(m.attrs.require_review, Some(Sourced { value: true, rule: "Triage".into() }));
    assert_eq!(m.attrs.assigned_only, Some(Sourced { value: false, rule: "Triage".into() }));
    let project = crate::model::AgentRules::default();
    assert_eq!(
        m.attrs.agent_rules(project),
        crate::model::AgentRules { require_review: true, assigned_only: false }
    );
    // Only "Mine" matches: every attribute is the project default.
    let mine = IssueFacts { assignees: vec![me()], ..IssueFacts::default() };
    let m = evaluate(&rules, &mine, &res);
    assert_eq!(m.attrs, ResolvedAttrs::default());
    assert_eq!(m.attrs.agent_rules(project), project);
    assert_eq!(explain(&rules, &facts, &res).attrs, evaluate(&rules, &facts, &res).attrs);
}

#[test]
fn a_rules_workflow_applies_only_to_an_issue_with_no_shelbi_metadata() {
    let rules = rules_of("
- name: Bugs
  match: { label: bug }
  workflow: bugfix
  agent_rules: { require_review: true }
");
    let res = resolve_all(&rules);
    let native = IssueFacts { labels: vec![r("bug")], native: true, ..IssueFacts::default() };
    let known = IssueFacts { native: false, ..native.clone() };
    assert_eq!(evaluate(&rules, &native, &res).attrs.workflow.map(|w| w.value).as_deref(), Some("bugfix"));
    // It keeps its own workflow; the agent rules still follow the rule.
    let attrs = evaluate(&rules, &known, &res).attrs;
    assert_eq!(attrs.workflow, None);
    assert_eq!(attrs.require_review, Some(Sourced { value: true, rule: "Bugs".into() }));

    let mut trace = explain(&rules, &known, &res);
    trace.keep_own_workflow(&rules, &known, "task");
    assert_eq!(attrs_line(&trace).unwrap(), "Workflow: task (its own) · Review before start: on (from Bugs)");
    let mut trace = explain(&rules, &native, &res);
    trace.keep_own_workflow(&rules, &native, "task");
    assert_eq!(attrs_line(&trace).unwrap(), "Workflow: bugfix (from Bugs) · Review before start: on (from Bugs)");
}

#[test]
fn a_rule_that_requires_review_but_cant_be_read_holds_the_issue_back() {
    let rules = rules_of("
- name: Bugs
  match: { label: bug }
- name: Roadmap
  match: { project: Roadmap, label: { none: [chore] } }
  agent_rules: { require_review: true }
");
    let project = crate::model::AgentRules::default();
    let bug = IssueFacts { labels: vec![r("bug")], ..IssueFacts::default() };
    let review = |facts: &IssueFacts, res: &Resolution| evaluate(&rules, facts, res).attrs.agent_rules(project).require_review;

    // Projects can't be read at all: the rule might match.
    let mut no_scope = resolve_all(&rules);
    no_scope.insert_needs_scope(Field::Project, "Roadmap", "read:project");
    assert!(review(&bug, &no_scope));
    // A condition that can be read and fails settles it.
    let chore = IssueFacts { labels: vec![r("bug"), r("chore")], ..IssueFacts::default() };
    assert!(!review(&chore, &no_scope));

    // Projects are readable, but this read didn't see them.
    let res = resolve_all(&rules);
    assert!(!review(&bug, &res), "in no project: the rule doesn't match");
    assert!(review(&IssueFacts { unread: vec![Field::Project], ..bug.clone() }, &res));

    // An earlier matching rule that settles review wins, as it would anyway.
    let mut first = rules.clone();
    first[0].agent_rules.require_review = Some(false);
    assert!(!evaluate(&first, &bug, &no_scope).attrs.agent_rules(project).require_review);
}

// --- explain (D19) -----------------------------------------------------------------

#[test]
fn explain_names_each_condition_and_the_issues_values() {
    let rules = tracker(USERS_RULES).rules().to_vec();
    let res = resolve_all(&rules);
    let facts = IssueFacts {
        assignees: vec![me()],
        projects: vec![r("Shelbi")],
        labels: vec![r("bug")],
        ..IssueFacts::default()
    };
    let t = explain(&rules, &facts, &res);
    assert!(t.on_board && !t.no_include_rules);
    let outcomes: Vec<_> = t.rules.iter().map(|r| (r.name.as_str(), r.outcome)).collect();
    assert_eq!(
        outcomes,
        vec![
            ("My work", RuleOutcome::Matched),
            ("Triage", RuleOutcome::NotMatched),
            ("Bugs from support", RuleOutcome::NotMatched),
            ("Private", RuleOutcome::NotMatched),
            ("Q1 experiment", RuleOutcome::Off),
        ]
    );
    let ConditionTrace::Fields { fields, .. } = &t.rules[0].condition else { panic!() };
    let lines: Vec<String> = fields.iter().map(|f| f.checks[0].describe(f.field)).collect();
    assert_eq!(lines, vec!["assignee is me", "project is any of Shelbi, Desktop", "label has none of wontfix"]);
    assert_eq!(fields[0].actual, vec!["John Long"]);
    assert_eq!(fields[2].actual, vec!["bug"]);
    let ConditionTrace::Fields { fields, .. } = &t.rules[2].condition else { panic!() };
    let check = &fields[0].checks[0];
    assert_eq!(check.describe(Field::Label), "label has all of bug, from-support");
    assert_eq!(check.held, vec![Value::name("bug")]);
    let ConditionTrace::Fields { fields, .. } = &t.rules[3].condition else { panic!() };
    assert_eq!(fields[0].checks[0].describe(Field::Label), "label has private");
    let ConditionTrace::Fields { fields, .. } = &t.rules[1].condition else { panic!() };
    assert_eq!(fields[0].checks[0].describe(Field::Assignee), "assignee is unassigned");
    assert!(!fields[0].matched);
    // The trace serializes for `issue why --format json`.
    let json = yaml_serde::to_string(&t).unwrap();
    assert!(json.contains("outcome: matched"), "{json}");
}

// --- legacy Linear filters (D10) -------------------------------------------------

/// Today's `matches_filters` (`linear_store/mapping.rs`), restated over
/// resolved ids.
fn legacy_matches(project: Option<&str>, label: Option<&str>, assignee: Option<&str>, facts: &IssueFacts) -> bool {
    let project_ok = project.is_none_or(|p| facts.projects.first().is_some_and(|ip| ip.id == p));
    let label_ok = label.is_none_or(|l| facts.labels.iter().any(|il| il.id == l));
    let assignee_ok = assignee.is_none_or(|a| facts.assignees.first().is_some_and(|u| u.id == a));
    project_ok && label_ok && assignee_ok
}

#[test]
fn legacy_linear_filters_normalize_to_a_rule_that_evaluates_like_todays_filter() {
    let projects: [Option<&str>; 2] = [None, Some("Shelbi")];
    let labels: [Option<&str>; 2] = [None, Some("shelbi")];
    let assignees: [Option<&str>; 3] = [None, Some("me"), Some("grace@example.com")];
    // Issue facts: every combination of project / labels / assignee.
    let fact_projects = [vec![], vec![FactRef::new("p-shelbi", "Shelbi")], vec![FactRef::new("p-other", "Other")]];
    let fact_labels = [
        vec![],
        vec![FactRef::new("l-shelbi", "shelbi")],
        vec![FactRef::new("l-bug", "bug")],
        vec![FactRef::new("l-bug", "bug"), FactRef::new("l-shelbi", "shelbi")],
    ];
    let fact_assignees = [
        vec![],
        vec![FactRef::new("u-me", "me")],
        vec![FactRef::new("u-grace", "grace")],
        vec![FactRef::new("u-other", "other")],
    ];
    let mut cases = 0;
    for project in projects {
        for label in labels {
            for assignee in assignees {
                let conn = LinearConnection {
                    team: "ENG".into(),
                    project: project.map(str::to_string),
                    label: label.map(str::to_string),
                    assignee: assignee.map(str::to_string),
                    rules: Vec::new(),
                };
                // The resolver's ids, exactly as `resolve_filters` would give.
                let mut res = Resolution { me: Some("u-me".into()), ..Resolution::default() };
                res.insert(Field::Project, "Shelbi", ["p-shelbi"]);
                res.insert(Field::Label, "shelbi", ["l-shelbi"]);
                res.insert(Field::Assignee, "grace@example.com", ["u-grace"]);
                let resolved_assignee = assignee.map(|a| if a == "me" { "u-me" } else { "u-grace" });
                let rules = conn.effective_rules();
                let cfg = IssueTrackerConfig {
                    backend: IssueTrackerBackend::Linear,
                    linear: Some(conn.clone()),
                    ..IssueTrackerConfig::default()
                };
                assert_eq!(cfg.effective_rules(), rules);
                if conn.has_legacy_filters() {
                    assert_eq!(rules.len(), 1);
                    assert_eq!(rules[0].name, LEGACY_LINEAR_RULE_NAME);
                } else {
                    assert!(rules.is_empty(), "no filters: everything in the team");
                }
                for fp in &fact_projects {
                    for fl in &fact_labels {
                        for fa in &fact_assignees {
                            let facts = IssueFacts {
                                projects: fp.clone(),
                                labels: fl.clone(),
                                assignees: fa.clone(),
                                ..IssueFacts::default()
                            };
                            let want = legacy_matches(
                                project.map(|_| "p-shelbi"),
                                label.map(|_| "l-shelbi"),
                                resolved_assignee,
                                &facts,
                            );
                            let got = evaluate(&rules, &facts, &res).on_board;
                            assert_eq!(got, want, "{conn:?} on {facts:?}");
                            cases += 1;
                        }
                    }
                }
            }
        }
    }
    assert_eq!(cases, 12 * 48);
}

#[test]
fn the_legacy_rule_writes_as_plain_yaml() {
    let conn = LinearConnection {
        team: "ENG".into(),
        project: Some("none".into()),
        label: Some("shelbi".into()),
        assignee: Some("ME".into()),
        rules: Vec::new(),
    };
    let rule = legacy_linear_rule(&conn).unwrap();
    // A project literally called "none" stays a name.
    assert_eq!(
        yaml_serde::to_string(&rule).unwrap(),
        "name: Linear filters\nmatch:\n  project:\n    any:\n    - none\n  label: shelbi\n  assignee: me\n"
    );
}

#[test]
fn legacy_filters_beside_rules_narrow_every_include_rule() {
    let mut conn: LinearConnection = yaml_serde::from_str(
        "team: ENG\nlabel: shelbi\nrules:\n  - name: Mine\n    match: { assignee: me }\n  - name: Private\n    exclude: true\n    match: { label: private }\n",
    )
    .unwrap();
    let rules = conn.effective_rules();
    assert_eq!(rules.len(), 2);
    let res = resolve_all(&rules);
    let mine = IssueFacts { assignees: vec![me()], ..IssueFacts::default() };
    let mine_labelled = IssueFacts { assignees: vec![me()], labels: vec![r("shelbi")], ..IssueFacts::default() };
    assert!(!evaluate(&rules, &mine, &res).on_board);
    assert!(evaluate(&rules, &mine_labelled, &res).on_board);
    // With no enabled include rule, the filter is still a narrowing.
    conn.rules[0].enabled = false;
    let rules = conn.effective_rules();
    assert_eq!(rules.last().unwrap().name, LEGACY_LINEAR_RULE_NAME);
    assert!(!evaluate(&rules, &mine, &res).on_board);
    assert!(evaluate(&rules, &mine_labelled, &res).on_board);
}

#[test]
fn migrating_legacy_filters_keeps_the_effective_rules() {
    let shapes = [
        "team: ENG\nlabel: shelbi\n",
        "team: ENG\nproject: none\nlabel: shelbi\nassignee: ME\n",
        "team: ENG\nassignee: grace@example.com\n",
        "team: ENG\nlabel: shelbi\nrules:\n  - name: Mine\n    match: { assignee: me }\n  - name: Private\n    exclude: true\n    match: { label: private }\n",
        "team: ENG\nproject: Shelbi\nrules:\n  - name: Off\n    enabled: false\n    match: { label: bug }\n",
    ];
    for yaml in shapes {
        let conn: LinearConnection = yaml_serde::from_str(yaml).unwrap();
        let migrated = conn.with_legacy_as_rules().expect(yaml);
        assert!(!migrated.has_legacy_filters(), "{yaml}");
        assert_eq!(migrated.team, conn.team);
        // Written and read back, the rules are the ones the board used.
        let back: LinearConnection =
            yaml_serde::from_str(&yaml_serde::to_string(&migrated).unwrap()).unwrap();
        assert_eq!(back.effective_rules(), conn.effective_rules(), "{yaml}");
        // Already migrated: nothing more to do.
        assert!(back.with_legacy_as_rules().is_none(), "{yaml}");
    }
    assert!(LinearConnection::for_team("ENG").with_legacy_as_rules().is_none());
}

// --- property: evaluate equals a naive interpreter -------------------------------

/// SplitMix64: a tiny deterministic generator (no proptest dependency).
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
    fn chance(&mut self, percent: u64) -> bool {
        self.next() % 100 < percent
    }
    fn pick<T: Clone>(&mut self, items: &[T]) -> T {
        items[self.below(items.len())].clone()
    }
}

const NAMES: [&str; 5] = ["a", "b", "c", "missing", "amb"];

/// A value YAML can express for `field` in a bare (`explicit = false`) or
/// explicit list.
fn gen_value(rng: &mut Rng, field: Field, explicit: bool) -> Value {
    let mut pool: Vec<Value> = match field {
        Field::Priority => {
            let mut p: Vec<Value> = Priority::ALL.iter().map(|p| Value::Priority(*p)).collect();
            p.push(Value::NoneSet);
            return rng.pick(&p);
        }
        Field::Cycle => {
            return rng.pick(&[
                Value::Cycle(CycleRef::Current),
                Value::Cycle(CycleRef::Next),
                Value::Cycle(CycleRef::Previous),
                Value::Cycle(CycleRef::Number(1)),
                Value::Cycle(CycleRef::Number(2)),
                Value::NoneSet,
                Value::AnySet,
            ])
        }
        _ => NAMES.iter().map(|n| Value::name(*n)).collect(),
    };
    if field.takes_me() {
        pool.push(Value::Me);
    }
    match (field, explicit) {
        (Field::Assignee, false) => pool.extend([Value::Unassigned, Value::Anyone]),
        (Field::Project | Field::Milestone | Field::Type, false) => pool.extend([Value::NoneSet, Value::AnySet]),
        (Field::Project | Field::Milestone | Field::Type, true) => pool.push(Value::name("none")),
        _ => {}
    }
    rng.pick(&pool)
}

fn gen_list(rng: &mut Rng, field: Field, explicit: bool) -> Vec<Value> {
    (0..rng.below(4)).map(|_| gen_value(rng, field, explicit)).collect()
}

fn gen_field(rng: &mut Rng, field: Field) -> FieldCondition {
    if rng.chance(50) {
        let n = 1 + rng.below(3);
        return FieldCondition::any_of(field, (0..n).map(|_| gen_value(rng, field, false)));
    }
    let mut fc = FieldCondition::empty(field);
    if rng.chance(50) {
        fc.any = Some(gen_list(rng, field, true));
    }
    if rng.chance(40) {
        fc.all = Some(gen_list(rng, field, true));
    }
    if rng.chance(40) {
        fc.none = Some(gen_list(rng, field, true));
    }
    if field == Field::Priority {
        if rng.chance(30) {
            fc.at_least = Some(rng.pick(&Priority::ALL));
        }
        if rng.chance(30) {
            fc.at_most = Some(rng.pick(&Priority::ALL));
        }
    }
    fc
}

fn gen_condition(rng: &mut Rng, depth: usize) -> Condition {
    if depth >= 3 || rng.chance(55) {
        let mut fields: Vec<Field> = Vec::new();
        for _ in 0..rng.below(4) {
            let f = rng.pick(&Field::ALL);
            if !fields.contains(&f) {
                fields.push(f);
            }
        }
        return Condition::Fields(fields.into_iter().map(|f| gen_field(rng, f)).collect());
    }
    let items = (0..rng.below(4)).map(|_| gen_condition(rng, depth + 1)).collect();
    if rng.chance(50) {
        Condition::All(items)
    } else {
        Condition::Any(items)
    }
}

fn gen_rules(rng: &mut Rng) -> Vec<BoardRule> {
    (0..rng.below(5))
        .map(|i| {
            let mut rule = BoardRule::include(format!("rule {i}"), gen_condition(rng, 0));
            rule.exclude = rng.chance(30);
            rule.enabled = rng.chance(80);
            if rng.chance(30) {
                rule.workflow = Some(format!("wf{i}"));
            }
            if rng.chance(30) {
                rule.agent_rules.require_review = Some(rng.chance(50));
            }
            rule
        })
        .collect()
}

const IDS: [&str; 7] = ["id-a", "id-b", "id-b2", "id-c", "id-me", "id-x", "id-none"];

fn gen_refs(rng: &mut Rng, max: usize) -> Vec<FactRef> {
    let mut out: Vec<FactRef> = Vec::new();
    for _ in 0..rng.below(max + 1) {
        let id = rng.pick(&IDS);
        if !out.iter().any(|r| r.id == id) {
            out.push(FactRef::new(id, id));
        }
    }
    out
}

fn gen_facts(rng: &mut Rng) -> IssueFacts {
    let one = |rng: &mut Rng| gen_refs(rng, 1).into_iter().next();
    IssueFacts {
        labels: gen_refs(rng, 3),
        assignees: gen_refs(rng, 2),
        author: one(rng),
        projects: gen_refs(rng, 2),
        team: one(rng),
        milestone: one(rng),
        status: one(rng),
        issue_type: one(rng),
        priority: if rng.chance(70) { Some(rng.pick(&Priority::ALL)) } else { None },
        cycle: if rng.chance(70) {
            let n = 1 + rng.below(3) as u32;
            Some(CycleFact { id: format!("cy-{n}"), number: n })
        } else {
            None
        },
        native: rng.chance(50),
        unread: Vec::new(),
    }
}

fn gen_resolution(rng: &mut Rng) -> Resolution {
    let mut res = Resolution {
        me: rng.chance(80).then(|| "id-me".to_string()),
        current_cycle: Some("cy-1".into()),
        next_cycle: Some("cy-2".into()),
        previous_cycle: None,
        ..Resolution::default()
    };
    for field in Field::ALL {
        res.insert(field, "a", ["id-a"]);
        res.insert(field, "B", ["id-b", "id-b2"]);
        res.insert(field, "c", ["id-c"]);
        res.insert(field, "none", ["id-none"]);
        res.insert_ambiguous(field, "amb", ["id-x", "id-y"]);
    }
    res
}

/// The naive interpreter: membership straight from the plan's words, with
/// the facts flattened to id sets and priorities compared by Linear's
/// numbers.
mod naive {
    use super::*;

    fn ids(field: Field, facts: &IssueFacts) -> BTreeSet<String> {
        match field {
            Field::Label => facts.labels.iter().map(|r| r.id.clone()).collect(),
            Field::Assignee => facts.assignees.iter().map(|r| r.id.clone()).collect(),
            Field::Project => facts.projects.iter().map(|r| r.id.clone()).collect(),
            Field::Author => facts.author.iter().map(|r| r.id.clone()).collect(),
            Field::Team => facts.team.iter().map(|r| r.id.clone()).collect(),
            Field::Milestone => facts.milestone.iter().map(|r| r.id.clone()).collect(),
            Field::Status => facts.status.iter().map(|r| r.id.clone()).collect(),
            Field::Type => facts.issue_type.iter().map(|r| r.id.clone()).collect(),
            Field::Priority => facts.priority.iter().map(|p| format!("p{}", p.linear_number())).collect(),
            Field::Cycle => facts.cycle.iter().map(|c| c.id.clone()).collect(),
        }
    }

    fn value_true(field: Field, v: &Value, facts: &IssueFacts, res: &Resolution) -> bool {
        let have = ids(field, facts);
        let target: BTreeSet<String> = match v {
            Value::NoneSet | Value::Unassigned => return have.is_empty(),
            Value::AnySet | Value::Anyone => return !have.is_empty(),
            Value::Me => res.me.iter().cloned().collect(),
            Value::Priority(p) => [format!("p{}", p.linear_number())].into(),
            Value::Cycle(CycleRef::Number(n)) => {
                return facts.cycle.as_ref().is_some_and(|c| c.number == *n)
            }
            Value::Cycle(CycleRef::Current) => res.current_cycle.iter().cloned().collect(),
            Value::Cycle(CycleRef::Next) => res.next_cycle.iter().cloned().collect(),
            Value::Cycle(CycleRef::Previous) => res.previous_cycle.iter().cloned().collect(),
            Value::Name(n) => match res.names.get(&format!("{}:{}", field.key(), n.to_lowercase())) {
                Some(Lookup::Found(ids)) => ids.iter().cloned().collect(),
                _ => BTreeSet::new(),
            },
        };
        !have.is_disjoint(&target)
    }

    fn field_true(fc: &FieldCondition, facts: &IssueFacts, res: &Resolution) -> bool {
        let t = |v: &Value| value_true(fc.field, v, facts, res);
        let n = facts.priority.map(|p| p.linear_number());
        fc.any.as_ref().is_none_or(|vs| vs.iter().any(t))
            && fc.all.as_ref().is_none_or(|vs| vs.iter().all(t))
            && fc.none.as_ref().is_none_or(|vs| !vs.iter().any(t))
            && fc.at_least.is_none_or(|p| n.is_some_and(|n| n <= p.linear_number()))
            && fc.at_most.is_none_or(|p| n.is_some_and(|n| n >= p.linear_number()))
    }

    pub fn cond_true(c: &Condition, facts: &IssueFacts, res: &Resolution) -> bool {
        match c {
            Condition::All(items) => items.iter().all(|i| cond_true(i, facts, res)),
            Condition::Any(items) => items.iter().any(|i| cond_true(i, facts, res)),
            Condition::Fields(fs) => fs.iter().all(|fc| field_true(fc, facts, res)),
        }
    }

    fn resolves(rule: &BoardRule, res: &Resolution) -> bool {
        rule.matcher.field_conditions().iter().all(|fc| {
            fc.values().all(|v| match v {
                Value::Me => res.me.is_some(),
                Value::Name(n) => matches!(
                    res.names.get(&format!("{}:{}", fc.field.key(), n.to_lowercase())),
                    Some(Lookup::Found(_))
                ),
                _ => true,
            })
        })
    }

    /// `(on_board, included_by, excluded_by)`.
    pub fn membership(rules: &[BoardRule], facts: &IssueFacts, res: &Resolution) -> (bool, Vec<String>, Vec<String>) {
        let includes: Vec<&BoardRule> = rules.iter().filter(|r| r.enabled && !r.exclude).collect();
        let included: Vec<String> =
            includes.iter().filter(|r| cond_true(&r.matcher, facts, res)).map(|r| r.name.clone()).collect();
        let excluded: Vec<String> = rules
            .iter()
            .filter(|r| r.enabled && r.exclude && resolves(r, res) && cond_true(&r.matcher, facts, res))
            .map(|r| r.name.clone())
            .collect();
        let on = (includes.is_empty() || !included.is_empty()) && excluded.is_empty();
        (on, included, excluded)
    }
}

#[test]
fn evaluate_equals_a_naive_interpreter() {
    let mut rng = Rng(0x05EE_D0FB_0A2D);
    let mut on = 0;
    for case in 0..4000 {
        let rules = gen_rules(&mut rng);
        let res = gen_resolution(&mut rng);
        for _ in 0..8 {
            let facts = gen_facts(&mut rng);
            let m = evaluate(&rules, &facts, &res);
            let (want_on, want_in, want_out) = naive::membership(&rules, &facts, &res);
            assert_eq!(
                (m.on_board, &m.included_by, &m.excluded_by),
                (want_on, &want_in, &want_out),
                "case {case}: {rules:#?}\n{facts:#?}"
            );
            let t = explain(&rules, &facts, &res);
            assert_eq!(t.on_board, m.on_board, "explain disagrees, case {case}");
            assert_eq!(t.attrs, m.attrs, "explain attrs disagree, case {case}");
            on += m.on_board as usize;
        }
    }
    // Both outcomes are well exercised.
    assert!(on > 3000 && on < 29000, "on_board {on} of 32000");
}

#[test]
fn every_generated_rule_round_trips_through_yaml() {
    let mut rng = Rng(42);
    for case in 0..3000 {
        for rule in gen_rules(&mut rng) {
            let text = yaml_serde::to_string(&rule).unwrap_or_else(|e| panic!("case {case}: {e}\n{rule:#?}"));
            let back: BoardRule = yaml_serde::from_str(&text).unwrap_or_else(|e| panic!("case {case}: {e}\n{text}"));
            assert_eq!(back, rule, "case {case}:\n{text}");
            // Writing is idempotent: the shortest form writes itself.
            assert_eq!(yaml_serde::to_string(&back).unwrap(), text);
        }
    }
}

// --- creation (§3.2, U7) ---------------------------------------------------------

fn creation_of(example: &str, name: &str) -> (Creation, IssueTrackerBackend) {
    let cfg = tracker(example);
    let rules = cfg.rules();
    let rule = rules.iter().find(|r| r.name == name).unwrap();
    (derive_creation(rule, &resolve_all(rules), cfg.backend), cfg.backend)
}

fn need(field: Field, value: Value) -> Need {
    Need { field, value }
}

fn option(set: Vec<Need>) -> Creation {
    Creation { set, ..Creation::default() }
}

#[test]
fn creation_reports_what_each_example_rule_needs() {
    // My work: assigned to me, project Shelbi or Desktop (still open), not wontfix.
    let (c, _) = creation_of(MY_WORK, "My work");
    assert!(c.is_creatable());
    assert_eq!(c.set, vec![need(Field::Assignee, Value::Me)]);
    assert_eq!(c.avoid, vec![need(Field::Label, Value::name("wontfix"))]);
    assert_eq!(
        c.choices,
        vec![Choice {
            options: vec![
                option(vec![need(Field::Project, Value::name("Shelbi"))]),
                option(vec![need(Field::Project, Value::name("Desktop"))]),
            ]
        }]
    );
    assert_eq!(c.summary(), "assigned to you · project Shelbi or project Desktop · not label wontfix");

    let (c, _) = creation_of(USERS_RULES, "Triage");
    assert_eq!(c.set, vec![need(Field::Assignee, Value::Unassigned), need(Field::Label, Value::name("needs-triage"))]);
    assert!(c.choices.is_empty() && c.is_creatable());

    let (c, _) = creation_of(USERS_RULES, "Bugs from support");
    assert_eq!(c.set, vec![need(Field::Label, Value::name("bug")), need(Field::Label, Value::name("from-support"))]);

    let (c, _) = creation_of(USERS_RULES, "Private");
    assert_eq!(c.blockers, vec![Blocker::Exclude]);
    let (c, _) = creation_of(USERS_RULES, "Q1 experiment");
    assert_eq!(c.blockers, vec![Blocker::Disabled]);

    // Shelbi work: labelled shelbi, or assigned to me: an open choice.
    let (c, _) = creation_of(SHELBI_WORK, "Shelbi work");
    assert_eq!(
        c.choices,
        vec![Choice {
            options: vec![
                option(vec![need(Field::Label, Value::name("shelbi"))]),
                option(vec![need(Field::Assignee, Value::Me)]),
            ]
        }]
    );
    assert!(c.set.is_empty());
    let (c, _) = creation_of(TWO_RULES, "Mine");
    assert_eq!(c.set, vec![need(Field::Assignee, Value::Me)]);

    // Shelbi pickups: project Shelbi, and mine or an unassigned good first issue.
    let (c, _) = creation_of(SHELBI_PICKUPS, "Shelbi pickups");
    assert_eq!(c.set, vec![need(Field::Project, Value::name("Shelbi"))]);
    assert_eq!(
        c.choices,
        vec![Choice {
            options: vec![
                option(vec![need(Field::Assignee, Value::Me)]),
                option(vec![
                    need(Field::Assignee, Value::Unassigned),
                    need(Field::Label, Value::name("good-first-issue")),
                ]),
            ]
        }]
    );

    // An exclude-only list: anything goes.
    let cfg = tracker(EXCEPT_PRIVATE);
    assert_eq!(creation_rule(cfg.rules(), &resolve_all(cfg.rules()), cfg.backend), CreationRule::Unconstrained);

    // This cycle: the current cycle, urgent or high, not Triage.
    let (c, _) = creation_of(THIS_CYCLE, "This cycle");
    assert_eq!(c.set, vec![need(Field::Cycle, Value::Cycle(CycleRef::Current))]);
    assert_eq!(c.avoid, vec![need(Field::Status, Value::name("Triage"))]);
    assert_eq!(
        c.choices,
        vec![Choice {
            options: vec![
                option(vec![need(Field::Priority, Value::Priority(Priority::Urgent))]),
                option(vec![need(Field::Priority, Value::Priority(Priority::High))]),
            ]
        }]
    );
    assert!(c.constrains(Field::Priority) && !c.constrains(Field::Assignee));
}

#[test]
fn the_default_creation_rule_skips_rules_no_creator_can_satisfy() {
    let rules = rules_of(
        "
- name: Private
  exclude: true
  match: { label: private }
- name: From Sam
  match: { author: sam }
- name: Mine
  match: { assignee: me }
",
    );
    let res = resolve_all(&rules);
    match creation_rule(&rules, &res, IssueTrackerBackend::Github) {
        CreationRule::Rule(rule, c) => {
            assert_eq!(rule.name, "Mine");
            assert_eq!(c.set, vec![need(Field::Assignee, Value::Me)]);
        }
        other => panic!("{other:?}"),
    }
    let sam = derive_creation(&rules[1], &res, IssueTrackerBackend::Github);
    assert_eq!(sam.blockers, vec![Blocker::AuthorNotMe { value: Value::name("sam") }]);
    assert_eq!(sam.blockers[0].describe(), "it needs author `sam`");

    // Only "From Sam" left: blocked, naming the rule and why.
    let blocked = &rules[..2];
    match creation_rule(blocked, &res, IssueTrackerBackend::Github) {
        CreationRule::Blocked(list) => {
            assert_eq!(list, vec![("From Sam".to_string(), vec![Blocker::AuthorNotMe { value: Value::name("sam") }])]);
        }
        other => panic!("{other:?}"),
    }
    // An author that is me is fine.
    let mut me_res = res.clone();
    me_res.insert(Field::Author, "sam", ["id-me"]);
    assert!(derive_creation(&rules[1], &me_res, IssueTrackerBackend::Github).is_trivial());
}

#[test]
fn creation_finds_contradictions_and_prunes_options_that_clash() {
    let res_for = |rules: &[BoardRule]| resolve_all(rules);
    let derive = |yaml: &str, backend| {
        let rules = rules_of(yaml);
        derive_creation(&rules[0], &res_for(&rules), backend)
    };
    let c = derive("- name: x\n  match: { label: { all: [x], none: [x] } }", IssueTrackerBackend::Github);
    assert!(matches!(c.blockers[..], [Blocker::Contradiction { field: Some(Field::Label), .. }]));
    // Two assignees: fine on GitHub, a contradiction on Linear.
    let two = "- name: x\n  match: { assignee: { all: [me, sam] } }";
    assert!(derive(two, IssueTrackerBackend::Github).is_creatable());
    assert!(!derive(two, IssueTrackerBackend::Linear).is_creatable());
    // Unassigned rules out the "mine" branch, so the label is required.
    let c = derive(
        "- name: x\n  match:\n    all:\n      - assignee: unassigned\n      - any:\n          - assignee: me\n          - label: x\n",
        IssueTrackerBackend::Linear,
    );
    assert!(c.is_creatable(), "{c:?}");
    assert_eq!(c.set, vec![need(Field::Assignee, Value::Unassigned), need(Field::Label, Value::name("x"))]);
    assert!(c.choices.is_empty());
    // A branch that needs nothing satisfies the group.
    let c = derive("- name: x\n  match:\n    any:\n      - {}\n      - label: x\n", IssueTrackerBackend::Github);
    assert!(c.is_trivial());
    // A name that doesn't resolve can't be set.
    let rules = rules_of("- name: x\n  match: { label: [gone, kept] }");
    let mut res = resolve_all(&rules);
    res.names.remove("label:gone");
    let c = derive_creation(&rules[0], &res, IssueTrackerBackend::Github);
    assert_eq!(c.set, vec![need(Field::Label, Value::name("kept"))]);
    res.names.remove("label:kept");
    let c = derive_creation(&rules[0], &res, IssueTrackerBackend::Github);
    assert_eq!(c.blockers.len(), 2);
    assert!(matches!(c.blockers[0], Blocker::Broken { .. }));
    // `any: []` and an empty priority range match nothing.
    assert!(!derive("- name: x\n  match: { label: { any: [] } }", IssueTrackerBackend::Github).is_creatable());
    assert!(!derive(
        "- name: x\n  match: { priority: { at_least: urgent, at_most: low } }",
        IssueTrackerBackend::Linear
    )
    .is_creatable());
    // `milestone: any` leaves the pick open.
    let c = derive("- name: x\n  match: { milestone: any }", IssueTrackerBackend::Github);
    assert_eq!(c.open, vec![Field::Milestone]);
}

#[test]
fn a_team_outside_the_projects_scope_is_not_creatable() {
    let rules = rules_of("- name: Platform\n  match: { team: PLAT }");
    let mut res = resolve_all(&rules);
    res.scope_team = Some("id-eng".into());
    let c = derive_creation(&rules[0], &res, IssueTrackerBackend::Linear);
    assert_eq!(c.blockers, vec![Blocker::TeamOutOfScope { name: "PLAT".into() }]);
    let diags = check_references(&rules, &res, IssueTrackerBackend::Linear);
    assert_eq!(codes(&diags), vec!["rules.team-out-of-scope", "rules.not-creatable"]);
}

// --- lint ----------------------------------------------------------------------------

#[test]
fn offline_lint_codes() {
    let lint = |backend, yaml: &str| validate_rules(&rules_of(yaml), &RulesContext::new(backend));
    let gh = IssueTrackerBackend::Github;
    let li = IssueTrackerBackend::Linear;

    assert_eq!(codes(&lint(gh, "- match: { label: a }")), vec!["rules.name-missing"]);
    assert_eq!(
        codes(&lint(gh, "- name: Mine\n  match: { label: a }\n- name: MINE\n  match: { label: b }")),
        vec!["rules.name-duplicate"]
    );
    assert_eq!(
        codes(&lint(gh, "- name: x\n  match: { priority: high, cycle: current, team: ENG, label: a }")),
        vec!["rules.field-unsupported"; 3]
    );
    let typed = lint(li, "- name: x\n  match: { type: Bug }");
    assert_eq!(codes(&typed), vec!["rules.field-unsupported"]);
    assert!(typed[0].message.contains("Linear issues don't have (use a label)"), "{}", typed[0].message);
    assert_eq!(
        codes(&lint(gh, "- name: x\n  match: { all: [ { any: [ { all: [ { any: [ { all: [ { label: a } ] } ] } ] } ] } ] }")),
        vec!["rules.too-deep"]
    );
    assert!(lint(gh, "- name: x\n  match: { all: [ { any: [ { all: [ { any: [ { label: a } ] } ] } ] } ] }").is_empty());
    assert_eq!(
        codes(&lint(gh, "- name: x\n  match: { all: [] }")),
        vec!["rules.empty-group", "rules.matches-everything"]
    );
    assert_eq!(codes(&lint(gh, "- name: x\n  match: { any: [] }")), vec!["rules.empty-group"]);
    assert_eq!(codes(&lint(gh, "- name: x")), vec!["rules.matches-everything"]);
    assert_eq!(codes(&lint(gh, "- name: x\n  exclude: true")), vec!["rules.exclude-everything"]);
    assert!(lint(gh, "- name: x\n  enabled: false").is_empty());
    let unreachable = lint(
        gh,
        "- name: Private work\n  match: { label: private, assignee: me }\n- name: Private\n  exclude: true\n  match: { label: Private }",
    );
    assert_eq!(codes(&unreachable), vec!["rules.unreachable"]);
    assert_eq!(unreachable[0].rule.as_deref(), Some("Private work"));
    assert_eq!(unreachable[0].level, DiagnosticLevel::Warning);

    let workflows = ["task".to_string()];
    let terminal = ["Done".to_string(), "Canceled".to_string()];
    let ctx = RulesContext { backend: li, workflows: Some(&workflows), terminal_statuses: Some(&terminal) };
    let diags = validate_rules(
        &rules_of(
            "
- name: Finished
  match: { status: [done, Canceled] }
- name: Moving
  match: { status: [Done, In Progress] }
- name: Not finished
  match: { status: { none: [Done] } }
- name: Bugs
  match: { label: bug }
  workflow: bugfix
",
        ),
        &ctx,
    );
    assert_eq!(codes(&diags), vec!["rules.terminal-status", "rules.workflow-unknown"]);
    assert_eq!(diags[0].rule.as_deref(), Some("Finished"));
    assert_eq!(diags[1].rule.as_deref(), Some("Bugs"));
}

#[test]
fn legacy_lint_codes() {
    let legacy = tracker("backend: linear\nlinear:\n  team: ENG\n  label: shelbi\n");
    let diags = legacy.rule_diagnostics(None, None);
    assert_eq!(codes(&diags), vec!["rules.legacy-filters"]);
    assert_eq!(diags[0].level, DiagnosticLevel::Hint);
    assert!(diags[0].message.contains("`linear.label: shelbi`"));
    let both = tracker(
        "backend: linear\nlinear:\n  team: ENG\n  assignee: me\n  rules:\n    - name: Bugs\n      match: { label: bug }\n",
    );
    let diags = both.rule_diagnostics(None, None);
    assert_eq!(codes(&diags), vec!["rules.legacy-and-rules"]);
    assert_eq!(diags[0].level, DiagnosticLevel::Hint, "nothing to do about it");
    assert!(diags[0].message.contains("narrows every include rule"), "{}", diags[0].message);
    assert!(tracker("backend: linear\nlinear:\n  team: ENG\n").rule_diagnostics(None, None).is_empty());
}

#[test]
fn reference_lint_codes() {
    let rules = tracker(USERS_RULES).rules().to_vec();
    let mut res = resolve_all(&rules);
    assert!(check_references(&rules, &res, IssueTrackerBackend::Linear).is_empty());
    res.names.remove("label:private");
    res.insert_ambiguous(Field::Project, "desktop", ["p1", "p2"]);
    let diags = check_references(&rules, &res, IssueTrackerBackend::Linear);
    assert_eq!(codes(&diags), vec!["rules.reference-ambiguous", "rules.reference-unknown"]);
    assert_eq!(diags[0].rule.as_deref(), Some("My work"));
    assert!(diags[1].message.contains("ignored until it's fixed"), "{}", diags[1].message);
    res.me = None;
    let diags = check_references(&rules, &res, IssueTrackerBackend::Linear);
    assert!(diags.iter().any(|d| d.message.contains("connected account isn't known")));
}

#[test]
fn field_support_follows_the_plan_table() {
    use IssueTrackerBackend::*;
    let names = |b| Field::supported_fields(b).iter().map(|f| f.key()).collect::<Vec<_>>();
    assert_eq!(names(Github), vec!["label", "assignee", "author", "project", "milestone", "status", "type"]);
    assert_eq!(
        names(Linear),
        vec!["label", "assignee", "author", "project", "team", "milestone", "status", "priority", "cycle"]
    );
    assert!(names(FileSystem).is_empty());
}

#[test]
fn rule_names_lists_each_reference_once() {
    let rules = tracker(USERS_RULES).rules().to_vec();
    let names = rule_names(&rules);
    assert!(names.contains(&(Field::Label, "wontfix".into())));
    assert!(names.contains(&(Field::Label, "experiment".into())), "disabled rules are resolved too");
    assert_eq!(names.iter().filter(|(f, _)| *f == Field::Project).count(), 2);
    assert!(rules_use_me(&rules));
}
