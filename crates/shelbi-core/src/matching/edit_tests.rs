//! Tests for the rule-list edits, flag-built conditions, condition wording
//! and the rules preview.

use super::*;

fn rules(yaml: &str) -> Vec<BoardRule> {
    yaml_serde::from_str(yaml).expect("rules parse")
}

fn names(rules: &[BoardRule]) -> Vec<&str> {
    rules.iter().map(|r| r.name.as_str()).collect()
}

const THREE: &str = "\
- name: My work
  match: { assignee: me, label: { none: [wontfix] } }
- name: Triage
  match: { assignee: unassigned, label: needs-triage }
- name: Private
  exclude: true
  match: { label: private }
";

#[test]
fn add_places_a_rule_and_refuses_a_taken_name() {
    let r = rules(THREE);
    let new = BoardRule::include("Bugs", Condition::default());
    let at = |pos: RulePosition| names(&add_rule(&r, new.clone(), &pos).unwrap()).join(", ");
    assert_eq!(at(RulePosition::Last), "My work, Triage, Private, Bugs");
    assert_eq!(at(RulePosition::First), "Bugs, My work, Triage, Private");
    assert_eq!(
        names(&add_rule(&r, new.clone(), &RulePosition::Before("triage".into())).unwrap()),
        ["My work", "Bugs", "Triage", "Private"]
    );
    assert_eq!(
        names(&add_rule(&r, new, &RulePosition::After("Triage".into())).unwrap()),
        ["My work", "Triage", "Bugs", "Private"]
    );
    let dup = add_rule(&r, BoardRule::include("my WORK", Condition::default()), &RulePosition::Last).unwrap_err();
    assert!(dup.contains("already a rule named `My work`"), "{dup}");
    let blank = add_rule(&r, BoardRule::include("  ", Condition::default()), &RulePosition::Last).unwrap_err();
    assert!(blank.contains("needs a name"), "{blank}");
}

#[test]
fn move_on_off_copy_remove_and_rename() {
    let r = rules(THREE);
    assert_eq!(names(&move_rule(&r, "Private", &RulePosition::First).unwrap()), ["Private", "My work", "Triage"]);
    assert_eq!(names(&move_rule(&r, "My work", &RulePosition::Last).unwrap()), ["Triage", "Private", "My work"]);
    assert_eq!(
        names(&move_rule(&r, "My work", &RulePosition::After("Triage".into())).unwrap()),
        ["Triage", "My work", "Private"]
    );
    assert!(move_rule(&r, "Triage", &RulePosition::Before("triage".into())).is_err());

    let off = set_rule_enabled(&r, "triage", false).unwrap();
    assert!(!off[1].enabled && off[0].enabled);

    let cp = copy_rule(&r, "My work", "My work, all labels").unwrap();
    assert_eq!(names(&cp), ["My work", "My work, all labels", "Triage", "Private"]);
    assert_eq!(cp[1].matcher, cp[0].matcher);
    assert!(copy_rule(&r, "My work", "triage").is_err());

    assert_eq!(names(&remove_rule(&r, "Triage").unwrap()), ["My work", "Private"]);

    assert_eq!(names(&rename_rule(&r, "Triage", "Needs triage").unwrap()), ["My work", "Needs triage", "Private"]);
    assert_eq!(names(&rename_rule(&r, "Triage", "TRIAGE").unwrap())[1], "TRIAGE", "case-only rename");
    assert!(rename_rule(&r, "Triage", "private").is_err());
}

#[test]
fn an_unknown_rule_suggests_the_close_one() {
    let r = rules(THREE);
    let err = find_rule(&r, "Triag").unwrap_err();
    assert!(err.contains("Did you mean `Triage`?"), "{err}");
    let err = find_rule(&r, "Something else").unwrap_err();
    assert!(err.contains("the rules are: My work, Triage, Private"), "{err}");
    assert!(find_rule(&[], "x").unwrap_err().contains("no board rules"));
}

#[test]
fn flags_build_an_anded_map_or_an_any_group() {
    let mut f = RuleFlags::new(false);
    f.push(Field::Assignee, FlagKind::Any, ["me"]);
    f.push(Field::Label, FlagKind::Any, ["bug"]);
    f.push(Field::Label, FlagKind::None, ["wontfix"]);
    f.push(Field::Label, FlagKind::Any, ["regression"]);
    let c = f.condition().unwrap();
    let yaml = yaml_serde::to_string(&BoardRule::include("x", c)).unwrap();
    assert_eq!(
        yaml,
        "name: x\nmatch:\n  assignee: me\n  label:\n    any:\n    - bug\n    - regression\n    none:\n    - wontfix\n"
    );

    let mut f = RuleFlags::new(true);
    f.push(Field::Label, FlagKind::Any, ["shelbi"]);
    f.push(Field::Assignee, FlagKind::Any, ["me"]);
    let c = f.condition().unwrap();
    assert_eq!(describe_condition(&c), "label has shelbi or assignee is me");
    assert!(matches!(c, Condition::Any(ref items) if items.len() == 2));

    let mut f = RuleFlags::new(false);
    f.push(Field::Priority, FlagKind::AtLeast, ["high"]);
    f.push(Field::Assignee, FlagKind::Any, ["unassigned"]);
    let c = f.condition().unwrap();
    assert_eq!(describe_condition(&c), "priority is at least high and assignee is unassigned");

    let mut f = RuleFlags::new(false);
    f.push(Field::Priority, FlagKind::Any, ["soon"]);
    assert!(f.condition().unwrap_err().contains("urgent, high"));
    assert_eq!(RuleFlags::new(false).condition().unwrap(), Condition::default());
}

#[test]
fn conditions_read_in_words() {
    let r = rules(THREE);
    assert_eq!(describe_condition(&r[0].matcher), "assignee is me and label has none of wontfix");
    assert_eq!(describe_condition(&r[1].matcher), "assignee is unassigned and label has needs-triage");
    let nested = rules(
        "- name: Pickups\n  match:\n    all:\n      - project: Shelbi\n      - any:\n          - assignee: me\n\
         \x20         - { assignee: unassigned, label: good-first-issue }\n",
    );
    assert_eq!(
        describe_condition(&nested[0].matcher),
        "project is Shelbi and (assignee is me or (assignee is unassigned and label has good-first-issue))"
    );
    assert_eq!(describe_condition(&Condition::default()), "every issue");
    assert_eq!(rule_kind(&r[2]), "exclude");
    let mut off = r[0].clone();
    off.enabled = false;
    assert_eq!(rule_kind(&off), "include (off)");
    let triage = rules("- name: T\n  workflow: bugfix\n  agent_rules: { require_review: true }\n");
    assert_eq!(describe_attrs(&triage[0]).as_deref(), Some("workflow bugfix · review before an agent starts"));
    assert_eq!(describe_attrs(&r[0]), None);
}

fn facts(labels: &[&str], assignees: &[&str]) -> IssueFacts {
    IssueFacts {
        labels: labels.iter().map(|l| FactRef::new(*l, *l)).collect(),
        assignees: assignees.iter().map(|a| FactRef::new(*a, *a)).collect(),
        ..IssueFacts::default()
    }
}

fn resolution(rules: &[BoardRule]) -> Resolution {
    let mut res = Resolution { me: Some("ada".into()), ..Resolution::default() };
    for (field, name) in rule_names(rules) {
        res.insert(field, &name, [name.to_lowercase()]);
    }
    res
}

#[test]
fn a_preview_counts_each_rule_the_total_and_the_overlap() {
    let mut r = rules(THREE);
    r.push(BoardRule::include(
        "Bugs",
        Condition::field(FieldCondition::any_of(Field::Label, [Value::name("bug")])),
    ));
    let res = resolution(&r);
    let all = [
        ("a", facts(&[], &["ada"])),                   // My work
        ("b", facts(&["needs-triage"], &[])),          // Triage
        ("c", facts(&["bug"], &["ada"])),              // My work + Bugs (overlap)
        ("d", facts(&["private"], &["ada"])),          // My work, hidden
        ("e", facts(&["enhancement"], &["bob"])),      // nothing
        ("f", facts(&["wontfix", "bug"], &["ada"])),   // Bugs only
    ];
    let issues: Vec<PreviewIssue<'_>> = all
        .iter()
        .map(|(id, f)| PreviewIssue { id, title: id, reference: id, facts: f })
        .collect();
    let p = preview_rules(&r, &issues, &res, 2);
    assert_eq!((p.scope, p.on_board, p.overlap, p.hidden), (6, 4, 1, 1));
    let by = |n: &str| p.rules.iter().find(|c| c.name == n).unwrap().clone();
    assert_eq!((by("My work").matches, by("My work").effective, by("My work").only_this), (3, 2, 1));
    assert_eq!((by("Triage").matches, by("Triage").effective), (1, 1));
    assert_eq!((by("Private").matches, by("Private").effective), (1, 1));
    assert_eq!((by("Bugs").matches, by("Bugs").effective, by("Bugs").only_this), (2, 2, 1));
    assert_eq!(p.sample.len(), 2);
    assert_eq!(p.sample[0].rules, ["My work"]);

    // One rule on its own: Private's hidden match is counted against My work.
    let one = preview_rule(&r, 0, &issues, &res, 10);
    assert_eq!((one.matches, one.hidden_by_excludes, one.sample.len()), (3, 1, 3));

    // A rule that is off still says what it would match, but does nothing.
    let off = set_rule_enabled(&r, "Private", false).unwrap();
    let p = preview_rules(&off, &issues, &res, 0);
    assert_eq!((p.on_board, p.hidden), (5, 0));
    assert_eq!(p.rules[2].matches, 1);
    assert_eq!(p.rules[2].effective, 0);
}
