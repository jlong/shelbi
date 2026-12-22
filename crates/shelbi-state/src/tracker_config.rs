//! Write a project's `issue_tracker:` block: the one config edit behind
//! connecting a project to a tracker (`shelbi tracker linear connect`,
//! `shelbi tracker disconnect`, Settings' tracker page).
//!
//! The block lives in the project YAML that holds the shared settings: the
//! global `projects/<name>.yaml`, or an in-repo project's committed
//! `<repo>/.shelbi/project.yaml` (the tracker is a team decision, so it is
//! shared). The edit is comment-preserving ([`crate::yaml_edit::patch`]) and
//! replaces the whole block, so the file is left with exactly the
//! connection written: one external tracker block at most, or none for the
//! file system.

use std::path::PathBuf;

use shelbi_core::matching::BoardRule;
use shelbi_core::{Error, IssueTrackerBackend, IssueTrackerConfig, Result};

use crate::yaml_edit;

/// The project YAML whose `issue_tracker:` block [`write_issue_tracker`]
/// edits.
pub fn issue_tracker_file(project: &str) -> Result<PathBuf> {
    crate::workflow_config::project_config_file(project).map_err(|e| Error::Other(e.to_string()))
}

/// Replace `project`'s `issue_tracker:` block with `tracker` (removing the
/// key when `tracker` is the file-system default), keeping every comment and
/// key the edit doesn't touch. `tracker` must validate. The project must
/// still load afterwards; when it doesn't, the old text is put back and the
/// load error is returned. Returns the file written.
pub fn write_issue_tracker(project: &str, tracker: &IssueTrackerConfig) -> Result<PathBuf> {
    tracker.validate()?;
    let path = issue_tracker_file(project)?;
    let old = std::fs::read_to_string(&path)
        .map_err(|e| Error::Other(format!("reading {}: {e}", path.display())))?;
    let mut tree = yaml_edit::parse(&old)
        .map_err(|e| Error::Other(format!("{}: {e}", path.display())))?;
    let Some(map) = tree.as_mapping_mut() else {
        return Err(Error::Other(format!("{} is not a YAML mapping", path.display())));
    };
    let key = yaml_serde::Value::String("issue_tracker".into());
    if tracker.is_default() {
        map.shift_remove(&key);
    } else {
        map.insert(key, yaml_serde::to_value(tracker)?);
    }
    let patched = yaml_edit::patch(&old, &tree)
        .map_err(|e| Error::Other(format!("{}: {e}", path.display())))?;
    if patched.text == old {
        return Ok(path);
    }
    crate::atomic_write(&path, patched.text.as_bytes())?;
    if let Err(e) = crate::load_project(project) {
        let _ = crate::atomic_write(&path, old.as_bytes());
        return Err(Error::Other(format!(
            "the new issue_tracker block left the project unloadable, so it was not kept: {e}"
        )));
    }
    Ok(path)
}

/// The connection block a project's board rules are written to: the live
/// backend's (`issue_tracker.github` or `issue_tracker.linear`, decision U1).
/// Any other backend has no rules.
pub fn rules_block(cfg: &IssueTrackerConfig) -> Result<&'static str> {
    match cfg.backend {
        IssueTrackerBackend::Github if cfg.github.is_some() => Ok("github"),
        IssueTrackerBackend::Linear if cfg.linear.is_some() => Ok("linear"),
        IssueTrackerBackend::Github | IssueTrackerBackend::Linear => Err(Error::Other(format!(
            "issue_tracker.{} is missing; connect the tracker first",
            cfg.backend
        ))),
        other => Err(Error::Other(format!(
            "board rules choose which GitHub or Linear issues are on the board; this project's \
             board is {other}, so it has none (connect a tracker with `shelbi tracker`)"
        ))),
    }
}

/// The rule list in effect as written: the live backend's block's `rules`
/// (empty when there is none, or the backend has no rules).
pub fn board_rules(cfg: &IssueTrackerConfig) -> Vec<BoardRule> {
    match cfg.backend {
        IssueTrackerBackend::Github => cfg.github.as_ref().map(|g| g.rules.clone()).unwrap_or_default(),
        IssueTrackerBackend::Linear => cfg.linear.as_ref().map(|l| l.rules.clone()).unwrap_or_default(),
        _ => Vec::new(),
    }
}

/// Replace `project`'s board rules (in the live backend's block, see
/// [`rules_block`]) with `rules`, keeping every comment and key the edit
/// doesn't touch (plan §4.5). A rule that is still there keeps its text as the
/// user wrote it, comments above it included, except for what changed: each
/// new rule continues the old one with the same name (case-insensitive), or,
/// failing that, the old one at its index that nothing else continued (a
/// rename). An empty list removes the `rules` key. The project must still
/// load afterwards, else the old text is put back and the load error returned.
/// Returns the file written.
pub fn write_board_rules(project: &str, rules: &[BoardRule]) -> Result<PathBuf> {
    let project_cfg = crate::load_project(project)?;
    let block = rules_block(&project_cfg.issue_tracker)?;
    let path = issue_tracker_file(project)?;
    let old = std::fs::read_to_string(&path)
        .map_err(|e| Error::Other(format!("reading {}: {e}", path.display())))?;
    let mut tree =
        yaml_edit::parse(&old).map_err(|e| Error::Other(format!("{}: {e}", path.display())))?;
    let conn = tree
        .get_mut("issue_tracker")
        .and_then(|t| t.get_mut(block))
        .and_then(yaml_serde::Value::as_mapping_mut)
        .ok_or_else(|| {
            Error::Other(format!("{} has no issue_tracker.{block} block", path.display()))
        })?;
    let key = yaml_serde::Value::String("rules".into());
    let raw: Vec<yaml_serde::Value> = conn
        .get(&key)
        .and_then(yaml_serde::Value::as_sequence)
        .cloned()
        .unwrap_or_default();
    let old_rules: Vec<BoardRule> = yaml_serde::from_value(yaml_serde::Value::Sequence(raw.clone()))
        .map_err(|e| Error::Other(format!("{}: issue_tracker.{block}.rules: {e}", path.display())))?;
    if rules.is_empty() {
        conn.shift_remove(&key);
    } else {
        let pairs = continue_rules(&old_rules, rules);
        let mut items = Vec::with_capacity(rules.len());
        for (rule, from) in rules.iter().zip(pairs) {
            let new = yaml_serde::to_value(rule)?;
            items.push(match from {
                Some(j) if j < raw.len() => {
                    let base = yaml_serde::to_value(&old_rules[j])?;
                    yaml_edit::merge(&raw[j], &base, &new, &[])
                }
                _ => new,
            });
        }
        conn.insert(key, yaml_serde::Value::Sequence(items));
    }
    let patched =
        yaml_edit::patch(&old, &tree).map_err(|e| Error::Other(format!("{}: {e}", path.display())))?;
    if patched.text == old {
        return Ok(path);
    }
    crate::atomic_write(&path, patched.text.as_bytes())?;
    if let Err(e) = crate::load_project(project) {
        let _ = crate::atomic_write(&path, old.as_bytes());
        return Err(Error::Other(format!(
            "the new board rules left the project unloadable, so they were not kept: {e}"
        )));
    }
    Ok(path)
}

/// For each rule of `new`, the rule of `old` it continues: the unused one
/// with the same name (case-insensitive), else the unused one at its index.
fn continue_rules(old: &[BoardRule], new: &[BoardRule]) -> Vec<Option<usize>> {
    let mut used = vec![false; old.len()];
    let mut pairs: Vec<Option<usize>> = new
        .iter()
        .map(|n| {
            let j = (0..old.len())
                .find(|&j| !used[j] && old[j].name.trim().eq_ignore_ascii_case(n.name.trim()))?;
            used[j] = true;
            Some(j)
        })
        .collect();
    for (i, pair) in pairs.iter_mut().enumerate() {
        if pair.is_none() && i < old.len() && !used[i] {
            used[i] = true;
            *pair = Some(i);
        }
    }
    pairs
}

/// What a project YAML's Linear block says about the legacy filters
/// (`project`, `label`, `assignee`) the board rules replace (the user's
/// decision U8).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LegacyLinearFilters {
    /// None set (or no Linear block): nothing to migrate.
    None,
    /// Set, with no `rules`: [`migrate_legacy_linear_filters`] writes them as
    /// one rule with the same board.
    Migratable,
    /// Set beside `rules`: they narrow every include rule, and folding them
    /// in rewrites the user's rules, so it is left to judgment.
    WithRules,
}

/// The Linear connection in a project YAML's `issue_tracker.linear` block.
fn linear_block(text: &str) -> Option<shelbi_core::LinearConnection> {
    let value: yaml_serde::Value = yaml_serde::from_str(text).ok()?;
    let block = value.get("issue_tracker")?.get("linear")?;
    yaml_serde::from_value(block.clone()).ok()
}

/// Whether `text` (a project YAML) still has the legacy Linear filters.
pub fn legacy_linear_filters(text: &str) -> LegacyLinearFilters {
    match linear_block(text) {
        Some(conn) if conn.has_legacy_filters() && conn.rules.is_empty() => LegacyLinearFilters::Migratable,
        Some(conn) if conn.has_legacy_filters() => LegacyLinearFilters::WithRules,
        _ => LegacyLinearFilters::None,
    }
}

/// `text` (a project YAML) with its Linear block's legacy filters written as
/// the one board rule they always meant ([`LinearConnection::with_legacy_as_rules`]):
/// the same issues on the board, the same new-issue fields. Comment-preserving;
/// `None` when there is nothing to migrate ([`LegacyLinearFilters::Migratable`]
/// only) or the file can't be edited.
///
/// [`LinearConnection::with_legacy_as_rules`]: shelbi_core::LinearConnection::with_legacy_as_rules
pub fn migrate_legacy_linear_filters(text: &str) -> Option<String> {
    if legacy_linear_filters(text) != LegacyLinearFilters::Migratable {
        return None;
    }
    let migrated = linear_block(text)?.with_legacy_as_rules()?;
    let mut tree = yaml_edit::parse(text).ok()?;
    let block = tree.get_mut("issue_tracker")?.get_mut("linear")?.as_mapping_mut()?;
    for key in ["project", "label", "assignee"] {
        block.shift_remove(yaml_serde::Value::String(key.into()));
    }
    block.insert(yaml_serde::Value::String("rules".into()), yaml_serde::to_value(&migrated.rules).ok()?);
    let patched = yaml_edit::patch(text, &tree).ok()?;
    (patched.text != text).then_some(patched.text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use shelbi_core::{GithubConnection, LinearConnection};

    struct Home {
        path: PathBuf,
        _guard: std::sync::MutexGuard<'static, ()>,
    }

    impl Drop for Home {
        fn drop(&mut self) {
            std::env::remove_var("SHELBI_HOME");
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }

    fn home() -> Home {
        let guard = crate::test_lock::LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let path = std::env::temp_dir().join(format!(
            "shelbi-tracker-config-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(path.join("projects")).unwrap();
        std::env::set_var("SHELBI_HOME", &path);
        Home { path, _guard: guard }
    }

    const PROJECT: &str = "\
# The app's project.
name: app
repo: /tmp/app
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
    work_dir: /tmp/app
workspaces: []
issue_tracker:
  backend: github
  # where the cards live
  github:
    repo: acme/app
  refresh_secs: 60
";

    fn linear() -> IssueTrackerConfig {
        IssueTrackerConfig {
            backend: IssueTrackerBackend::Linear,
            linear: Some(LinearConnection {
                team: "ENG".into(),
                label: Some("shelbi".into()),
                ..LinearConnection::default()
            }),
            refresh_secs: Some(60),
            ..IssueTrackerConfig::default()
        }
    }

    #[test]
    fn the_block_is_replaced_whole_and_comments_survive() {
        let home = home();
        let file = home.path.join("projects/app.yaml");
        std::fs::write(&file, PROJECT).unwrap();

        assert_eq!(write_issue_tracker("app", &linear()).unwrap(), file);
        let text = std::fs::read_to_string(&file).unwrap();
        assert!(text.starts_with("# The app's project.\n"), "{text}");
        assert!(text.contains("runner: claude # the house runner"), "{text}");
        assert!(!text.contains("github:"), "the old block is gone:\n{text}");
        let p = crate::load_project("app").unwrap();
        assert_eq!(p.issue_tracker, linear());
        assert_eq!(p.issue_tracker.connection_blocks(), vec!["linear"]);

        let github = IssueTrackerConfig {
            backend: IssueTrackerBackend::Github,
            github: Some(GithubConnection::for_repo("acme/web")),
            ..IssueTrackerConfig::default()
        };
        write_issue_tracker("app", &github).unwrap();
        let p = crate::load_project("app").unwrap();
        assert_eq!(p.issue_tracker.connection_blocks(), vec!["github"]);

        // The file system is the default: no block at all.
        write_issue_tracker("app", &IssueTrackerConfig::default()).unwrap();
        let text = std::fs::read_to_string(&file).unwrap();
        assert!(!text.contains("issue_tracker"), "{text}");
        assert!(text.contains("runner: claude # the house runner"), "{text}");
        assert!(crate::load_project("app").unwrap().issue_tracker.is_default());
    }

    #[test]
    fn an_invalid_block_is_refused_before_anything_is_written() {
        let home = home();
        let file = home.path.join("projects/app.yaml");
        std::fs::write(&file, PROJECT).unwrap();
        let bad = IssueTrackerConfig {
            backend: IssueTrackerBackend::Linear,
            linear: Some(LinearConnection::default()),
            ..IssueTrackerConfig::default()
        };
        let err = write_issue_tracker("app", &bad).unwrap_err().to_string();
        assert!(err.contains("issue_tracker.linear.team is required"), "{err}");
        assert_eq!(std::fs::read_to_string(&file).unwrap(), PROJECT);
    }

    /// A hand-written project file with comments everywhere the rules edits
    /// could disturb them.
    const RULED: &str = "\
# The app's project.
name: app
repo: /tmp/app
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
    work_dir: /tmp/app
workspaces: []
issue_tracker:
  backend: github
  # where the cards live
  github:
    repo: acme/app
    # Board rules: what's on the board.
    rules:
      # Everything assigned to me, except wontfix.
      - name: My work
        match:
          assignee: me # the token's login
          label: { none: [wontfix] }
      # Triage queue.
      - name: Triage
        match: { assignee: unassigned, label: [needs-triage] }
        agent_rules: { require_review: true } # never auto-start
      # Hide private issues.
      - name: Private
        exclude: true
        match:
          label: private
  refresh_secs: 60 # poll every minute
";

    fn rules_now() -> Vec<String> {
        board_rules(&crate::load_project("app").unwrap().issue_tracker)
            .into_iter()
            .map(|r| r.name)
            .collect()
    }

    /// Every comment of [`RULED`] except those in `gone`.
    fn assert_comments_kept(text: &str, gone: &[&str]) {
        for line in RULED.lines() {
            let Some(at) = line.find('#') else { continue };
            let comment = &line[at..];
            if gone.iter().any(|g| comment.contains(g)) {
                assert!(!text.contains(comment), "`{comment}` should have gone:\n{text}");
            } else {
                assert!(text.contains(comment), "lost `{comment}`:\n{text}");
            }
        }
    }

    #[test]
    fn rules_edits_round_trip_a_hand_commented_file() {
        use shelbi_core::matching::{
            add_rule, copy_rule, move_rule, remove_rule, rename_rule, set_rule_enabled, Condition, Field,
            FieldCondition, RulePosition, Value,
        };
        let home = home();
        let file = home.path.join("projects/app.yaml");
        std::fs::write(&file, RULED).unwrap();
        let read = || std::fs::read_to_string(&file).unwrap();
        let rules = || board_rules(&crate::load_project("app").unwrap().issue_tracker);

        // add
        let bugs =
            BoardRule::include("Bugs", Condition::field(FieldCondition::any_of(Field::Label, [Value::name("bug")])));
        write_board_rules("app", &add_rule(&rules(), bugs, &RulePosition::After("Triage".into())).unwrap()).unwrap();
        assert_eq!(rules_now(), ["My work", "Triage", "Bugs", "Private"]);
        assert_comments_kept(&read(), &[]);
        // Untouched rules keep their hand-written form.
        assert!(read().contains("match: { assignee: unassigned, label: [needs-triage] }"), "{}", read());

        // mv
        write_board_rules("app", &move_rule(&rules(), "Private", &RulePosition::First).unwrap()).unwrap();
        assert_eq!(rules_now(), ["Private", "My work", "Triage", "Bugs"]);
        assert_comments_kept(&read(), &[]);
        let text = read();
        assert!(
            text.find("# Hide private issues.").unwrap() < text.find("# Everything assigned to me").unwrap(),
            "a moved rule takes its comment along:\n{text}"
        );

        // off
        write_board_rules("app", &set_rule_enabled(&rules(), "Triage", false).unwrap()).unwrap();
        assert!(!rules()[2].enabled);
        assert_comments_kept(&read(), &[]);
        assert!(read().contains("match: { assignee: unassigned, label: [needs-triage] }"), "{}", read());

        // cp
        write_board_rules("app", &copy_rule(&rules(), "My work", "My work (copy)").unwrap()).unwrap();
        assert_eq!(rules_now(), ["Private", "My work", "My work (copy)", "Triage", "Bugs"]);
        assert_comments_kept(&read(), &[]);

        // rename
        write_board_rules("app", &rename_rule(&rules(), "Triage", "Needs triage").unwrap()).unwrap();
        assert_eq!(rules_now(), ["Private", "My work", "My work (copy)", "Needs triage", "Bugs"]);
        assert_comments_kept(&read(), &[]);
        assert!(read().contains("agent_rules: { require_review: true } # never auto-start"), "{}", read());

        // rm: only the removed rule's own comment goes.
        write_board_rules("app", &remove_rule(&rules(), "Private").unwrap()).unwrap();
        assert_eq!(rules_now(), ["My work", "My work (copy)", "Needs triage", "Bugs"]);
        assert_comments_kept(&read(), &["# Hide private issues."]);

        // Removing every rule drops the key and keeps the rest.
        write_board_rules("app", &[]).unwrap();
        let text = read();
        assert!(!text.contains("rules:"), "{text}");
        assert!(text.contains("refresh_secs: 60 # poll every minute"), "{text}");
        assert!(text.contains("# where the cards live"), "{text}");
    }

    #[test]
    fn rules_need_a_tracker_with_rules() {
        let home = home();
        let file = home.path.join("projects/app.yaml");
        std::fs::write(&file, PROJECT.replace("  backend: github\n", "  backend: file_system\n")).unwrap();
        let err = write_board_rules("app", &[]).unwrap_err().to_string();
        assert!(err.contains("connect a tracker"), "{err}");
    }

    const LEGACY: &str = "name: p\n# The tracker.\nissue_tracker:\n  backend: linear\n  linear:\n    team: ENG  # engineering\n    project: Shelbi\n    label: shelbi\n    assignee: me\nworkspaces: 2\n";

    #[test]
    fn legacy_linear_filters_migrate_to_one_rule_with_the_same_board() {
        assert_eq!(legacy_linear_filters(LEGACY), LegacyLinearFilters::Migratable);
        let out = migrate_legacy_linear_filters(LEGACY).unwrap();
        // Comments and the keys around the block survive.
        assert!(out.contains("# The tracker."), "{out}");
        assert!(out.contains("team: ENG  # engineering"), "{out}");
        assert!(out.contains("workspaces: 2"), "{out}");
        assert!(!out.contains("\n    project: Shelbi"), "{out}");
        let before = linear_block(LEGACY).unwrap();
        let after = linear_block(&out).unwrap();
        assert!(!after.has_legacy_filters());
        assert_eq!(after.effective_rules(), before.effective_rules(), "{out}");
        // Already migrated: nothing to do.
        assert_eq!(legacy_linear_filters(&out), LegacyLinearFilters::None);
        assert_eq!(migrate_legacy_linear_filters(&out), None);
    }

    #[test]
    fn legacy_filters_beside_rules_or_none_at_all_are_left_alone() {
        let both = "issue_tracker:\n  backend: linear\n  linear:\n    team: ENG\n    label: shelbi\n    rules:\n      - name: Bugs\n        match:\n          label: bug\n";
        assert_eq!(legacy_linear_filters(both), LegacyLinearFilters::WithRules);
        assert_eq!(migrate_legacy_linear_filters(both), None);
        let none = "issue_tracker:\n  backend: linear\n  linear:\n    team: ENG\n";
        assert_eq!(legacy_linear_filters(none), LegacyLinearFilters::None);
        assert_eq!(legacy_linear_filters("name: p\n"), LegacyLinearFilters::None);
    }
}
