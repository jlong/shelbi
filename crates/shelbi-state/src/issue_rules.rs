//! What applies to one tracker issue: its agent rules and its workflow, with
//! the board rules' overrides applied (`Plans/tracker-matching-rules.md` D6,
//! D7, D8).
//!
//! A board rule can set a `workflow` and override `require_review` and
//! `assigned_only` for the issues it matches. **This module is the one place
//! that says what an issue ends up with.** Nothing else decides from the
//! project-wide `issue_tracker.agent_rules`: Zen's eligibility, every dispatch
//! path, the `owner=` event token, `issue list` / `show` and both clients'
//! boards ask a [`StartPolicy`].
//!
//! The daemon resolves the settings while it publishes the board
//! ([`crate::board_rules::apply_rules`]) and stamps them on the index
//! ([`crate::BoardIndex::settings`]); everything here reads that, so asking
//! costs no tracker request and every caller agrees with the board on screen.
//! A project with no board rules never reads the index for this.
//!
//! When the published settings can't be trusted (no index yet, the rules were
//! edited since the last publish, an issue Shelbi just added that no publish
//! has evaluated) the strict answer applies: review is required, so Zen leaves
//! the issue alone, and, when some rule sets `assigned_only`, only the user's
//! own issue starts without `--take`. The next daemon tick settles it.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};

use serde::{Deserialize, Serialize};

use shelbi_core::matching::{BoardRule, ResolvedAttrs};
use shelbi_core::{AgentRules, IssueTrackerConfig, Result};

use crate::ownership::{dispatch_gate, gate_from_index, OwnershipGate, TrackerOwner};
use crate::{IssueFile, IssueStore};

/// The project's agent rules, and what the published board says the board
/// rules change for each issue.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StartRules {
    /// `issue_tracker.agent_rules`: what applies where no board rule says
    /// otherwise.
    #[serde(default)]
    project: AgentRules,
    #[serde(default)]
    board: BoardSettings,
}

/// The board rules' settings, as far as they are known.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum BoardSettings {
    /// No board rule sets anything: the project's settings apply to every
    /// issue.
    #[default]
    ProjectOnly,
    /// As the current rules resolved them for the published board.
    Published {
        #[serde(default)]
        issues: BTreeMap<String, ResolvedAttrs>,
        /// On the board, but not evaluated yet (added since the publish).
        #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
        unsettled: BTreeSet<String>,
        /// Some rule sets `assigned_only`, so an unsettled issue's isn't known.
        #[serde(default)]
        sets_assigned_only: bool,
    },
    /// Rules set something, but no publish has applied them as they are now.
    Unapplied {
        #[serde(default)]
        sets_assigned_only: bool,
    },
}

/// The agent rules one issue is under, and where `assigned_only` came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IssueRules {
    pub rules: AgentRules,
    pub assigned_only_from: RuleSource,
}

/// What supplied a setting.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RuleSource {
    /// The project's `issue_tracker.agent_rules`.
    Project,
    /// The board rule with this name.
    BoardRule(String),
    /// The board rules haven't been applied to the issue yet, so the strict
    /// value stands in.
    Unsettled,
}

impl StartRules {
    /// The project's rules alone: a board with no board rules.
    pub fn project_only(project: AgentRules) -> Self {
        StartRules { project, board: BoardSettings::ProjectOnly }
    }

    /// `project`'s rules with the published board's per-issue settings. Reads
    /// the board index only when board rules are configured; never the tracker.
    pub fn read(project: &str, cfg: &IssueTrackerConfig) -> Self {
        let rules = cfg.effective_rules();
        StartRules { project: cfg.agent_rules, board: BoardSettings::read(project, cfg, &rules) }
    }

    /// The rules issue `tf` is under. A local issue is on no tracker, so no
    /// rule applies to it (its gate, [`OwnershipGate::for_issue`], lets it
    /// through).
    pub fn for_issue(&self, tf: &IssueFile) -> IssueRules {
        let project = |rules| IssueRules { rules, assigned_only_from: RuleSource::Project };
        if tf.home.is_local() {
            return project(AgentRules::default());
        }
        // Review whichever setting is unknown: Zen starting the issue on the
        // wrong workflow is as bad as starting one that wanted a review.
        let unsettled = |sets_assigned_only: bool| IssueRules {
            rules: AgentRules {
                require_review: true,
                assigned_only: sets_assigned_only || self.project.assigned_only,
            },
            assigned_only_from: if sets_assigned_only { RuleSource::Unsettled } else { RuleSource::Project },
        };
        match &self.board {
            BoardSettings::ProjectOnly => project(self.project),
            BoardSettings::Unapplied { sets_assigned_only } => unsettled(*sets_assigned_only),
            BoardSettings::Published { unsettled: ids, sets_assigned_only, .. } if ids.contains(&tf.task.id) => {
                unsettled(*sets_assigned_only)
            }
            BoardSettings::Published { issues, .. } => match issues.get(&tf.task.id) {
                None => project(self.project),
                Some(attrs) => IssueRules {
                    rules: attrs.agent_rules(self.project),
                    assigned_only_from: match &attrs.assigned_only {
                        Some(set) => RuleSource::BoardRule(set.rule.clone()),
                        None => RuleSource::Project,
                    },
                },
            },
        }
    }
}

impl BoardSettings {
    fn read(project: &str, cfg: &IssueTrackerConfig, rules: &[BoardRule]) -> Self {
        if rules.is_empty() {
            return BoardSettings::ProjectOnly;
        }
        let published = crate::board_index::expected_board_repo(cfg)
            .and_then(|repo| published(project, &repo))
            .filter(|p| p.fingerprint.as_deref() == Some(crate::board_rules::rules_fingerprint(rules).as_str()));
        let active = || rules.iter().filter(|r| r.is_active_include());
        let sets = active().any(|r| r.workflow.is_some() || !r.agent_rules.is_empty());
        let sets_assigned_only = active().any(|r| r.agent_rules.assigned_only.is_some());
        match published {
            Some(p) => BoardSettings::Published {
                issues: p.settings.clone(),
                unsettled: if sets { p.unsettled.clone() } else { BTreeSet::new() },
                sets_assigned_only,
            },
            None if sets => BoardSettings::Unapplied { sets_assigned_only },
            None => BoardSettings::ProjectOnly,
        }
    }
}

/// Whether, and how, each issue may be started: who the user is on the tracker
/// ([`OwnershipGate`]) and the rules each issue is under ([`StartRules`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartPolicy {
    pub gate: OwnershipGate,
    pub rules: StartRules,
}

impl StartPolicy {
    /// The policy a board render or a cadence scan uses, all from the board
    /// index ([`gate_from_index`]).
    pub fn from_index(project: &str, cfg: &IssueTrackerConfig) -> Result<Self> {
        Ok(StartPolicy { gate: gate_from_index(project, cfg)?, rules: StartRules::read(project, cfg) })
    }

    /// The policy for a one-off dispatch, whose login can fall back to one
    /// live identity read ([`dispatch_gate`]).
    pub fn for_dispatch(project: &str, cfg: &IssueTrackerConfig, store: &dyn IssueStore) -> Self {
        StartPolicy { gate: dispatch_gate(cfg, store), rules: StartRules::read(project, cfg) }
    }

    /// Whose `tf` is, or `None` where there is no ownership to show (a
    /// filesystem board, a local issue). An unassigned issue that starting
    /// would claim is [`TrackerOwner::ClaimOnStart`].
    pub fn owner(&self, tf: &IssueFile) -> Option<TrackerOwner> {
        match self.gate.for_issue(tf).owner(&tf.tracker_assignees)? {
            TrackerOwner::Unassigned if self.claims_on_start(tf) => Some(TrackerOwner::ClaimOnStart),
            owner => Some(owner),
        }
    }

    /// Whether `tf` is the user's already (or has no ownership).
    pub fn is_mine(&self, tf: &IssueFile) -> bool {
        self.gate.for_issue(tf).allows(&tf.tracker_assignees)
    }

    /// Whether starting `tf` assigns it to the user first: `assigned_only` is
    /// off for it, nobody has it, and the user's login is known.
    pub fn claims_on_start(&self, tf: &IssueFile) -> bool {
        let gate = self.gate.for_issue(tf);
        gate.login().is_some()
            && tf.tracker_assignees.is_empty()
            && !self.rules.for_issue(tf).rules.assigned_only
    }

    /// Whether `tf` may be started: the user's own, or one its start claims.
    /// A teammate's never is.
    pub fn startable(&self, tf: &IssueFile) -> bool {
        self.is_mine(tf) || self.claims_on_start(tf)
    }

    /// Whether Zen may promote `tf` out of the backlog: startable, and not
    /// waiting for a person to review it first (`require_review`). A
    /// filesystem board and a local issue have no such rule.
    pub fn zen_may_promote(&self, tf: &IssueFile) -> bool {
        if *self.gate.for_issue(tf) == OwnershipGate::Unrestricted {
            return true;
        }
        !self.rules.for_issue(tf).rules.require_review && self.startable(tf)
    }
}

/// A gate under the default agent rules, with no board rules.
impl From<OwnershipGate> for StartPolicy {
    fn from(gate: OwnershipGate) -> Self {
        StartPolicy { gate, rules: StartRules::default() }
    }
}

/// What the published index says about each issue's settings.
#[derive(Debug, Default)]
pub(crate) struct Published {
    repo: Option<String>,
    fingerprint: Option<String>,
    pub(crate) settings: BTreeMap<String, ResolvedAttrs>,
    unsettled: BTreeSet<String>,
    shared_ids: BTreeMap<String, Vec<i64>>,
}

/// The workflow a board rule gives issue `id`, as published: what a store
/// reads a native issue with, and writes into its metadata the first time it
/// writes any (D6). `None` with no rules, and for an issue the board doesn't
/// have.
pub(crate) fn published_workflow(project: &str, repo: &str, rules: &[BoardRule], id: &str) -> Option<String> {
    if rules.is_empty() {
        return None;
    }
    let published = published(project, repo)?;
    published.settings.get(id)?.workflow.as_ref().map(|w| w.value.clone())
}

/// The numbers of the open issues that share `id`, when the last publish found
/// more than one.
pub(crate) fn published_shared_id(project: &str, repo: &str, id: &str) -> Option<Vec<i64>> {
    published(project, repo)?.shared_ids.get(id).cloned()
}

/// `project`'s published settings when its index describes `repo`. Parsed once
/// per version of the file: a store maps every native issue of a list through
/// this.
fn published(project: &str, repo: &str) -> Option<Arc<Published>> {
    published_any(project).filter(|p| p.repo.as_deref() == Some(repo))
}

/// [`published`] for a caller that already knows the index is the project's.
pub(crate) fn published_any(project: &str) -> Option<Arc<Published>> {
    type Cache = Mutex<HashMap<PathBuf, (FileStamp, Arc<Published>)>>;
    static CACHE: OnceLock<Cache> = OnceLock::new();
    let path = crate::board_index::board_index_path(project).ok()?;
    let stamp = FileStamp::of(&path)?;
    let cache = CACHE.get_or_init(Default::default);
    let lock = || cache.lock().unwrap_or_else(|p| p.into_inner());
    if let Some((at, published)) = lock().get(&path) {
        if *at == stamp {
            return Some(published.clone());
        }
    }
    let index = crate::board_index::read_board_index_at(&path)
        .filter(|i| i.schema_version == crate::board_index::BOARD_INDEX_SCHEMA_VERSION)?;
    let published = Arc::new(Published {
        unsettled: index
            .board
            .iter()
            .filter(|tf| !tf.home.is_local() && !index.facts.contains_key(&tf.task.id))
            .map(|tf| tf.task.id.clone())
            .collect(),
        repo: index.repo,
        fingerprint: index.rules_fingerprint,
        settings: index.settings,
        shared_ids: index.shared_ids,
    });
    lock().insert(path, (stamp, published.clone()));
    Some(published)
}

/// Enough of a file's metadata to tell one atomic rewrite from the next.
#[derive(Debug, Clone, PartialEq, Eq)]
struct FileStamp {
    modified: Option<std::time::SystemTime>,
    len: u64,
    inode: u64,
}

impl FileStamp {
    fn of(path: &std::path::Path) -> Option<Self> {
        let meta = std::fs::metadata(path).ok()?;
        #[cfg(unix)]
        let inode = std::os::unix::fs::MetadataExt::ino(&meta);
        #[cfg(not(unix))]
        let inode = 0;
        Some(FileStamp { modified: meta.modified().ok(), len: meta.len(), inode })
    }
}
