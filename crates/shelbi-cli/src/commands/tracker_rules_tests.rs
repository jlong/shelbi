//! `shelbi tracker rules …` end to end on the `gh` stub
//! (`Plans/tracker-matching-rules.md` §4.5, task `tmr-cli`): the list edits
//! round-trip a hand-commented `project.yaml`, a rule naming a label the repo
//! doesn't have is refused with a suggestion, `rules test` prints per-rule,
//! total and overlap counts, and `config lint`'s tracker-backed findings
//! downgrade to warnings when GitHub can't be asked.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use serde_json::json;
use shelbi_core::matching::DiagnosticLevel;
use shelbi_state::tracker_sim::github::{install_gh_world, GhShared, GhWorld};

use super::*;

/// The project file, commented by hand around and inside its rules.
const PROJECT: &str = "\
# Shelbi's own project.
name: proj
repo: /tmp/proj
default_branch: main
orchestrator:
  runner: claude # the house runner
agent_runners:
  claude:
    command: claude
    flags: []
machines:
  - name: local
    kind: local
    work_dir: /tmp/proj
workspaces: []
issue_tracker:
  backend: github
  refresh_secs: 30 # poll fast
  github:
    repo: owner/repo
    # What's on the board.
    rules:
      # Mine, minus wontfix.
      - name: My work
        match:
          assignee: me # whoever the token is
          label: { none: [wontfix] }
      # The triage queue.
      - name: Triage
        match: { assignee: unassigned, label: [needs-triage] }
      # Support's bugs.
      - name: Bugs from support
        match:
          label: { all: [bug, from-support] }
      # Never show private issues.
      - name: Private
        exclude: true
        match:
          label: private
";

struct Rig {
    _lock: std::sync::MutexGuard<'static, ()>,
    prev: Option<String>,
    home: PathBuf,
    world: GhShared,
}

impl Rig {
    fn new(tag: &str) -> Self {
        let lock = crate::commands::test_support::ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let home = std::env::temp_dir().join(format!(
            "shelbi-tracker-rules-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
        ));
        let projects = shelbi_state::projects_dir_in(&home);
        std::fs::create_dir_all(projects.join("proj")).unwrap();
        std::fs::write(projects.join("proj.yaml"), PROJECT).unwrap();
        let prev = std::env::var("SHELBI_HOME").ok();
        std::env::set_var("SHELBI_HOME", &home);
        let world: GhShared = Arc::new(Mutex::new(world()));
        install_gh_world(world.clone());
        Rig { _lock: lock, prev, home, world }
    }

    fn file(&self) -> PathBuf {
        shelbi_state::projects_dir_in(&self.home).join("proj.yaml")
    }

    fn text(&self) -> String {
        std::fs::read_to_string(self.file()).unwrap()
    }

    fn run(&self, args: &[&str]) -> Result<String> {
        use clap::Parser;
        #[derive(Parser)]
        struct Cli {
            #[command(subcommand)]
            cmd: RulesCmd,
        }
        let cli = Cli::try_parse_from(std::iter::once("rules").chain(args.iter().copied()))?;
        let mut out = Vec::new();
        run_with("proj", cli.cmd, &mut out)?;
        Ok(String::from_utf8(out).unwrap())
    }

    fn names(&self) -> Vec<String> {
        let p = shelbi_state::load_project("proj").unwrap();
        board_rules(&p.issue_tracker).into_iter().map(|r| r.name).collect()
    }

    /// Save a board read's scan, as the daemon would.
    fn scan(&self) {
        let p = shelbi_state::load_project("proj").unwrap();
        let store = shelbi_state::GitHubStore::new("proj", "owner/repo").with_rules(board_rules(&p.issue_tracker));
        let rows = store.rules_preview_rows(true).unwrap().rows;
        br::write_tracker_scan("proj", &br::TrackerScan::new("github.com/owner/repo", false, rows)).unwrap();
        // The published index carries the login `me` resolves to.
        let index: shelbi_state::board_index::BoardIndex = serde_json::from_value(json!({
            "board": [],
            "fetched_at": "2026-08-01T00:00:00Z",
            "repo": "github.com/owner/repo",
            "schema_version": shelbi_state::board_index::BOARD_INDEX_SCHEMA_VERSION,
            "viewer_login": "ada",
        }))
        .unwrap();
        shelbi_state::board_index::write_board_index("proj", &index).unwrap();
    }

    fn calls(&self) -> Vec<String> {
        self.world.lock().unwrap().graphql_calls.clone()
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        shelbi_state::clear_test_gh_runner();
        match self.prev.take() {
            Some(v) => std::env::set_var("SHELBI_HOME", v),
            None => std::env::remove_var("SHELBI_HOME"),
        }
        let _ = std::fs::remove_dir_all(&self.home);
    }
}

fn gh_issue(n: i64, id: &str, labels: &[&str], assignees: &[&str]) -> serde_json::Value {
    let mut all: Vec<serde_json::Value> =
        vec![json!({ "name": format!("shelbi:id/{id}") }), json!({ "name": "shelbi:status/todo" })];
    all.extend(labels.iter().map(|l| json!({ "name": l })));
    json!({
        "number": n, "title": id, "body": "", "state": "open",
        "labels": all,
        "assignees": assignees.iter().map(|a| json!({ "login": a })).collect::<Vec<_>>(),
        "user": { "login": "sam" },
        "created_at": "2026-08-01T00:00:00Z", "updated_at": "2026-08-01T00:00:00Z",
    })
}

fn world() -> GhWorld {
    let mut world = GhWorld::default();
    world.issues = vec![
        gh_issue(1, "mine-a", &[], &["ada"]),
        gh_issue(2, "triage-b", &["needs-triage"], &[]),
        gh_issue(3, "support-c", &["bug", "from-support"], &[]),
        gh_issue(4, "private-d", &["private"], &["ada"]),
        gh_issue(5, "other-e", &["enhancement"], &["bob"]),
        gh_issue(6, "wontfix-f", &["wontfix"], &["ada"]),
        // Mine and a support bug: two rules bring it on.
        gh_issue(7, "both-g", &["bug", "from-support"], &["ada"]),
    ];
    world
}

/// Every comment line of [`PROJECT`] is still in `text`, but those in `gone`.
fn assert_comments_kept(text: &str, gone: &[&str]) {
    for line in PROJECT.lines() {
        let Some(at) = line.find('#') else { continue };
        let comment = &line[at..];
        let expect_gone = gone.iter().any(|g| comment.contains(g));
        assert_eq!(text.contains(comment), !expect_gone, "comment `{comment}`:\n{text}");
    }
}

#[test]
fn add_mv_off_cp_rm_and_rename_round_trip_a_hand_commented_file() {
    let rig = Rig::new("round-trip");
    rig.scan();

    let add = ["add", "Enhancements", "--label", "enhancement", "--no-label", "wontfix", "--after", "Triage"];
    let out = rig.run(&add).unwrap();
    assert!(out.contains("Added rule `Enhancements`"), "{out}");
    assert!(out.contains("On the board: 5 of 7 open issues"), "{out}");
    assert_eq!(rig.names(), ["My work", "Triage", "Enhancements", "Bugs from support", "Private"]);
    assert_comments_kept(&rig.text(), &[]);
    assert!(rig.text().contains("match: { assignee: unassigned, label: [needs-triage] }"), "{}", rig.text());

    let out = rig.run(&["mv", "Private", "--first"]).unwrap();
    assert!(out.contains("Moved rule `Private` to first"), "{out}");
    assert_eq!(rig.names(), ["Private", "My work", "Triage", "Enhancements", "Bugs from support"]);
    let text = rig.text();
    assert!(text.find("# Never show private").unwrap() < text.find("# Mine, minus wontfix.").unwrap(), "{text}");
    assert_comments_kept(&text, &[]);

    let out = rig.run(&["off", "triage"]).unwrap();
    assert!(out.contains("Turned off rule `Triage`"), "{out}");
    assert!(out.contains("On the board: 4 of 7"), "{out}");
    assert!(rig.text().contains("enabled: false"), "{}", rig.text());
    assert_comments_kept(&rig.text(), &[]);

    rig.run(&["cp", "My work", "My work 2"]).unwrap();
    assert_eq!(rig.names(), ["Private", "My work", "My work 2", "Triage", "Enhancements", "Bugs from support"]);
    assert_comments_kept(&rig.text(), &[]);

    rig.run(&["rename", "My work 2", "Mine, all labels"]).unwrap();
    assert_eq!(rig.names()[2], "Mine, all labels");
    assert_comments_kept(&rig.text(), &[]);

    rig.run(&["rm", "Private"]).unwrap();
    assert_eq!(rig.names(), ["My work", "Mine, all labels", "Triage", "Enhancements", "Bugs from support"]);
    assert_comments_kept(&rig.text(), &["# Never show private issues."]);
    assert!(rig.text().starts_with("# Shelbi's own project.\n"));

    let out = rig.run(&["on", "Triage"]).unwrap();
    assert!(out.contains("Turned on rule `Triage`"), "{out}");
    assert!(rig.run(&["rm", "Nope"]).unwrap_err().to_string().contains("no rule named `Nope`"));
}

#[test]
fn a_rule_naming_a_missing_label_is_refused_with_a_suggestion() {
    let rig = Rig::new("unknown");
    rig.scan();
    let before = rig.text();
    let err = rig.run(&["add", "Bad", "--label", "wontfixx"]).unwrap_err().to_string();
    assert!(err.contains("not saved"), "{err}");
    assert!(err.contains("wontfixx"), "{err}");
    assert!(err.contains("Did you mean `wontfix`?"), "{err}");
    assert_eq!(rig.text(), before, "nothing written");
    assert!(rig.calls().iter().any(|c| c == "BoardRulesCheck"), "{:?}", rig.calls());

    // A field GitHub doesn't have is refused before any name check.
    let err = rig.run(&["add", "Cycle", "--cycle", "current"]).unwrap_err().to_string();
    assert!(err.contains("`cycle`, which GitHub issues don't have"), "{err}");

    // A duplicate name is refused by the edit itself.
    let err = rig.run(&["add", "triage", "--label", "bug"]).unwrap_err().to_string();
    assert!(err.contains("already a rule named `Triage`"), "{err}");
}

#[test]
fn rules_test_prints_per_rule_total_and_overlap_counts() {
    let rig = Rig::new("test");
    // No board read yet: the preview reads GitHub once, and saves nothing.
    let out = rig.run(&["test"]).unwrap();
    assert!(rig.calls().iter().any(|c| c == "BoardIndex"), "{:?}", rig.calls());
    assert!(br::read_tracker_scan("proj").is_none(), "a preview doesn't save a scan");
    assert!(out.contains("over 7 open issues in owner/repo (GitHub, read now)"), "{out}");
    let line = |rule: &str| out.lines().find(|l| l.trim_start().starts_with(rule)).unwrap_or_default().to_string();
    assert!(line("My work").contains("matches 3 · 2 on the board · 1 only through it"), "{out}");
    assert!(line("Triage").contains("matches 1 · 1 on the board · 1 only through it"), "{out}");
    assert!(line("Bugs from support").contains("matches 2 · 2 on the board · 1 only through it"), "{out}");
    assert!(line("Private").contains("matches 1 · hides 1"), "{out}");
    assert!(
        out.contains("Total: 4 of 7 on the board · 1 in more than one rule (overlap) · 1 hidden by exclude rules"),
        "{out}"
    );
    assert!(out.contains("#7  both-g  [My work, Bugs from support]"), "{out}");

    // With a board read, the preview costs no request.
    rig.scan();
    let before = rig.calls().len();
    let out = rig.run(&["test", "--limit", "1"]).unwrap();
    assert_eq!(rig.calls().len(), before, "{:?}", rig.calls());
    assert!(out.contains("(the last board read)"), "{out}");
    assert!(out.contains("… and 3 more"), "{out}");

    // One rule on its own.
    let out = rig.run(&["test", "My work"]).unwrap();
    assert!(out.contains("matches 3, 1 of them hidden by exclude rules"), "{out}");

    // A draft from a file, unsaved.
    let draft = rig.home.join("draft.yaml");
    let text = "- name: Everything but enhancements\n  exclude: true\n  match: { label: enhancement }\n";
    std::fs::write(&draft, text).unwrap();
    let out = rig.run(&["test", "--file", draft.to_str().unwrap(), "--format", "json"]).unwrap();
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["draft"], true);
    assert_eq!(v["preview"]["on_board"], 6);
    assert_eq!(v["preview"]["hidden"], 1);
    assert_eq!(rig.names().len(), 4, "the draft isn't saved");
}

#[test]
fn list_and_show_describe_the_rules() {
    let rig = Rig::new("list");
    rig.scan();
    let out = rig.run(&["list"]).unwrap();
    assert!(out.contains("My work"), "{out}");
    assert!(out.contains("assignee is me and label has none of wontfix"), "{out}");
    assert!(out.contains("exclude"), "{out}");
    assert!(out.contains("On the board: 4 of 7 open issues"), "{out}");
    let star = out.lines().find(|l| l.starts_with('★')).unwrap_or_default();
    assert!(star.contains("My work"), "the default rule for new issues is starred:\n{out}");

    let out = rig.run(&["list", "--format", "json"]).unwrap();
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["rules"][0]["name"], "My work");
    assert_eq!(v["rules"][0]["matches"], 3);
    assert_eq!(v["rules"][3]["hides"], 1);

    let out = rig.run(&["show", "triage"]).unwrap();
    assert!(out.contains("Rule `Triage`: include, 2nd of 4"), "{out}");
    assert!(out.contains("Shows: assignee is unassigned and label has needs-triage"), "{out}");
    assert!(out.contains("New issues created under it get:"), "{out}");
}

#[test]
fn edit_from_a_file_replaces_the_rule_after_checking_it() {
    let rig = Rig::new("edit");
    rig.scan();
    let new = rig.home.join("rule.yaml");
    let text = "name: Triage queue\nmatch: { assignee: unassigned, label: needs-triage }\n\
                agent_rules: { require_review: true }\n";
    std::fs::write(&new, text).unwrap();
    let out = rig.run(&["edit", "Triage", "--from", new.to_str().unwrap()]).unwrap();
    assert!(out.contains("Saved rule `Triage queue`"), "{out}");
    assert_eq!(rig.names()[1], "Triage queue");
    assert!(rig.text().contains("# The triage queue."), "{}", rig.text());

    std::fs::write(&new, "name: Triage queue\nmatch: { colour: red }\n").unwrap();
    let err = rig.run(&["edit", "Triage queue", "--from", new.to_str().unwrap()]).unwrap_err().to_string();
    assert!(err.contains("unknown field `colour`"), "{err}");
}

#[test]
fn lint_reports_unknown_names_and_downgrades_offline() {
    let rig = Rig::new("lint");
    rig.scan();
    std::fs::write(rig.file(), PROJECT.replace("label: private", "label: privat")).unwrap();
    let p = shelbi_state::load_project("proj").unwrap();

    // Online: the name check finds the label missing; an error naming it.
    let found = reference_diagnostics("proj", &p.issue_tracker, false);
    let unknown: Vec<_> = found.iter().filter(|d| d.code == "rules.reference-unknown").collect();
    assert_eq!(unknown.len(), 1, "{found:?}");
    assert_eq!(unknown[0].level, DiagnosticLevel::Error);
    assert!(unknown[0].message.contains("privat"), "{:?}", unknown[0]);
    assert!(unknown[0].message.contains("ignored until it's fixed"), "{:?}", unknown[0]);
    assert!(unknown[0].message.contains("Did you mean `private`?"), "{:?}", unknown[0]);

    // GitHub can't be reached: the earlier check's finding stands, as a warning.
    shelbi_state::set_test_gh_runner(|_: &[&str]| Err(shelbi_core::Error::Other("network unreachable".into())));
    let mut cache = br::read_github_rules_cache("proj").unwrap();
    cache.checked_at = "2026-01-01T00:00:00Z".into();
    br::write_github_rules_cache("proj", &cache).unwrap();
    let found = reference_diagnostics("proj", &p.issue_tracker, false);
    let unknown: Vec<_> = found.iter().filter(|d| d.code == "rules.reference-unknown").collect();
    assert_eq!(unknown.len(), 1, "{found:?}");
    assert_eq!(unknown[0].level, DiagnosticLevel::Warning, "{found:?}");
    assert!(unknown[0].message.contains("couldn't confirm now"), "{:?}", unknown[0]);

    // No check at all, offline: one warning saying the names weren't checked.
    std::fs::remove_file(br::github_rules_path("proj").unwrap()).unwrap();
    let found = reference_diagnostics("proj", &p.issue_tracker, true);
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].level, DiagnosticLevel::Warning);
    assert!(found[0].message.contains("couldn't check"), "{found:?}");

    // The offline checks come along in the full lint findings.
    std::fs::write(rig.file(), PROJECT.replace("name: Triage", "name: My work")).unwrap();
    let p = shelbi_state::load_project("proj").unwrap();
    let all = lint_findings("proj", &p, None, None, true);
    assert!(all.iter().any(|d| d.code == "rules.name-duplicate" && d.level == DiagnosticLevel::Error), "{all:?}");
}

/// The project on Linear's older filters: `PROJECT` up to its tracker, then
/// the block.
fn older_filters() -> String {
    let project = PROJECT.split_once("issue_tracker:").unwrap().0;
    format!("{project}issue_tracker:\n  backend: linear\n  linear:\n    team: ENG # engineering\n    label: shelbi\n    assignee: me\n")
}

#[test]
fn lint_mentions_the_older_linear_filters_and_the_report_stays_clean() {
    use crate::commands::config_surfaces::{lint_live, render_human, Location, Severity, TrackerLint};
    let rig = Rig::new("lint-older");
    let text = older_filters();
    std::fs::write(rig.file(), &text).unwrap();
    let report = lint_live(&["proj".to_string()], TrackerLint::Offline).unwrap();
    let found: Vec<_> = report.diagnostics.iter().filter(|d| d.code.starts_with("rules.")).collect();
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!((found[0].code.as_str(), found[0].severity), ("rules.legacy-filters", Severity::Note));
    assert!(found[0].message.contains("still work") && found[0].remediation.is_none(), "{found:?}");
    let line = text.lines().position(|l| l == "  linear:").unwrap() + 1;
    assert_eq!(found[0].location, Location { line, column: 3 });
    assert!(render_human(&report).contains("note[rules.legacy-filters]"));

    // Alone, it leaves the report clean (exit 0).
    let mut only = report.clone();
    only.diagnostics.retain(|d| d.code == "rules.legacy-filters");
    let others = report.diagnostics.len() - only.diagnostics.len();
    assert_eq!(report.warnings + report.errors, others, "a note counts as neither: {report:?}");
    (only.warnings, only.errors) = (0, 0);
    assert!(only.is_clean());
}

#[test]
fn listing_leaves_the_older_linear_filters_and_an_edit_saves_them_as_a_rule() {
    let rig = Rig::new("older");
    std::fs::write(rig.file(), older_filters()).unwrap();
    let out = rig.run(&["list"]).unwrap();
    assert!(out.contains("Linear filters") && out.contains("Shelbi 0.17 and earlier don't read rules"), "{out}");
    assert_eq!(rig.text(), older_filters(), "reading writes nothing");

    let out = rig.run(&["add", "Bugs", "--label", "bug"]).unwrap();
    assert!(out.contains(OLDER_FILTERS_SAVED), "{out}");
    assert_eq!(rig.names(), ["Linear filters", "Bugs"]);
    let p = shelbi_state::load_project("proj").unwrap();
    assert!(!p.issue_tracker.has_legacy_filters() && rig.text().contains("team: ENG # engineering"), "{}", rig.text());

    let out = rig.run(&["off", "Bugs"]).unwrap();
    assert!(!out.contains(OLDER_FILTERS_SAVED), "said once: {out}");
}
