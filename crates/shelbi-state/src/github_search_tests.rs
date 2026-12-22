//! Tests for the board rules' search compiler.

use super::*;
use shelbi_core::matching::{rule_names, BoardRule, Field, Resolution};

fn parse(s: &str) -> Vec<BoardRule> {
    yaml_serde::from_str(s).unwrap_or_else(|e| panic!("parse failed: {e}\n{s}"))
}

/// Resolve every name to its lowercased self (GitHub's names are ids), `me`
/// to `ada`, and project `Roadmap` to `owner/7`.
fn res(rules: &[BoardRule]) -> Resolution {
    let mut res = Resolution { me: Some("ada".into()), ..Resolution::default() };
    for (field, name) in rule_names(rules) {
        if field == Field::Project {
            if name == "Roadmap" {
                res.insert(field, &name, ["owner/7"]);
            }
            continue;
        }
        res.insert(field, &name, [name.to_lowercase()]);
    }
    res
}

fn one(yaml: &str) -> String {
    let rules = parse(yaml);
    match plan("owner/repo", &rules, &res(&rules)) {
        Ok(SearchPlan::One(s)) => s.query,
        other => panic!("expected one search, got {other:?}"),
    }
}

fn refused(yaml: &str) -> NoPushdown {
    let rules = parse(yaml);
    plan("owner/repo", &rules, &res(&rules)).expect_err("no pushdown")
}

#[test]
fn the_users_rules_compile_to_one_search() {
    let q = one(
        "
- name: My work
  match:
    assignee: me
    label: { none: [wontfix] }
- name: Triage
  match:
    assignee: unassigned
    label: needs-triage
- name: Bugs from support
  match:
    label: { all: [bug, from-support] }
- name: Private
  exclude: true
  match:
    label: private
- name: Parked
  enabled: false
  match: { label: experiment }
",
    );
    assert_eq!(
        q,
        "repo:owner/repo is:issue is:open \
         ((assignee:@me -label:wontfix) OR (no:assignee label:needs-triage) OR (label:bug label:from-support)) \
         -label:private sort:updated-desc"
    );
}

#[test]
fn lists_or_names_quote_and_projects_search_by_owner_and_number() {
    let q = one(
        "
- name: Mine
  match:
    label: [bug, needs triage]
    project: Roadmap
    milestone: none
    type: Bug
    author: { none: [sam] }
",
    );
    assert_eq!(
        q,
        "repo:owner/repo is:issue is:open (label:bug OR label:\"needs triage\") project:owner/7 \
         no:milestone type:Bug -author:sam sort:updated-desc"
    );
}

#[test]
fn a_nested_group_parenthesizes_each_level() {
    let q = one(
        "
- name: Shelbi pickups
  match:
    all:
      - label: shelbi
      - any:
          - assignee: me
          - all:
              - assignee: unassigned
              - label: good-first-issue
",
    );
    assert_eq!(
        q,
        "repo:owner/repo is:issue is:open label:shelbi \
         (assignee:@me OR (no:assignee label:good-first-issue)) sort:updated-desc"
    );
}

#[test]
fn an_unsearchable_condition_widens_and_keeps_the_rest() {
    // Status can't be searched: the rule still narrows by its label, and the
    // client-side evaluator applies the status.
    let q = one("- name: Bugs\n  match: { label: bug, status: in-progress }\n");
    assert_eq!(q, "repo:owner/repo is:issue is:open label:bug sort:updated-desc");
}

#[test]
fn an_include_rule_that_narrows_nothing_keeps_the_scan() {
    let why = refused("- name: Active\n  match: { status: in-progress }\n- name: Bugs\n  match: { label: bug }\n");
    assert_eq!(why, NoPushdown::Unsearchable("Active".into()));
    // An unresolved project can't be pinned to a search term either.
    let why = refused("- name: Elsewhere\n  match: { project: Unknown }\n");
    assert_eq!(why, NoPushdown::Unsearchable("Elsewhere".into()));
    // No include rules at all: everything is on the board.
    let why = refused("- name: Private\n  exclude: true\n  match: { label: private }\n");
    assert_eq!(why, NoPushdown::NoIncludeRules);
    assert!(why.describe().contains("no include rules"));
}

#[test]
fn only_exclude_rules_that_negate_into_plain_terms_are_pushed_down() {
    let q = one(
        "
- name: Bugs
  match: { label: bug }
- name: Hidden
  exclude: true
  match: { label: [private, secret] }
- name: Not mine
  exclude: true
  match: { label: { none: [keep] } }
- name: Wontfix by sam
  exclude: true
  match: { label: wontfix, author: sam }
- name: Unassigned
  exclude: true
  match: { assignee: unassigned }
- name: Stale status
  exclude: true
  match: { status: blocked }
",
    );
    // `-(a b)`, `-no:assignee` and a status are left to the client.
    assert_eq!(
        q,
        "repo:owner/repo is:issue is:open label:bug -label:private -label:secret label:keep sort:updated-desc"
    );
}

#[test]
fn a_broken_exclude_rule_is_not_pushed_down() {
    let rules = parse(
        "- name: Bugs\n  match: { label: bug }\n- name: Archived\n  exclude: true\n  match: { label: archived-2019 }\n",
    );
    let mut res = res(&rules);
    // The name check found `archived-2019` missing: unresolved, so the rule is
    // ignored (U10) and must not hide anything through search either.
    res = Resolution { me: res.me.clone(), ..Resolution::default() }.tap_insert(Field::Label, "bug");
    let Ok(SearchPlan::One(s)) = plan("owner/repo", &rules, &res) else { panic!("one search") };
    assert_eq!(s.query, "repo:owner/repo is:issue is:open label:bug sort:updated-desc");
}

trait TapInsert {
    fn tap_insert(self, field: Field, name: &str) -> Self;
}

impl TapInsert for Resolution {
    fn tap_insert(mut self, field: Field, name: &str) -> Self {
        self.insert(field, name, [name.to_lowercase()]);
        self
    }
}

/// Six levels of parentheses once combined: past GitHub's documented five,
/// so the plan splits into one search per include rule.
const DEEP: &str = "
- name: Deep
  match:
    all:
      - label: a
      - any:
          - label: d
          - all:
              - label: [e, f]
              - any:
                  - label: g
                  - { label: [h, i], assignee: me }
- name: Shallow
  match: { label: [x, y] }
- name: Private
  exclude: true
  match: { label: private }
";

#[test]
fn a_rule_list_past_five_levels_splits_into_one_search_per_rule() {
    let rules = parse(DEEP);
    let plan = plan("owner/repo", &rules, &res(&rules)).unwrap();
    let SearchPlan::Split(searches) = &plan else { panic!("expected a split, got {plan:?}") };
    assert_eq!(searches.len(), 2);
    assert_eq!(searches[0].rule.as_deref(), Some("Deep"));
    assert_eq!(searches[1].rule.as_deref(), Some("Shallow"));
    assert_eq!(
        searches[1].query,
        "repo:owner/repo is:issue is:open (label:x OR label:y) -label:private sort:updated-desc"
    );
    for s in searches {
        let depth = s.query.chars().fold((0usize, 0usize), |(cur, max), c| match c {
            '(' => (cur + 1, max.max(cur + 1)),
            ')' => (cur - 1, max),
            _ => (cur, max),
        });
        assert!(depth.1 <= MAX_NESTING, "{} nests {} deep", s.query, depth.1);
        assert!(s.query.contains("-label:private"), "every split search carries the exclusions");
    }
    assert_eq!(plan.queries().len(), 2);
}

#[test]
fn a_query_past_the_length_limit_splits() {
    let labels: Vec<String> = (0..60).map(|i| format!("some-long-label-{i:03}")).collect();
    let yaml = format!(
        "- name: Many\n  match: {{ label: [{}] }}\n- name: Few\n  match: {{ label: bug }}\n",
        labels[..30].join(", ")
    );
    let rules = parse(&yaml);
    let p = plan("owner/repo", &rules, &res(&rules)).unwrap();
    assert!(matches!(p, SearchPlan::One(_)), "30 labels fit: {p:?}");
    let yaml = format!(
        "- name: Many\n  match: {{ label: [{}] }}\n- name: More\n  match: {{ label: [{}] }}\n",
        labels[..30].join(", "),
        labels[30..].join(", ")
    );
    let rules = parse(&yaml);
    let p = plan("owner/repo", &rules, &res(&rules)).unwrap();
    assert!(matches!(&p, SearchPlan::Split(s) if s.len() == 2), "{p:?}");
    let yaml = format!("- name: Huge\n  match: {{ label: [{}] }}\n", labels.join(", "));
    assert_eq!(refused(&yaml), NoPushdown::TooComplex("Huge".into()));
}

#[test]
fn thousands_separates_groups_of_three() {
    assert_eq!(thousands(7), "7");
    assert_eq!(thousands(1_000), "1,000");
    assert_eq!(thousands(1_340), "1,340");
    assert_eq!(thousands(1_234_567), "1,234,567");
}

#[test]
fn the_cap_banner_names_the_rules_or_the_split_rule_and_leads_the_rules_notice() {
    use crate::board_rules::{CappedSearch, RuleNotice, Strategy, StrategyRead};
    let one = StrategyRead {
        strategy: Strategy::Search,
        open_count: Some(1_500),
        searches: 1,
        capped: vec![CappedSearch { rule: None, matches: 1_340 }],
    };
    assert_eq!(
        one.cap_notice().as_deref(),
        Some("Your rules match 1,340 issues; Shelbi shows the 1,000 most recently updated. Narrow the rules.")
    );
    let split = StrategyRead {
        searches: 2,
        capped: vec![
            CappedSearch { rule: Some("Chores".into()), matches: 2_000 },
            CappedSearch { rule: Some("Bugs".into()), matches: 1_001 },
        ],
        ..one.clone()
    };
    assert_eq!(
        split.cap_notice().as_deref(),
        Some(
            "Rule `Chores` matches 2,000 issues; Shelbi shows its 1,000 most recently updated. Narrow the rule. \
             (1 more rule is cut the same way.)"
        )
    );
    assert_eq!(StrategyRead::default().cap_notice(), None);

    let mut idx = crate::BoardIndex::fresh(Vec::new());
    idx.read_strategy = Some(one);
    idx.rule_notices = vec![RuleNotice { rule: "Private".into(), reason: "names label `private`, which doesn't exist".into(), ignored: true }];
    let notice = idx.rules_notice().unwrap();
    assert!(notice.starts_with("Your rules match 1,340 issues"), "{notice}");
    assert!(notice.ends_with(" · Rule `Private` is ignored: it names label `private`, which doesn't exist"), "{notice}");
}
