use shelbi_core::matching::{BoardRule, Condition, Field, FieldCondition, Priority, Value};
use shelbi_core::{GithubConnection, IssueTrackerBackend, IssueTrackerConfig, LinearConnection};

use super::draft::{DraftItem, Join, Op, RowPath, RuleDraft, TooDeep};
use super::*;

fn github(rules: Vec<BoardRule>) -> IssueTrackerConfig {
    IssueTrackerConfig {
        backend: IssueTrackerBackend::Github,
        github: Some(GithubConnection { repo: "jlong/shelbi".into(), rules }),
        ..IssueTrackerConfig::default()
    }
}

fn names(rules: &[BoardRule]) -> Vec<&str> {
    rules.iter().map(|r| r.name.as_str()).collect()
}

/// A list loaded from the fixture's rules, with its counts read.
fn counted_list() -> BoardRulesList {
    let mut list = BoardRulesList::default();
    list.load(&github(fixture::rules()));
    let Some(RulesRequest::Preview { rules, rule, sample }) = list.counts_due() else { panic!("counts are due") };
    list.counted(Ok(fixture::preview(&rules, rule, sample)));
    list
}

#[test]
fn every_fixture_rule_round_trips_through_the_draft() {
    for rule in fixture::rules() {
        let draft = RuleDraft::from_rule(&rule).expect("the builder edits it");
        assert_eq!(draft.to_rule().unwrap(), rule, "{}", rule.name);
    }
}

#[test]
fn a_group_round_trips_and_a_deeper_rule_is_too_deep() {
    let nested = BoardRule::include(
        "Shelbi pickups",
        Condition::All(vec![
            Condition::field(FieldCondition::any_of(Field::Milestone, [Value::name("v1.0")])),
            Condition::Any(vec![
                Condition::field(FieldCondition::any_of(Field::Assignee, [Value::Me])),
                Condition::field(FieldCondition::any_of(Field::Label, [Value::name("good first issue")])),
            ]),
        ]),
    );
    let draft = RuleDraft::from_rule(&nested).unwrap();
    assert_eq!(draft.join, Join::All);
    assert!(matches!(&draft.items[1], DraftItem::Group(g) if g.join == Join::Any && g.conditions.len() == 2));
    assert_eq!(draft.to_rule().unwrap(), nested);

    let deep = BoardRule::include(
        "Deep",
        Condition::Any(vec![Condition::All(vec![Condition::Any(vec![Condition::field(
            FieldCondition::any_of(Field::Label, [Value::name("bug")]),
        )])])]),
    );
    assert_eq!(RuleDraft::from_rule(&deep), Err(TooDeep));
    // The builder opens it read-only and keeps its condition on save.
    let mut b = RuleBuilder::new(IssueTrackerBackend::Github, vec![deep.clone()], Some(0), deep.clone());
    assert!(b.too_deep() && b.add_condition(None).is_none());
    b.set_name("Deeper");
    assert_eq!(b.rule().unwrap().matcher, deep.matcher);
}

#[test]
fn rows_of_an_all_share_a_map_unless_their_keys_collide() {
    let mut b = RuleBuilder::new(IssueTrackerBackend::Github, Vec::new(), None, BoardRule::include("R", Condition::default()));
    let a = b.add_condition(None).unwrap();
    b.add_value(a, Value::name("bug"));
    let c = b.add_condition(None).unwrap();
    b.set_op(c, Op::NoneOf);
    b.add_value(c, Value::name("wontfix"));
    let d = b.add_condition(None).unwrap();
    b.add_value(d, Value::name("enhancement"));
    // label any [bug] + label none [wontfix] share a map; a second `any` row
    // is ANDed in a map of its own.
    let rule = b.rule().unwrap();
    let Condition::All(parts) = &rule.matcher else { panic!("{:?}", rule.matcher) };
    assert_eq!(parts.len(), 2);
    let Condition::Fields(first) = &parts[0] else { panic!() };
    assert_eq!(first.len(), 1);
    assert_eq!(first[0].any, Some(vec![Value::name("bug")]));
    assert_eq!(first[0].none, Some(vec![Value::name("wontfix")]));

    // Switched to `any`, each row is a branch.
    b.set_join(Join::Any);
    let Condition::Any(branches) = b.rule().unwrap().matcher else { panic!() };
    assert_eq!(branches.len(), 3);
}

#[test]
fn a_row_needs_a_value_and_a_rule_a_unique_name() {
    let base = fixture::rules();
    let mut b = RuleBuilder::new(IssueTrackerBackend::Github, base.clone(), None, BoardRule::include("New rule", Condition::default()));
    let row = b.add_condition(None).unwrap();
    assert_eq!(b.save().unwrap_err(), "Pick a value for Label.");
    assert!(b.preview_due().is_none(), "an incomplete draft isn't previewed");
    b.add_value(row, Value::name("bug"));
    b.set_name("my WORK");
    assert_eq!(b.save().unwrap_err(), "There is already a rule named my WORK.");
    b.set_name("Bugs");
    let Ok(RulesRequest::Save { rules, touched }) = b.save() else { panic!() };
    assert_eq!(touched.as_deref(), Some("Bugs"));
    assert_eq!(rules.len(), base.len() + 1);
    assert_eq!(rules.last().unwrap().name, "Bugs");
    assert!(b.saving());
    assert!(!b.saved(&Err("No label `bug`".into())));
    assert_eq!(b.error(), Some("No label `bug`"));
}

#[test]
fn changing_a_field_keeps_an_operator_it_has_and_drops_the_values() {
    let mut b = RuleBuilder::new(IssueTrackerBackend::Linear, Vec::new(), None, BoardRule::include("R", Condition::default()));
    let row = b.add_condition(None).unwrap();
    b.set_op(row, Op::NoneOf);
    b.add_value(row, Value::name("bug"));
    b.set_field(row, Field::Priority);
    assert_eq!(b.draft().row(row).unwrap().op, Op::NoneOf);
    assert!(b.draft().row(row).unwrap().values.is_empty());
    b.set_op(row, Op::AtLeast);
    b.add_value(row, Value::Priority(Priority::Low));
    b.add_value(row, Value::Priority(Priority::High));
    assert_eq!(b.draft().row(row).unwrap().values, vec![Value::Priority(Priority::High)], "a bound holds one value");
    assert_eq!(b.rule().unwrap().matcher, Condition::field(FieldCondition::priority_at_least(Priority::High)));
    // Linear offers no Team (one team per project) and no Type.
    let fields = b.fields_offered();
    assert!(fields.contains(&Field::Cycle) && !fields.contains(&Field::Team) && !fields.contains(&Field::Type));
}

#[test]
fn github_projects_hide_until_granted() {
    let mut b = RuleBuilder::new(IssueTrackerBackend::Github, Vec::new(), None, BoardRule::include("R", Condition::default()));
    assert_eq!(b.choices_due(), Some(RulesRequest::Choices));
    assert!(b.choices_due().is_none(), "asked once");
    b.choices_answer(Ok(fixture::choices(false)));
    assert!(b.offers_grant());
    assert!(!b.fields_offered().contains(&Field::Project));
    b.reload_choices();
    assert!(b.choices_due().is_some());
    b.choices_answer(Ok(fixture::choices(true)));
    assert!(!b.offers_grant() && b.fields_offered().contains(&Field::Project));
    let labels: Vec<String> = b.value_options(Field::Assignee).into_iter().map(|o| o.label).collect();
    assert_eq!(&labels[..3], ["Me", "Unassigned", "Anyone"]);
    assert_eq!(b.value_color(Field::Label, &Value::name("BUG")).as_deref(), Some("d73a4a"));
}

#[test]
fn the_list_shows_counts_the_default_for_new_issues_and_a_broken_rule() {
    let list = counted_list();
    let rows = list.rows();
    assert_eq!(names(list.rules()), ["My work", "Triage", "Bugs from support", "Private", "Q1 experiment", "Hide spam"]);
    let my = &rows[0];
    assert!(my.creates && my.creation.as_deref() == Some("New issues get: assigned to you · not label wontfix"), "{my:?}");
    assert_eq!(my.summary, "Assignee is me and label has none of wontfix");
    // My work: #2412 #2408 #2399 #2385 #2351 match, #2385 is private.
    assert_eq!(my.count.as_deref(), Some("4"));
    assert_eq!(rows[1].attrs.as_deref(), Some("Review before an agent starts · agents may take unassigned issues"));
    assert_eq!(rows[3].count.as_deref(), Some("hides 1"));
    assert_eq!(rows[4].count.as_deref(), Some("(1)"), "a rule that is off shows what it would match");
    let spam = &rows[5];
    assert!(spam.broken.as_deref().is_some_and(|b| b.contains("spam")) && spam.ignored, "{spam:?}");
    assert!(list.total_line().unwrap().ends_with("issues on the board"));
    assert!(list.empty_line().is_none());
}

#[test]
fn list_edits_show_at_once_save_and_a_refusal_puts_them_back() {
    let mut list = counted_list();
    let Some(RulesRequest::Save { rules, touched }) = list.edit(ListEdit::Toggle(0)) else { panic!() };
    assert!(!rules[0].enabled && touched.as_deref() == Some("My work"));
    assert!(!list.rules()[0].enabled, "shown at once");
    assert!(list.edit(ListEdit::Toggle(1)).is_none(), "one save at a time");
    list.saved(Err("disk full".into()));
    assert!(list.rules()[0].enabled, "put back");
    assert_eq!(list.error(), Some("disk full"));

    assert!(list.edit(ListEdit::MoveUp(0)).is_none(), "the first rule can't go up");
    let Some(RulesRequest::Save { rules, .. }) = list.edit(ListEdit::MoveDown(0)) else { panic!() };
    assert_eq!(names(&rules)[..2], ["Triage", "My work"]);
    list.saved(Ok(Saved::default()));
    assert!(list.counts_due().is_some(), "a save recounts");

    let Some(RulesRequest::Save { rules, touched }) = list.edit(ListEdit::Duplicate(1)) else { panic!() };
    assert_eq!(touched.as_deref(), Some("My work copy"));
    assert_eq!(names(&rules)[..3], ["Triage", "My work", "My work copy"]);
    list.saved(Ok(Saved::default()));
    let Some(RulesRequest::Save { rules, .. }) = list.edit(ListEdit::Delete(2)) else { panic!() };
    assert_eq!(rules.len(), fixture::rules().len());
}

#[test]
fn an_empty_list_says_everything_is_on_the_board() {
    let mut list = BoardRulesList::default();
    list.load(&IssueTrackerConfig::default());
    assert!(!list.shown(), "the local board has no rules");
    list.load(&github(Vec::new()));
    assert!(list.shown());
    assert_eq!(list.empty_line().unwrap(), "No rules: every open issue in jlong/shelbi is on the board.");
    let b = list.new_rule(true);
    assert_eq!((b.title(), b.draft().name.as_str(), b.draft().exclude), (copy::NEW_EXCLUDE_RULE, "New exclude rule", true));
}

#[test]
fn the_builder_previews_its_draft_and_drops_a_stale_answer() {
    let list = counted_list();
    let mut b = list.edit_rule(0).unwrap();
    assert!(!b.dirty());
    let (gen, RulesRequest::Preview { rules, rule, sample }) = b.preview_due().unwrap() else { panic!() };
    assert_eq!(rule, Some(0));
    assert!(b.preview_due().is_none(), "previewed already");
    let answer = fixture::preview(&rules, rule, sample);
    b.set_name("Mine");
    b.previewed(gen, Ok(answer.clone()));
    assert!(b.preview_lines().is_none(), "an answer for an older draft is dropped");
    let (gen, _) = b.preview_due().unwrap();
    b.previewed(gen, Ok(answer));
    let lines = b.preview_lines().unwrap();
    assert_eq!(lines.headline, "This rule matches 5 issues · with your other rules: 9 issues on the board");
    assert_eq!(lines.hidden.as_deref(), Some("1 hidden by exclude rules"));
    assert_eq!(lines.sample[0].0, "#2412");
    assert!(b.creation_line().unwrap().contains("assigned to you"));
}

#[test]
fn requests_cross_to_a_far_daemon_as_json() {
    let req = RulesRequest::Save { rules: fixture::rules(), touched: Some("Triage".into()) };
    let back: RulesRequest = serde_json::from_str(&serde_json::to_string(&req).unwrap()).unwrap();
    assert_eq!(back, req);
    let reply = fixture::answer(RulesRequest::Preview { rules: fixture::rules(), rule: Some(1), sample: 5 });
    let back: RulesReply = serde_json::from_str(&serde_json::to_string(&reply).unwrap()).unwrap();
    assert_eq!(back, reply);
}

#[test]
fn a_new_row_starts_on_the_first_field_and_paths_list_group_rows() {
    let mut b = RuleBuilder::new(IssueTrackerBackend::Github, Vec::new(), None, BoardRule::include("R", Condition::default()));
    b.add_condition(None);
    let g = b.add_group().unwrap();
    b.add_condition(Some(g));
    assert_eq!(b.draft().paths(), vec![RowPath::top(0), RowPath::in_group(1, 0), RowPath::in_group(1, 1)]);
    b.remove_row(RowPath::in_group(1, 0));
    b.remove_row(RowPath::in_group(1, 0));
    assert_eq!(b.draft().items.len(), 1, "an emptied group goes");
}

#[test]
fn the_older_linear_filters_show_as_a_rule_with_a_note_until_an_edit_saves_them() {
    let conn = LinearConnection { label: Some("shelbi".into()), ..LinearConnection::for_team("ENG") };
    let cfg = |conn: &LinearConnection| IssueTrackerConfig {
        backend: IssueTrackerBackend::Linear,
        linear: Some(conn.clone()),
        ..IssueTrackerConfig::default()
    };
    let mut list = BoardRulesList::default();
    list.load(&cfg(&conn));
    assert_eq!(names(list.rules()), ["Linear filters"]);
    assert_eq!(list.empty_line(), None, "not every issue in the team");
    let (title, detail) = list.older_filters_note().expect("the note");
    assert_eq!(title, copy::OLDER_FILTERS);
    assert!(detail.contains("Shelbi 0.17 and earlier don't read rules") && detail.contains("in ENG"), "{detail}");

    // An edit is made to the rule they mean, and saves it.
    let Some(RulesRequest::Save { rules, .. }) = list.edit(ListEdit::Duplicate(0)) else { panic!("a save") };
    assert_eq!(names(&rules), ["Linear filters", "Linear filters copy"]);
    list.saved(Err("no".into()));
    assert!(list.older_filters_note().is_some(), "nothing was written");
    assert!(list.edit(ListEdit::Duplicate(0)).is_some());
    list.saved(Ok(Saved::default()));
    assert_eq!(list.older_filters_note(), None, "before the page reads the project again");
    list.load(&cfg(&conn.with_board_rules(rules)));
    assert_eq!(list.older_filters_note(), None);
    assert_eq!(list.rules().len(), 2);
}
