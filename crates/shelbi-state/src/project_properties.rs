//! The project YAML's own settings, as Settings ▸ Project edits them: the
//! human label (`name:`), the icon (`icon:`), the repository (`github_url:`),
//! the default branch, where the repository is hosted (`git.host:`) and the two poll intervals.
//!
//! The values travel inside [`WorkflowConfig`](crate::workflow_config::WorkflowConfig),
//! which already reads and writes the project YAML (`default_workflow:`,
//! `orchestrator.awareness:`) through one hash-checked, comment-preserving
//! plan, on this machine or a far one. This module is the toolkit-free half:
//! reading [`Properties`] out of the YAML trees, checking them
//! ([`check`]), and patching only the keys that changed into the trees
//! ([`apply`]) for [`yaml_edit::patch`](crate::yaml_edit::patch) to write.
//!
//! Every one of them is a shared key ([`shelbi_core::SHARED_PROJECT_FIELDS`]),
//! so it lives in the project YAML: `projects/<id>.yaml` for a global
//! project, `<repo>/.shelbi/project.yaml` for an in-repo one. The page leaves
//! the user-local keys ([`shelbi_core::LOCAL_PROJECT_FIELDS`]) alone, the
//! project's `editor:` among them: nothing in Shelbi reads that key (an
//! editor opens with Settings ▸ General's), so the page doesn't offer it,
//! and a save keeps whatever the file has.
//!
//! `git.host:` is the exception: an in-repo project's `local.yaml` may hold it
//! too, saved there by the config upgrade ([`pin_git_host`]). The page shows
//! the one in effect (the project YAML's, else that one), and picking another
//! drops the `local.yaml` one, so the pick is what holds.
//!
//! ## Decisions
//!
//! - The label is `name:`. A project still on the deprecated `display_name:`
//!   shows that one (it wins at load); renaming writes `name:` and drops
//!   `display_name:`, so the file ends on the current spelling.
//! - An empty label or repository removes the key: the label falls back to
//!   the id.
//! - Removing the icon writes `icon: none`, not no key: the orchestrator looks
//!   for an icon in a project that never had one, and must not bring back one
//!   the user took away ([`shelbi_core::icon`]).
//! - Only keys whose value changed are written, so a project that leans on a
//!   default (no `workspace_poll_interval_secs:`) doesn't grow the key when
//!   something else is saved.

use shelbi_core::{GitHost, IconSetting, IssueTrackerBackend, IssueTrackerConfig};
use yaml_serde::{Mapping, Value};

/// The default `default_branch:` ([`shelbi_core::Project`]'s).
pub const DEFAULT_BRANCH: &str = "main";
/// The default `workspace_poll_interval_secs:`.
pub const DEFAULT_POLL_SECS: u64 = 5;
/// The default `github_reconcile_interval_secs:`.
pub const DEFAULT_RECONCILE_SECS: u64 = 900;
/// The fastest the orchestrator may poll its workspaces.
pub const MIN_POLL_SECS: u64 = 1;
/// The slowest poll the page accepts: an hour.
pub const MAX_POLL_SECS: u64 = 3_600;
/// The fastest GitHub reconcile pass (it shells out to `gh` per in-review
/// task); `0` turns the pass off.
pub const MIN_RECONCILE_SECS: u64 = 60;
/// The slowest reconcile pass the page accepts: a day.
pub const MAX_RECONCILE_SECS: u64 = 86_400;

/// The editable settings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Properties {
    /// `name:` (or the legacy `display_name:`); `None` shows the id.
    pub label: Option<String>,
    /// `icon:`; `None` when it was never set, or isn't an icon.
    pub icon: Option<IconSetting>,
    /// `github_url:`.
    pub github_url: Option<String>,
    pub default_branch: String,
    /// `git.host:`; `None` auto-detects from the repository's `origin`
    /// ([`crate::git_host`]).
    pub git_host: Option<GitHost>,
    pub workspace_poll_interval_secs: u64,
    pub github_reconcile_interval_secs: u64,
}

impl Default for Properties {
    fn default() -> Self {
        Properties {
            label: None,
            icon: None,
            github_url: None,
            default_branch: DEFAULT_BRANCH.into(),
            git_host: None,
            workspace_poll_interval_secs: DEFAULT_POLL_SECS,
            github_reconcile_interval_secs: DEFAULT_RECONCILE_SECS,
        }
    }
}

/// One of [`Properties`]' fields, to say which one a [`check`] refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Field {
    Label,
    GithubUrl,
    DefaultBranch,
    DefaultWorkflow,
    PollInterval,
    ReconcileInterval,
}

/// A refused value: which field, and why, for the user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Problem {
    pub field: Field,
    pub message: String,
}

/// The project's issue tracker, as the page summarizes it (it's changed
/// elsewhere).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IssueTracker {
    pub backend: IssueTrackerBackend,
    /// What the backend's connection names (`owner/repo`, a Jira project
    /// key, a Linear team), when it names one.
    pub target: Option<String>,
    /// The whole `issue_tracker:` block (Settings' tracker section seeds its
    /// choice from it: a Linear connection's filters too).
    pub config: IssueTrackerConfig,
    /// Why the block can't be read, when it can't: a newer Shelbi's, say. The
    /// fields above then say nothing about it.
    pub unreadable: Option<String>,
}

impl IssueTracker {
    /// The block to start an edit from, or why it can't be changed here. An
    /// edit over one this build can't read would drop what it doesn't know.
    pub fn editable(&self) -> Result<&IssueTrackerConfig, String> {
        match &self.unreadable {
            None => Ok(&self.config),
            Some(why) => Err(format!(
                "this Shelbi can't read its `issue_tracker:` ({why}). If a newer Shelbi wrote it, update this one to change it"
            )),
        }
    }

    /// `GitHub · jlong/shelbi`, `Files on disk`.
    pub fn summary(&self) -> String {
        let kind = match self.backend {
            IssueTrackerBackend::FileSystem => "Files on disk",
            IssueTrackerBackend::Github => "GitHub",
            IssueTrackerBackend::Jira => "Jira",
            IssueTrackerBackend::Linear => "Linear",
        };
        match &self.target {
            Some(t) => format!("{kind} · {t}"),
            None => kind.to_string(),
        }
    }
}

/// Read the settings out of the project YAML (`shared`). A key that's
/// missing or of the wrong type reads as its default. `git.host:` alone falls
/// back to `local`, an in-repo project's `local.yaml`, as at load
/// ([`shelbi_core::Project::from_split_yaml_str`]).
pub fn read(shared: &Value, local: Option<&Value>) -> Properties {
    let text = |key: &str| shared.get(key).and_then(Value::as_str).map(str::to_string);
    let secs = |key: &str, default: u64| shared.get(key).and_then(Value::as_u64).unwrap_or(default);
    Properties {
        label: text("display_name").or_else(|| text("name")),
        icon: shared.get("icon").and_then(|v| yaml_serde::from_value(v.clone()).ok()),
        github_url: text("github_url"),
        default_branch: text("default_branch").unwrap_or_else(|| DEFAULT_BRANCH.into()),
        git_host: git_host(shared).or_else(|| git_host(local?)),
        workspace_poll_interval_secs: secs("workspace_poll_interval_secs", DEFAULT_POLL_SECS),
        github_reconcile_interval_secs: secs("github_reconcile_interval_secs", DEFAULT_RECONCILE_SECS),
    }
}

/// The `git.host:` a project file's tree sets.
pub fn git_host(tree: &Value) -> Option<GitHost> {
    yaml_serde::from_value(tree.get("git")?.get("host")?.clone()).ok()
}

/// `text`, a project YAML or an in-repo project's `local.yaml`, with
/// `git.host:` set to `host` and the rest as it was, comments included. `None`
/// when it already sets one, or can't be edited.
pub fn pin_git_host(text: &str, host: GitHost) -> Option<String> {
    let mut tree = crate::yaml_edit::parse(text).ok()?;
    if tree.get("git").and_then(|git| git.get("host")).is_some_and(|host| !host.is_null()) {
        return None;
    }
    set_git_host(tree.as_mapping_mut()?, Some(host));
    Some(crate::yaml_edit::patch(text, &tree).ok()?.text)
}

/// `text`, an in-repo project's `local.yaml`, without its `git.host:`. `None`
/// when it has none.
pub(crate) fn unpin_git_host(text: &str) -> Result<Option<String>, crate::yaml_edit::PatchError> {
    let mut tree = crate::yaml_edit::parse(text)?;
    if tree.get("git").and_then(|git| git.get("host")).is_none() {
        return Ok(None);
    }
    if let Some(map) = tree.as_mapping_mut() {
        set_git_host(map, None);
    }
    Ok(Some(crate::yaml_edit::patch(text, &tree)?.text))
}

/// The project's issue tracker, from the project YAML.
pub fn issue_tracker(shared: &Value) -> IssueTracker {
    let read = shared
        .get("issue_tracker")
        .map_or(Ok(IssueTrackerConfig::default()), |v| yaml_serde::from_value::<IssueTrackerConfig>(v.clone()));
    let (config, unreadable) = match read {
        Ok(config) => (config, None),
        Err(e) => (IssueTrackerConfig::default(), Some(e.to_string())),
    };
    let target = match config.backend {
        IssueTrackerBackend::FileSystem => None,
        IssueTrackerBackend::Github => config.github.as_ref().map(|g| g.repo.clone()),
        IssueTrackerBackend::Jira => config.jira.as_ref().map(|j| j.project.clone()),
        IssueTrackerBackend::Linear => config.linear.as_ref().map(|l| l.team.clone()),
    }
    .filter(|t| !t.trim().is_empty());
    IssueTracker {
        backend: config.backend,
        target,
        config,
        unreadable,
    }
}

/// Every value [`apply`] would refuse, field by field. Empty when they can
/// be saved.
pub fn check(p: &Properties) -> Vec<Problem> {
    let mut out = Vec::new();
    let mut refuse = |field, message: String| out.push(Problem { field, message });
    let one_line = |s: &Option<String>| s.as_deref().is_some_and(|s| s.contains(['\n', '\r']));
    if one_line(&p.label) {
        refuse(Field::Label, "The name must be one line.".into());
    }
    if let Some(url) = &p.github_url {
        if url.chars().any(char::is_whitespace) {
            refuse(Field::GithubUrl, "The repository URL can't contain spaces.".into());
        }
    }
    if let Err(e) = check_branch(&p.default_branch) {
        refuse(Field::DefaultBranch, e);
    }
    let poll = p.workspace_poll_interval_secs;
    if !(MIN_POLL_SECS..=MAX_POLL_SECS).contains(&poll) {
        refuse(
            Field::PollInterval,
            format!("Use {MIN_POLL_SECS} to {MAX_POLL_SECS} seconds."),
        );
    }
    let reconcile = p.github_reconcile_interval_secs;
    if reconcile != 0 && !(MIN_RECONCILE_SECS..=MAX_RECONCILE_SECS).contains(&reconcile) {
        refuse(
            Field::ReconcileInterval,
            format!("Use {MIN_RECONCILE_SECS} to {MAX_RECONCILE_SECS} seconds, or 0 to turn it off."),
        );
    }
    out
}

/// Whether git would take `name` as a branch name (the parts of
/// `git check-ref-format --branch` a typo trips).
fn check_branch(name: &str) -> Result<(), String> {
    if name.is_empty() {
        return Err("Name the default branch.".into());
    }
    let bad = name.starts_with(['-', '/', '.'])
        || name.ends_with(['/', '.'])
        || name.ends_with(".lock")
        || name.contains("..")
        || name.contains("//")
        || name.contains("@{")
        || name.chars().any(|c| c.is_whitespace() || c.is_control() || "~^:?*[\\".contains(c));
    if bad {
        return Err(format!("`{name}` isn't a valid branch name."));
    }
    Ok(())
}

/// Write the fields that differ between `before` (as loaded) and `after`
/// into `shared`, the project YAML's tree. Every other key, `editor:` among
/// them, is left as it is. Returns whether the tree changed.
pub fn apply(shared: &mut Mapping, before: &Properties, after: &Properties) -> bool {
    let mut shared_changed = false;
    let set = |map: &mut Mapping, key: &str, value: Option<Value>| match value {
        Some(v) => {
            map.insert(key.into(), v);
        }
        None => {
            map.remove(key);
        }
    };
    if before.label != after.label {
        shared.remove("display_name");
        set(shared, "name", after.label.clone().map(Value::from));
        shared_changed = true;
    }
    if before.icon != after.icon {
        // Its own paths and nothing else: it always writes.
        set(shared, "icon", after.icon.as_ref().and_then(|icon| yaml_serde::to_value(icon).ok()));
        shared_changed = true;
    }
    if before.github_url != after.github_url {
        set(shared, "github_url", after.github_url.clone().map(Value::from));
        shared_changed = true;
    }
    if before.default_branch != after.default_branch {
        set(shared, "default_branch", Some(after.default_branch.clone().into()));
        shared_changed = true;
    }
    if before.git_host != after.git_host {
        set_git_host(shared, after.git_host);
        shared_changed = true;
    }
    if before.workspace_poll_interval_secs != after.workspace_poll_interval_secs {
        set(
            shared,
            "workspace_poll_interval_secs",
            Some(after.workspace_poll_interval_secs.into()),
        );
        shared_changed = true;
    }
    if before.github_reconcile_interval_secs != after.github_reconcile_interval_secs {
        set(
            shared,
            "github_reconcile_interval_secs",
            Some(after.github_reconcile_interval_secs.into()),
        );
        shared_changed = true;
    }
    shared_changed
}

/// Set (or, for `None`, remove) `git.host` in `shared`, keeping the `git:`
/// block's other keys. A `git:` block left empty goes too.
fn set_git_host(shared: &mut Mapping, host: Option<GitHost>) {
    let mut git = match shared.get("git") {
        Some(Value::Mapping(m)) => m.clone(),
        _ => Mapping::new(),
    };
    match host {
        Some(h) => {
            git.insert("host".into(), Value::from(h.as_str()));
        }
        None => {
            git.remove("host");
        }
    }
    if git.is_empty() {
        shared.remove("git");
    } else {
        shared.insert("git".into(), Value::Mapping(git));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn yaml(text: &str) -> Value {
        crate::yaml_edit::parse(text).unwrap()
    }

    #[test]
    fn missing_keys_read_as_their_defaults() {
        let p = read(&yaml("repo: /tmp/x\n"), None);
        assert_eq!(p, Properties::default());
        let p = read(
            &yaml(
                "name: Shelbi\ndisplay_name: Old\ngithub_url: git@github.com:a/b.git\n\
                 default_branch: trunk\neditor: zed\nworkspace_poll_interval_secs: 9\n\
                 github_reconcile_interval_secs: 0\n",
            ),
            None,
        );
        assert_eq!(p.label.as_deref(), Some("Old"), "the legacy key wins, as at load");
        assert_eq!(p.github_url.as_deref(), Some("git@github.com:a/b.git"));
        assert_eq!(p.default_branch, "trunk");
        assert_eq!((p.workspace_poll_interval_secs, p.github_reconcile_interval_secs), (9, 0));
    }

    #[test]
    fn the_machines_own_host_shows_until_the_project_says_one() {
        let local = yaml("repo: x\ngit:\n  host: github\n");
        let host = |shared: &str| read(&yaml(shared), Some(&local)).git_host;
        assert_eq!(host("name: x\n"), Some(GitHost::Github));
        assert_eq!(host("git:\n  host: local\n"), Some(GitHost::Local));
    }

    #[test]
    fn a_pinned_host_keeps_the_rest_of_the_file_and_never_replaces_one() {
        let pinned = |text| pin_git_host(text, GitHost::Github);
        assert_eq!(
            pinned("# Mine.\nrepo: x # here\n").unwrap(),
            "# Mine.\nrepo: x # here\ngit:\n  host: github\n"
        );
        let beside = pinned("git:\n  # Trunk.\n  base_branch: trunk\nrepo: x\n").unwrap();
        assert!(beside.contains("  # Trunk.\n  base_branch: trunk\n  host: github\n"), "{beside}");
        assert_eq!(pinned("git:\n  host: local\n"), None);

        assert_eq!(
            unpin_git_host("# Mine.\nrepo: x # here\ngit:\n  host: github\n").unwrap().unwrap(),
            "# Mine.\nrepo: x # here\n"
        );
        assert_eq!(unpin_git_host("repo: x\n").unwrap(), None);
    }

    #[test]
    fn the_issue_tracker_summarizes_its_backend_and_target() {
        assert_eq!(issue_tracker(&yaml("repo: x\n")).summary(), "Files on disk");
        let gh = issue_tracker(&yaml("issue_tracker:\n  backend: github\n  github:\n    repo: jlong/shelbi\n"));
        assert_eq!(gh.summary(), "GitHub · jlong/shelbi");
        let linear = issue_tracker(&yaml("issue_tracker:\n  backend: linear\n"));
        assert_eq!(linear.summary(), "Linear");
    }

    #[test]
    fn check_refuses_each_bad_field() {
        assert!(check(&Properties::default()).is_empty());
        let bad = Properties {
            label: Some("a\nb".into()),
            icon: None,
            github_url: Some("git@x .git".into()),
            default_branch: "feature..x".into(),
            git_host: None,
            workspace_poll_interval_secs: 0,
            github_reconcile_interval_secs: 30,
        };
        let fields: Vec<Field> = check(&bad).iter().map(|p| p.field).collect();
        assert_eq!(
            fields,
            [
                Field::Label,
                Field::GithubUrl,
                Field::DefaultBranch,
                Field::PollInterval,
                Field::ReconcileInterval
            ]
        );
        for ok in ["main", "release/1.2", "trunk_2"] {
            assert!(check_branch(ok).is_ok(), "{ok}");
        }
        for bad in ["", "-x", "a b", "x.lock", "a/", "a~1", "a//b"] {
            assert!(check_branch(bad).is_err(), "{bad}");
        }
        let off = Properties {
            github_reconcile_interval_secs: 0,
            ..Properties::default()
        };
        assert!(check(&off).is_empty(), "0 turns the reconcile pass off");
    }

    #[test]
    fn apply_writes_only_what_changed_and_keeps_the_editor() {
        let before = read(&yaml("display_name: Old\neditor: vim\n"), None);
        let mut shared = yaml("display_name: Old\neditor: vim\n").as_mapping().unwrap().clone();
        let after = Properties {
            label: Some("New".into()),
            ..before.clone()
        };
        assert!(apply(&mut shared, &before, &after));
        assert_eq!(
            Value::Mapping(shared),
            yaml("editor: vim\nname: New\n"),
            "display_name gives way to name; editor: is left alone"
        );

        // An icon is written as it's spelled by hand, and removing one says so.
        use shelbi_core::{IconSetting, ProjectIcon};
        let pair = ProjectIcon { light: "a.png".into(), dark: Some("b.png".into()) };
        let mut shared = yaml("editor: vim\n").as_mapping().unwrap().clone();
        let mut now = read(&Value::Mapping(shared.clone()), None);
        for (icon, written) in [
            (IconSetting::Icon(ProjectIcon::new("a.png")), "editor: vim\nicon: a.png\n"),
            (IconSetting::Icon(pair), "editor: vim\nicon:\n  light: a.png\n  dark: b.png\n"),
            (IconSetting::Removed, "editor: vim\nicon: none\n"),
        ] {
            let after = Properties { icon: Some(icon), ..now.clone() };
            assert!(apply(&mut shared, &now, &after));
            assert_eq!(Value::Mapping(shared.clone()), yaml(written));
            now = read(&Value::Mapping(shared.clone()), None);
            assert_eq!(now, after);
        }

        // The host goes in the `git:` block beside its other keys, and
        // automatic removes it (and a block left empty).
        let text = "git:\n  merge_strategy: merge\n";
        let before = read(&yaml(text), None);
        assert_eq!(before.git_host, None);
        let mut shared = yaml(text).as_mapping().unwrap().clone();
        let local = Properties { git_host: Some(GitHost::Local), ..before.clone() };
        assert!(apply(&mut shared, &before, &local));
        assert_eq!(
            Value::Mapping(shared.clone()),
            yaml("git:\n  merge_strategy: merge\n  host: local\n")
        );
        assert_eq!(read(&Value::Mapping(shared.clone()), None).git_host, Some(GitHost::Local));
        let no_git = Properties { git_host: Some(GitHost::NoGit), ..before.clone() };
        let mut none = yaml(text).as_mapping().unwrap().clone();
        assert!(apply(&mut none, &before, &no_git));
        assert_eq!(Value::Mapping(none.clone()), yaml("git:\n  merge_strategy: merge\n  host: none\n"));
        assert_eq!(read(&Value::Mapping(none), None).git_host, Some(GitHost::NoGit));
        let mut bare = yaml("git:\n  host: github\n").as_mapping().unwrap().clone();
        let github = read(&Value::Mapping(bare.clone()), None);
        assert_eq!(github.git_host, Some(GitHost::Github));
        assert!(apply(&mut bare, &github, &Properties { git_host: None, ..github.clone() }));
        assert!(bare.is_empty(), "an emptied git: block goes");

        // Nothing changed: nothing is written, defaults included.
        let mut shared = Mapping::new();
        assert!(!apply(&mut shared, &Properties::default(), &Properties::default()));
        assert!(shared.is_empty(), "defaults aren't written");
    }
}
