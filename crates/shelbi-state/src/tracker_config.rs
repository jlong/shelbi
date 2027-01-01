//! Write a project's `issue_tracker:` block: the one config edit behind
//! connecting a project to a tracker (`shelbi tracker linear connect`,
//! `shelbi tracker disconnect`, Settings' tracker page).
//!
//! The block lives in the project YAML that holds the shared settings: the
//! global `projects/<name>.yaml`, or an in-repo project's committed
//! `<repo>/.shelbi/project.yaml` (the tracker is a team decision, so it is
//! shared). The edit is comment-preserving ([`crate::yaml_edit::patch`]) and
//! leaves the connection written: one external tracker block at most, or none
//! for the file system. Keys this build doesn't know stay (a newer Shelbi's,
//! on a teammate's machine or a remote window's), but for the ones of a
//! connection that is replaced by another.

use std::path::PathBuf;

use shelbi_core::matching::BoardRule;
use shelbi_core::{Error, IssueTrackerBackend, IssueTrackerConfig, Result};

use crate::yaml_edit;

/// The project YAML whose `issue_tracker:` block [`write_issue_tracker`]
/// edits.
pub fn issue_tracker_file(project: &str) -> Result<PathBuf> {
    crate::workflow_config::project_config_file(project).map_err(|e| Error::Other(e.to_string()))
}

/// Make `tracker` of `project`'s `issue_tracker:` block (removing the key when
/// `tracker` is the file-system default), keeping every comment and key the
/// edit doesn't touch, and refusing a block this build can't read. `tracker` must validate. The project must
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
    let block = match map.get(&key) {
        Some(raw @ yaml_serde::Value::Mapping(_)) => edited(raw, tracker)
            .map_err(|e| Error::Other(format!("{}: issue_tracker: {e}", path.display())))?,
        _ => yaml_serde::to_value(tracker)?,
    };
    // The file system is the default: no block, unless it holds more.
    let bare = |block: &yaml_serde::Value| {
        block.as_mapping().is_none_or(|m| m.keys().all(|k| k.as_str() == Some("backend")))
    };
    if tracker.is_default() && bare(&block) {
        map.shift_remove(&key);
    } else {
        map.insert(key, block);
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

/// `raw` (the block as written) changed to mean `tracker`.
fn edited(raw: &yaml_serde::Value, tracker: &IssueTrackerConfig) -> Result<yaml_serde::Value> {
    let was: IssueTrackerConfig = yaml_serde::from_value(raw.clone())?;
    let now = yaml_serde::to_value(tracker)?;
    let mut block = yaml_edit::merge(raw, &yaml_serde::to_value(&was)?, &now, &[]);
    // Another repository or team is another connection: nothing in the old
    // one's block is about it.
    let same = |a: Option<&str>, b: Option<&str>| match (a, b) {
        (Some(a), Some(b)) => a.trim().eq_ignore_ascii_case(b.trim()),
        _ => true,
    };
    let repo = |c: &IssueTrackerConfig| c.github.as_ref().map(|g| g.repo.clone());
    let team = |c: &IssueTrackerConfig| c.linear.as_ref().map(|l| l.team.clone());
    let replaced = [
        ("github", !same(repo(&was).as_deref(), repo(tracker).as_deref())),
        ("linear", !same(team(&was).as_deref(), team(tracker).as_deref())),
    ];
    for (key, _) in replaced.into_iter().filter(|(_, replaced)| *replaced) {
        if let (Some(block), Some(now)) = (block.as_mapping_mut(), now.get(key)) {
            block.insert(key.into(), now.clone());
        }
    }
    Ok(block)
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

/// The rule list an edit starts from: the live backend's rules, Linear's
/// older filters among them ([`IssueTrackerConfig::effective_rules`]). Empty
/// when there is none, or the backend has no rules.
pub fn board_rules(cfg: &IssueTrackerConfig) -> Vec<BoardRule> {
    cfg.effective_rules()
}

/// Replace `project`'s board rules (in the live backend's block, see
/// [`rules_block`]) with `rules`, keeping every comment and key the edit
/// doesn't touch (plan §4.5). A rule that is still there keeps its text as the
/// user wrote it, comments above it included, except for what changed: each
/// new rule continues the old one with the same name (case-insensitive), or,
/// failing that, the old one at its index that nothing else continued (a
/// rename). An empty list removes the `rules` key. `rules` is the whole board,
/// so Linear's older `project` / `label` / `assignee` filters go: start from
/// [`board_rules`], which holds them. A list that changes nothing isn't
/// written, so those filters stay until the user edits the rules (Shelbi 0.17
/// and earlier read them and not `rules`). The project must still load
/// afterwards, else the old text is put back and the load error returned.
/// Returns the file written.
pub fn write_board_rules(project: &str, rules: &[BoardRule]) -> Result<PathBuf> {
    let project_cfg = crate::load_project(project)?;
    let block = rules_block(&project_cfg.issue_tracker)?;
    let path = issue_tracker_file(project)?;
    if board_rules(&project_cfg.issue_tracker) == rules {
        return Ok(path);
    }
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
    if block == "linear" {
        for filter in ["project", "label", "assignee"] {
            conn.shift_remove(yaml_serde::Value::String(filter.into()));
        }
    }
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

    /// A newer Shelbi's keys stay when this one saves the block, until the
    /// connection they are about is replaced.
    #[test]
    fn a_save_keeps_what_a_newer_shelbi_wrote_in_the_block() {
        let home = home();
        let file = home.path.join("projects/app.yaml");
        let newer = PROJECT
            .replace("    repo: acme/app\n", "    repo: acme/app\n    mirror: true\n")
            .replace("  refresh_secs: 60\n", "  refresh_secs: 60\n  webhooks: push\n");
        std::fs::write(&file, &newer).unwrap();
        let read = || crate::load_project("app").unwrap().issue_tracker;
        let text = || std::fs::read_to_string(&file).unwrap();

        write_issue_tracker("app", &IssueTrackerConfig { refresh_secs: Some(90), ..read() }).unwrap();
        assert_eq!(text(), newer.replace("refresh_secs: 60", "refresh_secs: 90"));

        // Another repository is another connection; the block's own key stays.
        let other = IssueTrackerConfig { github: Some(GithubConnection::for_repo("acme/web")), ..read() };
        write_issue_tracker("app", &other).unwrap();
        assert!(!text().contains("mirror") && text().contains("webhooks: push"), "{}", text());

        // A block this build can't read isn't written over.
        let odd = newer.replace("backend: github", "backend: hologram");
        std::fs::write(&file, &odd).unwrap();
        write_issue_tracker("app", &linear()).unwrap_err();
        assert_eq!(text(), odd);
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

    const LINEAR: &str = "issue_tracker:\n  backend: linear\n  linear:\n    team: ENG # engineering\n    label: shelbi # ours\n    assignee: me\n";

    fn with_linear(home: &Home, tracker: &str) -> PathBuf {
        let file = home.path.join("projects/app.yaml");
        let project = PROJECT.split_once("issue_tracker:").unwrap().0;
        std::fs::write(&file, format!("{project}{tracker}")).unwrap();
        file
    }

    #[test]
    fn editing_the_rules_saves_the_older_linear_filters_as_one() {
        let home = home();
        let file = with_linear(&home, LINEAR);
        let cfg = || crate::load_project("app").unwrap().issue_tracker;
        let read = || std::fs::read_to_string(&file).unwrap();
        let before = read();

        // Written back unchanged, it isn't an edit.
        write_board_rules("app", &board_rules(&cfg())).unwrap();
        assert_eq!(read(), before);

        let was = board_rules(&cfg());
        assert_eq!(was.len(), 1, "the filters read as a rule");
        let bugs: BoardRule = yaml_serde::from_str("name: Bugs\nmatch: { label: bug }\n").unwrap();
        write_board_rules("app", &[was[0].clone(), bugs.clone()]).unwrap();
        let text = read();
        assert!(text.contains("team: ENG # engineering"), "{text}");
        assert!(text.contains("command: claude"), "{text}");
        assert!(!cfg().has_legacy_filters(), "{text}");
        assert_eq!(cfg().effective_rules(), [was[0].clone(), bugs], "{text}");

        // Deleting the only rule takes the filters with it.
        with_linear(&home, LINEAR);
        write_board_rules("app", &[]).unwrap();
        assert_eq!(cfg().linear, Some(LinearConnection::for_team("ENG")), "{}", read());
    }

    #[test]
    fn editing_rules_beside_the_older_filters_keeps_each_rules_board() {
        let home = home();
        let file = with_linear(
            &home,
            &format!("{LINEAR}    rules:\n      # Broken things.\n      - name: Bugs\n        match: {{ label: bug }}\n"),
        );
        let cfg = || crate::load_project("app").unwrap().issue_tracker;
        let mut rules = board_rules(&cfg());
        let narrowed = rules[0].clone();
        rules.push(BoardRule::exclude("Private", shelbi_core::matching::Condition::default()));
        write_board_rules("app", &rules).unwrap();
        let text = std::fs::read_to_string(&file).unwrap();
        assert!(!cfg().has_legacy_filters() && text.contains("# Broken things."), "{text}");
        assert_eq!(cfg().effective_rules()[0], narrowed, "{text}");
    }
}
