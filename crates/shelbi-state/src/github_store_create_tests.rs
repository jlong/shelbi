//! Creating a GitHub issue under the board rules
//! (`Plans/tracker-matching-rules.md` U7): each rule's create yields an issue
//! the rules show, re-evaluated from what the stub kept; a create no rule
//! would show is refused before anything is written; a create GitHub didn't
//! keep whole warns.

use super::*;
use crate::tracker_sim::github::{gh_world_runner, GhWorld};
use crate::{Added, RuleAsk};
use shelbi_core::matching::{evaluate, BoardRule, FactRef, HintStyle, Pick};
use std::sync::{Arc, Mutex};

/// The user's rules: My work (assigned to me, in project Shelbi or Desktop,
/// not wontfix), Triage (unassigned, needs-triage), Bugs from support (bug
/// and from-support), From Sam (author sam: nobody else can make one),
/// Planned (milestone v1, type Feature), and an exclude for `private`.
const RULES: &str = r#"
- name: My work
  match:
    assignee: me
    project: [Shelbi, Desktop]
    label: { none: [wontfix] }
- name: Triage
  match: { assignee: unassigned, label: needs-triage }
- name: Bugs from support
  match: { label: { all: [bug, from-support] } }
- name: From Sam
  match: { author: sam }
- name: Planned
  match: { milestone: v1, type: Feature }
- name: Private
  exclude: true
  match: { label: private }
"#;

struct Rig {
    world: Arc<Mutex<GhWorld>>,
    store: GitHubStore,
    rules: Vec<BoardRule>,
    _home: std::path::PathBuf,
    _lock: std::sync::MutexGuard<'static, ()>,
}

/// A fresh `SHELBI_HOME` of the test's own.
fn fresh_home() -> std::path::PathBuf {
    let p = std::env::temp_dir().join(format!(
        "shelbi-gh-create-test-{}-{}",
        std::process::id(),
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
    ));
    std::fs::create_dir_all(&p).unwrap();
    std::env::remove_var("SHELBI_ROOT");
    std::env::set_var("SHELBI_HOME", &p);
    p
}

fn rig() -> Rig {
    let lock = crate::test_lock::LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let home = fresh_home();
    let rules: Vec<BoardRule> = yaml_serde::from_str(RULES).unwrap();
    // The last name check: the repo's projects by title, as Settings' check
    // writes them.
    let mut check = crate::board_rules::GithubRulesCache {
        schema_version: crate::board_rules::GITHUB_RULES_SCHEMA_VERSION,
        repo: "owner/repo".into(),
        ..Default::default()
    };
    check.projects.insert("shelbi".into(), vec!["owner/1".into()]);
    check.projects.insert("desktop".into(), vec!["owner/2".into()]);
    crate::board_rules::write_github_rules_cache("test-project", &check).unwrap();
    let mut world = GhWorld::default();
    world.projects = vec![
        serde_json::json!({ "number": 1, "title": "Shelbi", "owner": { "login": "owner" } }),
        serde_json::json!({ "number": 2, "title": "Desktop", "owner": { "login": "owner" } }),
    ];
    world.milestones = vec![serde_json::json!({ "number": 7, "title": "v1" })];
    let world = Arc::new(Mutex::new(world));
    let store = GitHubStore::with_runner("owner/repo", gh_world_runner(world.clone())).with_rules(rules.clone());
    Rig { world, store, rules, _home: home, _lock: lock }
}

fn ask(rule: Option<&str>, picks: &[(&str, &str)]) -> RuleAsk {
    RuleAsk {
        rule: rule.map(str::to_string),
        picks: picks.iter().map(|(f, v)| Pick::parse_keyed(f, v).unwrap()).collect(),
        style: HintStyle::Cli,
    }
}

impl Rig {
    fn create(&self, id: &str, status: &str, ask: RuleAsk) -> Result<Added> {
        let mut spec = NewIssue::new(id, id, Column::from_status_id(status), "body");
        spec.rule_ask = Some(ask);
        self.store.add_with_assignees(spec)
    }

    /// The issue as the stub kept it, its facts as the board reads them.
    fn kept(&self, n: i64) -> (serde_json::Value, shelbi_core::matching::IssueFacts) {
        let w = self.world.lock().unwrap();
        let raw = w.issues.iter().find(|i| i["number"] == n).cloned().expect("created");
        let gh: GhIssue = serde_json::from_value(raw.clone()).unwrap();
        let mut facts = gh.rule_facts("owner/repo");
        facts.projects = raw["projects"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|p| FactRef::new(format!("owner/{}", p["number"]), p["title"].as_str().unwrap_or_default()))
            .collect();
        (raw, facts)
    }

    /// The rule the board shows issue `n` under, re-evaluated from scratch.
    fn shown_by(&self, n: i64, status: &str) -> Option<String> {
        let (_, mut facts) = self.kept(n);
        facts.status = Some(FactRef::new(status, status));
        let res = self.store.creation_resolution(Some("ada"));
        let m = evaluate(&self.rules, &facts, &res);
        m.on_board.then(|| m.included_by.first().cloned()).flatten()
    }

    fn posts(&self) -> usize {
        self.world.lock().unwrap().issues.len()
    }
}

#[test]
fn creating_under_each_rule_yields_an_issue_the_rules_show() {
    let r = rig();

    // My work, project Desktop picked: assigned to me and in the project.
    let added = r.create("my-work", "todo", ask(None, &[("project", "Desktop")])).unwrap();
    let (raw, _) = r.kept(1);
    assert_eq!(raw["assignees"], serde_json::json!([{ "login": "ada" }]));
    assert_eq!(raw["projects"][0]["title"], "Desktop");
    assert_eq!(r.shown_by(1, "todo").as_deref(), Some("My work"));
    assert!(added.warnings.is_empty(), "{:?}", added.warnings);
    assert_eq!(
        added.notes,
        vec!["On the board through rule \u{201c}My work\u{201d}.".to_string()],
        "the project was asked for, so nothing was added"
    );

    // Triage by name: unassigned, labelled needs-triage.
    let added = r.create("triage", "todo", ask(Some("Triage"), &[])).unwrap();
    assert_eq!(
        added.notes,
        vec!["On the board through rule \u{201c}Triage\u{201d}, which added label needs-triage and left it unassigned.".to_string()]
    );
    let (raw, facts) = r.kept(2);
    assert_eq!(raw["assignees"], serde_json::json!([]), "Triage wants it unassigned");
    assert!(facts.labels.iter().any(|l| l.name == "needs-triage"));
    assert!(added.tracker_assignees.is_empty());
    assert_eq!(r.shown_by(2, "todo").as_deref(), Some("Triage"));

    // Bugs from support: both labels.
    r.create("support-bug", "todo", ask(Some("Bugs from support"), &[])).unwrap();
    let (_, facts) = r.kept(3);
    let labels: Vec<&str> = facts.labels.iter().map(|l| l.name.as_str()).collect();
    assert!(labels.contains(&"bug") && labels.contains(&"from-support"), "{labels:?}");
    assert_eq!(r.shown_by(3, "todo").as_deref(), Some("Bugs from support"));

    // Planned: the milestone by number, the issue type.
    r.create("planned", "todo", ask(Some("Planned"), &[])).unwrap();
    let (raw, _) = r.kept(4);
    assert_eq!(raw["milestone"]["title"], "v1");
    assert_eq!(raw["type"]["name"], "Feature");
    assert_eq!(r.shown_by(4, "todo").as_deref(), Some("Planned"));

    // Asked-for values that already put it on the board: created as asked.
    r.create("asked", "todo", ask(None, &[("label", "bug"), ("label", "from-support")])).unwrap();
    assert_eq!(r.shown_by(5, "todo").as_deref(), Some("Bugs from support"));
    assert!(r.world.lock().unwrap().unknown.is_empty(), "{:?}", r.world.lock().unwrap().unknown);
}

#[test]
fn a_create_no_rule_would_show_is_refused_before_anything_is_written() {
    let r = rig();
    // The default rule needs an either/or: the error names it and the flags.
    let err = r.create("nope", "todo", ask(None, &[])).unwrap_err().to_string();
    assert!(err.contains("No board rule would show this issue, so it wasn\u{2019}t created"), "{err}");
    assert!(err.contains("My work"), "{err}");
    assert!(err.contains("`--tracker-project Shelbi` or `--tracker-project Desktop`"), "{err}");

    // A rule nobody else can create under.
    let err = r.create("sam", "todo", ask(Some("From Sam"), &[])).unwrap_err().to_string();
    assert!(err.contains("From Sam"), "{err}");
    assert!(err.contains("author"), "{err}");

    // An exclude rule wins over the include.
    let err = r
        .create("private", "todo", ask(Some("Bugs from support"), &[("label", "private")]))
        .unwrap_err()
        .to_string();
    assert!(err.contains("Private"), "{err}");

    // A rule that isn't there.
    let err = r.create("typo", "todo", ask(Some("Bugz"), &[])).unwrap_err().to_string();
    assert!(err.contains("Bugz"), "{err}");

    assert_eq!(r.posts(), 0, "nothing was created");
}

#[test]
fn a_create_github_didnt_keep_whole_warns_what_to_fix() {
    let r = rig();
    r.world.lock().unwrap().drop_labels = vec!["from-support".into()];
    let added = r.create("dropped", "todo", ask(Some("Bugs from support"), &[])).unwrap();
    assert_eq!(r.shown_by(1, "todo"), None, "off the board");
    assert_eq!(added.warnings.len(), 1, "{:?}", added.warnings);
    let w = &added.warnings[0];
    assert!(w.starts_with("#1 was created, but GitHub didn't keep label from-support"), "{w}");
    assert!(w.contains("board rule \u{201c}Bugs from support\u{201d}"), "{w}");
}

#[test]
fn without_rules_a_create_is_unchanged() {
    let lock = crate::test_lock::LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _home = fresh_home();
    let world = Arc::new(Mutex::new(GhWorld::default()));
    let store = GitHubStore::with_runner("owner/repo", gh_world_runner(world.clone()));
    let mut spec = NewIssue::new("plain", "plain", Column::from_status_id("todo"), "body");
    spec.rule_ask = Some(RuleAsk::cli());
    let added = store.add_with_assignees(spec).unwrap();
    assert_eq!(added.tracker_assignees, vec!["ada".to_string()], "assigned to the creator, as before");
    assert!(added.notes.is_empty() && added.warnings.is_empty());
    drop(lock);
}
