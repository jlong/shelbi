//! Where a project's changelog is stored: the optional `changelog:` block of
//! the project YAML, the changelog's twin of the `docs:` block
//! ([`crate::docs`]).
//!
//! ```yaml
//! changelog:
//!   source: branch          # branch | folder | state
//!   branch: docs/changelog  # source: branch
//!   path: changelog         # source: folder (relative to the repo root)
//! ```
//!
//! - **`branch`** (what setup picks unless told otherwise): an orphan branch,
//!   [`DEFAULT_CHANGELOG_BRANCH`] unless set, checked out by the hub as its
//!   own worktree and synced like the docs' branch.
//! - **`folder`**: a folder of the main repo, [`DEFAULT_CHANGELOG_PATH`]
//!   unless set. Entries land on the rolling [`CHANGELOG_EDIT_BRANCH`], with
//!   one rolling PR, like folder-mode docs.
//! - **`state`**: Shelbi's project state folder,
//!   `~/.shelbi/projects/<name>/changelog/`, on this machine only.
//!
//! A project with no block has no changelog until one is set up (`shelbi
//! changelog init`, or the Changelog page's set-up screen), except a project
//! that already has entries in its state folder: that one counts as `state`,
//! as it was before the block existed.
//!
//! The block never fails the project's load: one that doesn't parse (an
//! unknown `source:`) reads as no block ([`lenient`]), and a branch or path
//! [`ChangelogConfig::validate`] refuses is only refused where the changelog
//! is set up. `shelbi config lint` reports both.

use serde::{Deserialize, Deserializer, Serialize};

/// The orphan branch a `branch`-mode changelog uses when the block names
/// none.
pub const DEFAULT_CHANGELOG_BRANCH: &str = "docs/changelog";

/// The repo folder a `folder`-mode changelog uses when the block names none.
pub const DEFAULT_CHANGELOG_PATH: &str = "changelog";

/// The rolling branch a `folder`-mode changelog's entries are committed to.
pub const CHANGELOG_EDIT_BRANCH: &str = "shelbi/changelog";

/// A project's `changelog:` block.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ChangelogConfig {
    #[serde(default)]
    pub source: ChangelogSource,
    /// The orphan branch (`source: branch`). `None` is
    /// [`DEFAULT_CHANGELOG_BRANCH`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// The repo folder (`source: folder`), relative to the repo root.
    /// `None` is [`DEFAULT_CHANGELOG_PATH`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
}

impl ChangelogConfig {
    /// A block of `source` with its defaults.
    pub fn of(source: ChangelogSource) -> Self {
        Self {
            source,
            ..Self::default()
        }
    }

    /// The block in `state` mode: where every changelog lived before the
    /// block existed.
    pub fn state() -> Self {
        Self::of(ChangelogSource::State)
    }

    /// The branch the hub's worktree has checked out: the orphan branch in
    /// `branch` mode, the rolling [`CHANGELOG_EDIT_BRANCH`] in `folder`
    /// mode, none in `state` mode.
    pub fn worktree_branch(&self) -> Option<&str> {
        match self.source {
            ChangelogSource::Branch => Some(self.branch_name()),
            ChangelogSource::Folder => Some(CHANGELOG_EDIT_BRANCH),
            ChangelogSource::State => None,
        }
    }

    /// The orphan branch `branch` mode uses: the block's, else the default.
    pub fn branch_name(&self) -> &str {
        self.branch
            .as_deref()
            .map(str::trim)
            .filter(|b| !b.is_empty())
            .unwrap_or(DEFAULT_CHANGELOG_BRANCH)
    }

    /// The repo folder `folder` mode uses: the block's, else the default.
    pub fn folder_path(&self) -> &str {
        self.path
            .as_deref()
            .map(|p| p.trim().trim_matches('/'))
            .filter(|p| !p.is_empty())
            .unwrap_or(DEFAULT_CHANGELOG_PATH)
    }

    /// The entries' folder inside the worktree: `None` in `branch` mode
    /// (the whole worktree) and `state` mode (no worktree), the repo folder
    /// in `folder` mode.
    pub fn folder(&self) -> Option<&str> {
        match self.source {
            ChangelogSource::Folder => Some(self.folder_path()),
            ChangelogSource::Branch | ChangelogSource::State => None,
        }
    }

    /// Whether the entries live in git (`branch` or `folder`), kept by the
    /// hub's sync.
    pub fn is_git(&self) -> bool {
        self.source != ChangelogSource::State
    }

    /// Where the entries live, in words: "the orphan branch docs/changelog",
    /// "the repo folder changelog/", "Shelbi's project state folder".
    pub fn describe(&self) -> String {
        match self.source {
            ChangelogSource::Branch => format!("the orphan branch {}", self.branch_name()),
            ChangelogSource::Folder => format!("the repo folder {}/", self.folder_path()),
            ChangelogSource::State => "Shelbi's project state folder (this machine only)".to_string(),
        }
    }

    /// Whether `other` keeps its entries in the same place as this one: the
    /// same source, and the same branch or folder where that matters.
    pub fn same_place(&self, other: &ChangelogConfig) -> bool {
        self.source == other.source
            && match self.source {
                ChangelogSource::Branch => self.branch_name() == other.branch_name(),
                ChangelogSource::Folder => self.folder_path() == other.folder_path(),
                ChangelogSource::State => true,
            }
    }

    /// The block's branch and path as git and the repo take them, or what's
    /// wrong, naming the field (`changelog.path: …`). Both are checked
    /// whichever the source, so switching it never lands on a bad value.
    pub fn validate(&self) -> crate::Result<()> {
        if let Some(branch) = &self.branch {
            check_branch(branch)
                .map_err(|e| crate::Error::InvalidChangelog(format!("changelog.branch `{branch}`: {e}")))?;
        }
        if let Some(path) = &self.path {
            check_path(path).map_err(|e| crate::Error::InvalidChangelog(format!("changelog.path `{path}`: {e}")))?;
        }
        Ok(())
    }
}

/// `branch` is a branch name git takes and isn't one of the rolling
/// branches Shelbi's folder modes own. An empty one is the default.
pub fn check_branch(branch: &str) -> Result<(), String> {
    if branch.trim().is_empty() {
        return Ok(());
    }
    crate::docs::check_branch_name(branch)?;
    for owned in [CHANGELOG_EDIT_BRANCH, crate::docs::DOCS_EDIT_BRANCH] {
        if branch == owned {
            return Err(format!("`{owned}` is the branch a folder-mode source commits to; pick another"));
        }
    }
    Ok(())
}

/// `path` names a folder inside the repo ([`crate::docs::check_path`]'s
/// rules). An empty path is the default.
pub fn check_path(path: &str) -> Result<(), String> {
    crate::docs::check_path(path).map_err(|e| e.replace("(like `docs`)", "(like `changelog`)"))
}

/// Where the changelog's entries live.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ChangelogSource {
    /// An orphan branch of the project repo.
    #[default]
    Branch,
    /// A folder of the main repo, edited through a rolling PR branch.
    Folder,
    /// Shelbi's project state folder on this machine.
    State,
}

impl ChangelogSource {
    pub const ALL: [ChangelogSource; 3] = [ChangelogSource::Branch, ChangelogSource::Folder, ChangelogSource::State];

    /// Its word in the YAML.
    pub fn as_str(self) -> &'static str {
        match self {
            ChangelogSource::Branch => "branch",
            ChangelogSource::Folder => "folder",
            ChangelogSource::State => "state",
        }
    }
}

impl std::fmt::Display for ChangelogSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl std::str::FromStr for ChangelogSource {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "branch" => Ok(ChangelogSource::Branch),
            "folder" => Ok(ChangelogSource::Folder),
            "state" => Ok(ChangelogSource::State),
            _ => Err(format!(
                "unknown changelog source `{s}`: use `branch` (an orphan branch of the repo), `folder` (a folder \
                 of the repo) or `state` (Shelbi's project state folder)"
            )),
        }
    }
}

impl<'de> Deserialize<'de> for ChangelogSource {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let word = String::deserialize(d)?;
        word.parse().map_err(serde::de::Error::custom)
    }
}

/// The project's `changelog:` field: a block that doesn't parse reads as
/// none, so it never fails the project's load (`shelbi config lint` says
/// why it didn't parse).
pub fn lenient<'de, D: Deserializer<'de>>(d: D) -> Result<Option<ChangelogConfig>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Maybe {
        Block(ChangelogConfig),
        Other(serde::de::IgnoredAny),
    }
    Ok(match Option::<Maybe>::deserialize(d)? {
        Some(Maybe::Block(cfg)) => Some(cfg),
        Some(Maybe::Other(_)) | None => None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_empty_block_is_branch_mode_on_docs_changelog() {
        let cfg: ChangelogConfig = yaml_serde::from_str("{}").unwrap();
        assert_eq!(cfg.source, ChangelogSource::Branch);
        assert_eq!(cfg.worktree_branch(), Some("docs/changelog"));
        assert_eq!(cfg.folder(), None);
        assert!(cfg.is_git());
    }

    #[test]
    fn folder_mode_reads_its_path_and_uses_the_rolling_branch() {
        let cfg: ChangelogConfig = yaml_serde::from_str("source: folder\npath: /notes/shipped/\n").unwrap();
        assert_eq!(cfg.worktree_branch(), Some(CHANGELOG_EDIT_BRANCH));
        assert_eq!(cfg.folder(), Some("notes/shipped"));
        let default: ChangelogConfig = yaml_serde::from_str("source: folder\n").unwrap();
        assert_eq!(default.folder(), Some("changelog"));
    }

    #[test]
    fn state_mode_has_no_worktree() {
        let cfg: ChangelogConfig = yaml_serde::from_str("source: State\n").unwrap();
        assert_eq!(cfg, ChangelogConfig::state());
        assert_eq!(cfg.worktree_branch(), None);
        assert_eq!(cfg.folder(), None);
        assert!(!cfg.is_git());
        assert_eq!(yaml_serde::to_string(&cfg).unwrap(), "source: state\n");
    }

    #[test]
    fn the_block_round_trips() {
        let cfg = ChangelogConfig {
            source: ChangelogSource::Folder,
            branch: Some("shipped".into()),
            path: Some("notes".into()),
        };
        let text = yaml_serde::to_string(&cfg).unwrap();
        assert_eq!(text, "source: folder\nbranch: shipped\npath: notes\n");
        assert_eq!(yaml_serde::from_str::<ChangelogConfig>(&text).unwrap(), cfg);
    }

    #[test]
    fn an_unknown_source_names_the_choices() {
        let err = yaml_serde::from_str::<ChangelogConfig>("source: git\n").unwrap_err().to_string();
        assert!(err.contains("unknown changelog source `git`"), "{err}");
        for word in ["`branch`", "`folder`", "`state`"] {
            assert!(err.contains(word), "{err}");
        }
    }

    #[test]
    fn a_block_that_does_not_parse_reads_as_none() {
        #[derive(Deserialize)]
        struct P {
            #[serde(default, deserialize_with = "lenient")]
            changelog: Option<ChangelogConfig>,
        }
        let p: P = yaml_serde::from_str("changelog:\n  source: git\n").unwrap();
        assert_eq!(p.changelog, None);
        let p: P = yaml_serde::from_str("changelog: 3\n").unwrap();
        assert_eq!(p.changelog, None);
        let p: P = yaml_serde::from_str("{}\n").unwrap();
        assert_eq!(p.changelog, None);
        let p: P = yaml_serde::from_str("changelog:\n  source: state\n").unwrap();
        assert_eq!(p.changelog, Some(ChangelogConfig::state()));
    }

    #[test]
    fn branch_and_path_are_checked_naming_the_field() {
        let with = |branch: Option<&str>, path: Option<&str>| ChangelogConfig {
            source: ChangelogSource::Branch,
            branch: branch.map(Into::into),
            path: path.map(Into::into),
        };
        assert!(with(Some("docs/changelog"), Some("changelog")).validate().is_ok());
        assert!(with(Some(""), Some("")).validate().is_ok());
        for bad in ["a..b", "has space", CHANGELOG_EDIT_BRANCH, crate::docs::DOCS_EDIT_BRANCH] {
            let err = with(Some(bad), None).validate().unwrap_err().to_string();
            assert!(err.starts_with(&format!("changelog.branch `{bad}`")), "{err}");
        }
        let err = with(None, Some("../out")).validate().unwrap_err().to_string();
        assert!(err.starts_with("changelog.path `../out`") && err.contains("inside the repo"), "{err}");
        let err = with(None, Some("/abs")).validate().unwrap_err().to_string();
        assert!(err.contains("(like `changelog`)"), "{err}");
    }

    #[test]
    fn same_place_compares_what_the_source_uses() {
        let a = ChangelogConfig {
            source: ChangelogSource::Branch,
            branch: None,
            path: Some("x".into()),
        };
        let b = ChangelogConfig {
            source: ChangelogSource::Branch,
            branch: Some("docs/changelog".into()),
            path: None,
        };
        assert!(a.same_place(&b));
        assert!(!a.same_place(&ChangelogConfig::of(ChangelogSource::Folder)));
        assert!(ChangelogConfig::state().same_place(&ChangelogConfig {
            path: Some("y".into()),
            ..ChangelogConfig::state()
        }));
    }
}
