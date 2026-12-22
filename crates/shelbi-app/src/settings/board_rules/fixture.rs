//! A canned rules service for tests and the offscreen renders: a GitHub repo
//! (`jlong/shelbi`) with a dozen open issues, previewed with the real
//! evaluator, and the pickers' values. Nothing here reads a tracker.

use shelbi_core::matching::{
    preview_rule, preview_rules, BoardRule, FactRef, Field, IssueFacts, PreviewIssue, Resolution,
};

use super::{ChoiceItem, PreviewAnswer, ProjectsAccess, RuleChoices, RulesReply, RulesRequest, Saved};

/// The fixture's labels, with their colors.
pub const LABELS: [(&str, &str); 8] = [
    ("bug", "d73a4a"),
    ("enhancement", "a2eeef"),
    ("needs-triage", "fbca04"),
    ("from-support", "0e8a16"),
    ("wontfix", "ffffff"),
    ("private", "5319e7"),
    ("experiment", "c5def5"),
    ("good first issue", "7057ff"),
];

/// The fixture's open issues: number, title, labels, assignees.
const ISSUES: [(i64, &str, &[&str], &[&str]); 12] = [
    (2412, "Tracker per workflow", &["enhancement"], &["jlong"]),
    (2408, "Linear status sync on connect", &["bug"], &["jlong"]),
    (2399, "Board filters", &["enhancement"], &["jlong"]),
    (2391, "Docs sidebar flicker", &["bug", "from-support"], &[]),
    (2385, "Crash on resume", &["bug", "private"], &["jlong"]),
    (2377, "Pasted images lose their name", &["bug", "from-support"], &["ada"]),
    (2370, "Keyboard focus after closing a pane", &["needs-triage"], &[]),
    (2366, "Export the board as CSV", &["needs-triage", "wontfix"], &[]),
    (2351, "Faster cold start", &["experiment"], &["jlong"]),
    (2347, "Retry a failed push", &["bug"], &["grace"]),
    (2340, "Settings search", &["enhancement", "good first issue"], &[]),
    (2333, "Dark mode contrast", &["needs-triage"], &[]),
];

fn id(name: &str) -> String {
    name.trim().to_lowercase()
}

fn facts(labels: &[&str], assignees: &[&str]) -> IssueFacts {
    IssueFacts {
        labels: labels.iter().map(|l| FactRef::new(id(l), *l)).collect(),
        assignees: assignees.iter().map(|a| FactRef::new(id(a), *a)).collect(),
        author: Some(FactRef::new("jlong", "jlong")),
        ..IssueFacts::default()
    }
}

/// The resolution of every name the fixture knows; anything else is unknown
/// (a broken reference).
pub fn resolution() -> Resolution {
    let mut res = Resolution { me: Some("jlong".into()), ..Resolution::default() };
    for (l, _) in LABELS {
        res.insert(Field::Label, l, [id(l)]);
    }
    for u in ["jlong", "ada", "grace"] {
        res.insert(Field::Assignee, u, [u]);
        res.insert(Field::Author, u, [u]);
    }
    res
}

/// Preview `rules` over the fixture's issues.
pub fn preview(rules: &[BoardRule], rule: Option<usize>, sample: usize) -> PreviewAnswer {
    let owned: Vec<(String, String, String, IssueFacts)> = ISSUES
        .iter()
        .map(|(n, title, labels, assignees)| (n.to_string(), format!("#{n}"), title.to_string(), facts(labels, assignees)))
        .collect();
    let issues: Vec<PreviewIssue<'_>> = owned
        .iter()
        .map(|(id, reference, title, facts)| PreviewIssue { id, title, reference, facts })
        .collect();
    let res = resolution();
    PreviewAnswer {
        list: preview_rules(rules, &issues, &res, sample.max(12)),
        rule: rule.filter(|i| *i < rules.len()).map(|i| preview_rule(rules, i, &issues, &res, sample)),
        capped: false,
        source: "the last board read".into(),
        resolution: res,
    }
}

/// The pickers' values; `granted` is whether the login can read Projects.
pub fn choices(granted: bool) -> RuleChoices {
    RuleChoices {
        labels: LABELS
            .iter()
            .map(|(l, c)| ChoiceItem { value: l.to_string(), label: l.to_string(), color: Some(c.to_string()) })
            .collect(),
        users: ["jlong", "ada", "grace"].into_iter().map(ChoiceItem::named).collect(),
        projects: if granted { vec![ChoiceItem::named("Roadmap")] } else { Vec::new() },
        milestones: vec![ChoiceItem::named("v1.0"), ChoiceItem::named("v1.1")],
        types: vec![ChoiceItem::named("Bug"), ChoiceItem::named("Feature")],
        statuses: ["Backlog", "Ready", "In progress", "Review"].into_iter().map(ChoiceItem::named).collect(),
        workflows: vec!["task".into(), "bugfix".into()],
        projects_access: if granted { ProjectsAccess::Granted } else { ProjectsAccess::Missing },
        problems: Vec::new(),
    }
}

/// The canned service: previews and choices as above, and saves that write
/// nothing (`save` answers them; the default accepts every one).
pub fn answer(req: RulesRequest) -> RulesReply {
    answer_with(req, false, &|_| Ok(Saved { file: "my-project.yaml".into(), warnings: Vec::new() }))
}

/// [`answer`] with Projects access as given and saves through `save`.
pub fn answer_with(
    req: RulesRequest,
    granted: bool,
    save: &dyn Fn(&[BoardRule]) -> Result<Saved, String>,
) -> RulesReply {
    match req {
        RulesRequest::Save { rules, .. } => RulesReply::Saved(save(&rules)),
        RulesRequest::Preview { rules, rule, sample } => RulesReply::Preview(Ok(preview(&rules, rule, sample))),
        RulesRequest::Choices => RulesReply::Choices(Ok(choices(granted))),
    }
}

/// The user's rules from the plan, on GitHub: My work, Triage, Bugs from
/// support, Private (exclude), and a rule that is off, plus one naming a
/// label that doesn't exist (broken).
pub fn rules() -> Vec<BoardRule> {
    let rules = serde_json::json!([
        { "name": "My work", "match": { "assignee": "me", "label": { "none": ["wontfix"] } } },
        {
            "name": "Triage",
            "match": { "assignee": "unassigned", "label": "needs-triage" },
            "agent_rules": { "require_review": true, "assigned_only": false }
        },
        { "name": "Bugs from support", "match": { "label": { "all": ["bug", "from-support"] } }, "workflow": "bugfix" },
        { "name": "Private", "exclude": true, "match": { "label": "private" } },
        { "name": "Q1 experiment", "enabled": false, "match": { "label": "experiment" } },
        { "name": "Hide spam", "exclude": true, "match": { "label": "spam" } }
    ]);
    serde_json::from_value(rules).expect("the fixture's rules parse")
}
