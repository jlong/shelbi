//! `shelbi issue why`'s wording (plan §5): every outcome, in text and JSON.

use super::*;

fn rules_of(s: &str) -> Vec<BoardRule> {
    yaml_serde::from_str(s).unwrap_or_else(|e| panic!("parse failed: {e}\n{s}"))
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

/// The user's rules from the plan, plus an exclusion and a rule turned off.
const RULES: &str = "
- name: My work
  match:
    assignee: me
    project: [Shelbi, Desktop]
    label: { none: [wontfix] }
- name: Triage
  match: { assignee: unassigned, label: needs-triage }
  workflow: review
- name: Bugs from support
  match: { label: { all: [bug, from-support] } }
- name: Private
  exclude: true
  match: { label: private }
- name: Q1 experiment
  enabled: false
  match: { label: experiment }
";

fn why_for(facts: &IssueFacts, held: Option<HeldBy>) -> IssueWhy {
    let rules = rules_of(RULES);
    let res = resolve_all(&rules);
    let mut why = IssueWhy::evaluated("ENG-482", explain(&rules, facts, &res), held);
    why.tracker_ref = Some("ENG-482".into());
    why.title = Some("Tracker per workflow".into());
    why
}

/// The answer's serialized tree (the shape `--format json` prints; this
/// crate has no JSON dependency, and the serde tree is the same).
fn json(why: &IssueWhy) -> yaml_serde::Value {
    yaml_serde::to_value(why).unwrap()
}

/// A flow-style literal of the expected tree.
fn y(s: &str) -> yaml_serde::Value {
    yaml_serde::from_str(s).unwrap()
}

fn mine() -> IssueFacts {
    IssueFacts { assignees: vec![me()], projects: vec![r("Shelbi")], labels: vec![r("bug")], ..IssueFacts::default() }
}

#[test]
fn matched_names_the_rules_and_traces_each_condition() {
    let why = why_for(&mine(), None);
    assert_eq!(why.outcome, WhyOutcome::Matched { rules: vec!["My work".into()] });
    assert!(why.on_board);
    let text = why.text();
    let lines: Vec<&str> = text.lines().collect();
    assert!(lines[0].starts_with("ENG-482  Tracker per workflow"), "{text}");
    assert!(lines[0].ends_with("on the board"), "{text}");
    assert_eq!(lines[1], "  on the board through My work");
    assert!(text.contains("✓ My work") && text.contains("assignee is me") && text.contains("✓ (John Long)"), "{text}");
    assert!(text.contains("project is any of Shelbi, Desktop") && text.contains("✓ (Shelbi)"), "{text}");
    assert!(text.contains("label has none of wontfix") && text.contains("✓ (bug)"), "{text}");
    assert!(text.contains("✗ Triage") && text.contains("assignee is unassigned") && text.contains("✗ (John Long)"), "{text}");
    assert!(text.contains("label has all of bug, from-support") && text.contains("✗ (missing from-support)"), "{text}");
    assert!(text.contains("· Private  exclude") && text.contains("label has private"), "{text}");
    assert!(text.contains("○ Q1 experiment") && text.contains("off"), "{text}");
    assert_eq!(why.outcome.pane_line(), "On the board through My work");

    let j = json(&why);
    assert_eq!(j["outcome"], y("{ kind: matched, rules: [My work] }"));
    assert_eq!(j["reason"], "on the board through My work");
    assert_eq!(j["on_board"], true);
    assert_eq!(j["tracker_ref"], "ENG-482");
    assert_eq!(j["trace"]["rules"][0]["name"], "My work");
    assert_eq!(j["trace"]["rules"][0]["outcome"], "matched");
    assert_eq!(j["trace"]["rules"][4]["outcome"], "off");
}

#[test]
fn several_matching_rules_are_listed_in_order_with_the_attributes_they_give() {
    let facts = IssueFacts { labels: vec![r("needs-triage"), r("bug"), r("from-support")], native: true, ..IssueFacts::default() };
    let why = why_for(&facts, None);
    assert_eq!(why.reason, "on the board through Triage, Bugs from support");
    assert!(why.text().contains("  Workflow: review (from Triage)\n"), "{}", why.text());
    assert_eq!(json(&why)["trace"]["attrs"]["workflow"]["value"], "review");
}

#[test]
fn excluded_names_the_rule_that_hides_it() {
    let facts = IssueFacts { labels: vec![r("private")], ..mine() };
    let why = why_for(&facts, None);
    assert_eq!(why.outcome, WhyOutcome::Excluded { rules: vec!["Private".into()] });
    assert!(!why.on_board);
    let text = why.text();
    assert!(text.lines().next().unwrap().ends_with("not on the board"), "{text}");
    assert!(text.contains("  not on the board: hidden by Private\n"), "{text}");
    assert!(text.contains("✓ Private  exclude") && text.contains("✓ (private) → hides it"), "{text}");
    assert_eq!(why.outcome.pane_line(), "Not on the board: hidden by Private");
    let j = json(&why);
    assert_eq!(j["outcome"], y("{ kind: excluded, rules: [Private] }"));
    assert_eq!(j["reason"], "not on the board: hidden by Private");
    assert_eq!(j["on_board"], false);
}

#[test]
fn not_matched_says_no_rule_matches() {
    let facts = IssueFacts { assignees: vec![r("sam")], ..IssueFacts::default() };
    let why = why_for(&facts, None);
    assert_eq!(why.outcome, WhyOutcome::NotMatched);
    assert!(why.text().contains("  not on the board: no board rule matches it\n"));
    assert_eq!(json(&why)["outcome"], y("{ kind: not_matched }"));
    assert_eq!(json(&why)["reason"], "not on the board: no board rule matches it");
}

#[test]
fn held_says_what_keeps_it_on_the_board() {
    let facts = IssueFacts { assignees: vec![r("sam")], ..IssueFacts::default() };
    let why = why_for(&facts, Some(HeldBy::Workspace("alpha".into())));
    assert_eq!(why.outcome, WhyOutcome::Held { by: HeldBy::Workspace("alpha".into()) });
    assert!(why.on_board);
    let text = why.text();
    assert!(text.lines().next().unwrap().ends_with("held on the board"), "{text}");
    assert!(text.contains("  held: no longer matches, kept while alpha is working on it\n"), "{text}");
    assert!(text.contains("✗ My work"), "the trace still shows why it stopped matching: {text}");
    let j = json(&why);
    assert_eq!(j["outcome"], y("{ kind: held, by: { kind: workspace, name: alpha } }"));
    assert_eq!(j["reason"], "held: no longer matches, kept while alpha is working on it");

    let why = why_for(&facts, Some(HeldBy::Status("In Review".into())));
    assert_eq!(why.reason, "held: no longer matches, kept while it is In Review");
    assert_eq!(why.outcome.pane_line(), "Held: no longer matches, kept while it is In Review");
    assert_eq!(json(&why)["outcome"]["by"], y("{ kind: status, name: In Review }"));
}

#[test]
fn a_hold_on_an_issue_that_still_matches_is_just_matched() {
    let why = why_for(&mine(), Some(HeldBy::Workspace("alpha".into())));
    assert_eq!(why.outcome, WhyOutcome::Matched { rules: vec!["My work".into()] });
}

#[test]
fn out_of_scope_names_where_it_lives() {
    let why = IssueWhy::new("DES-12", WhyOutcome::OutOfScope { place: "team DES".into() });
    assert!(!why.on_board);
    let text = why.text();
    assert!(text.starts_with("DES-12"), "{text}");
    assert!(text.lines().next().unwrap().ends_with("out of scope"), "{text}");
    assert!(text.contains("  out of scope: in team DES, which this project doesn't read\n"), "{text}");
    let j = json(&why);
    assert_eq!(j["outcome"], y("{ kind: out_of_scope, place: team DES }"));
    assert_eq!(j["reason"], "out of scope: in team DES, which this project doesn't read");
    assert!(j.get("trace").is_none());
}

#[test]
fn a_local_issue_is_on_the_board_without_rules() {
    let mut why = IssueWhy::new("notes", WhyOutcome::Local);
    why.id = Some("notes".into());
    why.title = Some("Release notes".into());
    assert!(why.on_board);
    let text = why.text();
    assert!(text.starts_with("notes  Release notes"), "{text}");
    assert!(text.lines().next().unwrap().ends_with("local issue"), "{text}");
    assert!(text.contains("  a local issue: board rules don't apply\n"), "{text}");
    assert_eq!(why.outcome.pane_line(), "A local issue: board rules don't apply");
    let j = json(&why);
    assert_eq!(j["outcome"], y("{ kind: local }"));
    assert_eq!(j["reason"], "a local issue: board rules don't apply");
    assert_eq!(j["id"], "notes");
}

#[test]
fn a_pull_request_is_never_on_the_board() {
    let why = IssueWhy::new("#77", WhyOutcome::PullRequest);
    assert!(!why.on_board);
    let text = why.text();
    assert!(text.lines().next().unwrap().ends_with("pull request"), "{text}");
    assert!(text.contains("  a pull request: the board shows issues only\n"), "{text}");
    let j = json(&why);
    assert_eq!(j["outcome"], y("{ kind: pull_request }"));
    assert_eq!(j["reason"], "a pull request: the board shows issues only");
}

#[test]
fn an_unresolved_reference_says_why() {
    let why = IssueWhy::new("#99999", WhyOutcome::Unresolved { problem: "no issue #99999 in octo/shelbi".into() });
    let text = why.text();
    assert!(text.lines().next().unwrap().ends_with("unresolved"), "{text}");
    assert!(text.contains("  unresolved reference: no issue #99999 in octo/shelbi\n"), "{text}");
    let j = json(&why);
    assert_eq!(j["outcome"], y("{ kind: unresolved, problem: 'no issue #99999 in octo/shelbi' }"));
    assert_eq!(j["reason"], "unresolved reference: no issue #99999 in octo/shelbi");
    assert_eq!(j["on_board"], false);
}

#[test]
fn a_rule_with_a_broken_reference_is_shown_as_ignored_or_broken() {
    // `private` and `gone` don't resolve: the exclude rule is ignored (U10),
    // the include rule's condition matches nothing.
    let rules = rules_of(
        "
- name: Gone
  match: { label: gone }
- name: Mine
  match: { assignee: me }
- name: Private
  exclude: true
  match: { label: private }
",
    );
    let mut res = Resolution { me: Some("id-me".into()), ..Resolution::default() };
    res.insert(Field::Assignee, "me", ["id-me"]);
    let facts = IssueFacts { assignees: vec![me()], labels: vec![r("private")], ..IssueFacts::default() };
    let why = IssueWhy::evaluated("#5", explain(&rules, &facts, &res), None);
    assert_eq!(why.outcome, WhyOutcome::Matched { rules: vec!["Mine".into()] });
    let text = why.text();
    assert!(
        text.contains("! Private  exclude   ignored: it names label `private`, which doesn't exist"),
        "{text}"
    );
    assert!(text.contains("broken: it names label `gone`, which doesn't exist"), "{text}");
    let j = json(&why);
    assert_eq!(j["trace"]["rules"][2]["outcome"], "ignored");
    assert_eq!(j["trace"]["rules"][2]["broken"][0]["name"], "private");
    assert_eq!(j["trace"]["rules"][0]["broken"][0]["problem"], y("{ kind: unknown }"));
}

#[test]
fn no_rules_or_only_exclude_rules_leave_the_board_unnarrowed() {
    let why = IssueWhy::evaluated("#5", explain(&[], &IssueFacts::default(), &Resolution::default()), None);
    assert_eq!(why.outcome, WhyOutcome::Unnarrowed { exclude_rules: false });
    assert_eq!(why.reason, "on the board: there are no board rules, so every open issue is");
    assert_eq!(json(&why)["outcome"], y("{ kind: unnarrowed, exclude_rules: false }"));

    let rules = rules_of("- { name: Private, exclude: true, match: { label: private } }");
    let res = resolve_all(&rules);
    let why = IssueWhy::evaluated("#5", explain(&rules, &IssueFacts::default(), &res), None);
    assert_eq!(why.reason, "on the board: there are no include rules, and no exclude rule hides it");
}

#[test]
fn a_closed_issue_says_so() {
    let why = why_for(&mine(), None).closed();
    let text = why.text();
    assert!(text.lines().next().unwrap().ends_with("closed · on the board"), "{text}");
    assert!(text.contains("It's closed: the board shows open issues"), "{text}");
    assert_eq!(json(&why)["closed"], true);
    assert!(json(&why_for(&mine(), None)).get("closed").is_none());
}

#[test]
fn nested_groups_indent_under_a_heading() {
    let rules = rules_of(
        "
- name: Hot
  match:
    all:
      - assignee: me
      - any:
          - label: urgent
          - milestone: v1
",
    );
    let res = resolve_all(&rules);
    let facts = IssueFacts { assignees: vec![me()], milestone: Some(r("v1")), ..IssueFacts::default() };
    let rows = trace_rows(&explain(&rules, &facts, &res));
    let shape: Vec<(usize, &str, Option<bool>)> =
        rows.iter().map(|r| (r.depth, r.condition.as_str(), r.matched)).collect();
    assert_eq!(
        shape,
        vec![
            (0, "assignee is me", Some(true)),
            (0, "any of:", Some(true)),
            (1, "label has urgent", Some(false)),
            (1, "milestone is v1", Some(true)),
        ]
    );
    assert_eq!(rows[0].rule.as_ref().map(|h| h.mark), Some(RuleMark::Included));
    assert_eq!(rows[2].actual, "no labels");
}

#[test]
fn an_untraced_tracker_says_only_whether_it_is_on_the_board() {
    let why = IssueWhy::new("ENG-9", WhyOutcome::Untraced { on_board: true });
    assert!(why.on_board);
    assert_eq!(
        why.reason,
        "on the board: the tracker's own filter returns it (Shelbi can't trace this tracker's rules yet)"
    );
    assert_eq!(json(&why)["outcome"], y("{ kind: untraced, on_board: true }"));
    let why = IssueWhy::new("ENG-9", WhyOutcome::Untraced { on_board: false });
    assert!(why.text().lines().next().unwrap().ends_with("not on the board"));
    assert!(why.reason.starts_with("not on the board: the tracker's own filter doesn't return it"));
}
