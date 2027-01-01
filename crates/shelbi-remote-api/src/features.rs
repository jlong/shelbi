//! Features: the names, the hub's list, and how two sides agree.
//!
//! A feature is a name for something a side can do: a group of calls, or a
//! kind of message. The client lists the names it has in its hello; the hub
//! lists every name it knows in its welcome, each either available or
//! [missing](Missing) with a reason. What both have is the [`Agreement`],
//! and each side uses only that.
//!
//! The rules (see the crate docs): a feature only ever grows by adding; a
//! change that can't is a new name. Names starting [`PLUGIN_PREFIX`] are kept
//! for plugins. And a feature isn't a permission: the hub checks every
//! request.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

/// The machine's summary ([`crate::Call::MachineSummary`]).
pub const MACHINE_SUMMARY: &str = "machine.summary";
/// The machine's projects ([`crate::Call::Projects`]).
pub const PROJECTS_LIST: &str = "projects.list";
/// What needs the user, across projects or in one ([`crate::Call::NeedsYou`]).
pub const NEEDS_YOU: &str = "needs_you.list";
/// A project's issues board ([`crate::Call::Board`]).
pub const BOARD_READ: &str = "board.read";
/// One issue ([`crate::Call::Issue`]).
pub const ISSUE_READ: &str = "issue.read";
/// A project's sessions ([`crate::Call::Sessions`]).
pub const SESSIONS_LIST: &str = "sessions.list";
/// A project's jobs ([`crate::Call::Jobs`]).
pub const JOBS_LIST: &str = "jobs.list";
/// A review: summary, checks, changed files ([`crate::Call::Review`]).
pub const REVIEW_READ: &str = "review.read";
/// A review's diff ([`crate::Call::ReviewDiff`]).
pub const REVIEW_DIFF: &str = "review.diff";
/// Move an issue to another status ([`crate::Call::Move`]).
pub const ISSUES_MOVE: &str = "issues.move";
/// Accept a review, which merges ([`crate::Call::Accept`]).
pub const REVIEW_ACCEPT: &str = "review.accept";
/// Send a review back with a reason ([`crate::Call::SendBack`]).
pub const REVIEW_SEND_BACK: &str = "review.send_back";
/// Add an issue ([`crate::Call::Add`]).
pub const ISSUES_ADD: &str = "issues.add";
/// Edit an issue's title or body ([`crate::Call::Edit`]).
pub const ISSUES_EDIT: &str = "issues.edit";
/// Start an issue on a workspace ([`crate::Call::Start`]).
pub const ISSUES_START: &str = "issues.start";
/// Turn Zen Mode on or off ([`crate::Call::SetZen`]).
pub const ZEN_SET: &str = "zen.set";
/// The hub sends [`crate::ChangeNote`]s.
pub const CHANGES_NOTIFY: &str = "changes.notify";

/// Every built-in feature this build knows, in no meaningful order.
pub const ALL: &[&str] = &[
    MACHINE_SUMMARY,
    PROJECTS_LIST,
    NEEDS_YOU,
    BOARD_READ,
    ISSUE_READ,
    SESSIONS_LIST,
    JOBS_LIST,
    REVIEW_READ,
    REVIEW_DIFF,
    ISSUES_MOVE,
    REVIEW_ACCEPT,
    REVIEW_SEND_BACK,
    ISSUES_ADD,
    ISSUES_EDIT,
    ISSUES_START,
    ZEN_SET,
    CHANGES_NOTIFY,
];

/// The start every plugin's feature names share. No built-in feature starts
/// with it.
pub const PLUGIN_PREFIX: &str = "plugin.";

/// `plugin.<plugin>.<feature>`: a plugin's feature, which can't be taken for
/// a built-in one.
pub fn plugin_feature(plugin: &str, feature: &str) -> String {
    format!("{PLUGIN_PREFIX}{plugin}.{feature}")
}

/// Whether `name` is a plugin's.
pub fn is_plugin(name: &str) -> bool {
    name.starts_with(PLUGIN_PREFIX)
}

/// Why a feature is missing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Missing {
    /// That side's Shelbi doesn't have it: it is older (or the client is).
    /// The hub never sends this; a client works it out from a name the hub
    /// didn't list.
    Unsupported,
    /// It is turned off on the hub.
    TurnedOff,
    /// This device isn't allowed it.
    NotAllowed,
    /// The hub's settings for the remote API can't be read, so it offers
    /// nothing until they are fixed: it fails closed. The welcome's (or the
    /// list's) `notice` says what is wrong.
    Unsettled,
    /// A reason this build doesn't know (a newer hub's). Still missing.
    #[serde(other)]
    Other,
}

/// One feature in the hub's list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HubFeature {
    pub name: String,
    /// Why it is missing. `None`: it is available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub missing: Option<Missing>,
}

impl HubFeature {
    /// An available feature.
    pub fn available(name: impl Into<String>) -> Self {
        HubFeature {
            name: name.into(),
            missing: None,
        }
    }

    /// A feature the hub knows but isn't offering, and why.
    pub fn missing(name: impl Into<String>, why: Missing) -> Self {
        HubFeature {
            name: name.into(),
            missing: Some(why),
        }
    }
}

/// A feature the client can't use, and why, with what the message needs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MissingFeature {
    pub feature: String,
    pub reason: Missing,
    /// The hub's machine.
    #[serde(default)]
    pub machine: String,
    /// The hub's Shelbi version.
    #[serde(default)]
    pub shelbi_version: String,
}

impl MissingFeature {
    /// Why, as a sentence a person understands.
    pub fn explain(&self) -> String {
        let machine = if self.machine.is_empty() { "that machine" } else { &self.machine };
        let version = if self.shelbi_version.is_empty() {
            String::new()
        } else {
            format!(" ({})", self.shelbi_version)
        };
        match self.reason {
            Missing::Unsupported => {
                format!("Shelbi on {machine}{version} can't do this yet. Update Shelbi on {machine} to use it.")
            }
            Missing::TurnedOff => format!("This is turned off in Shelbi on {machine}."),
            Missing::NotAllowed => format!("This device isn't allowed to do this on {machine}."),
            Missing::Unsettled => format!(
                "Shelbi on {machine} can't read its settings for this app, so it's offering nothing until they're fixed."
            ),
            Missing::Other => format!("Shelbi on {machine}{version} isn't offering this right now."),
        }
    }
}

impl std::fmt::Display for MissingFeature {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.explain())
    }
}

/// What a client and a hub both have: the client's features, each available
/// or missing with its reason. Built from the welcome, and again from each
/// [`crate::HubMessage::Features`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Agreement {
    /// The protocol number chosen; 0 when none was (a remote window's).
    pub protocol: u16,
    /// The hub's machine.
    pub machine: String,
    /// The hub's Shelbi version.
    pub shelbi_version: String,
    /// What the hub says about its list as a whole, for a banner (its
    /// settings can't be read, say). `None`: nothing.
    pub notice: Option<String>,
    ours: BTreeSet<String>,
    available: BTreeSet<String>,
    missing: BTreeMap<String, Missing>,
}

impl Agreement {
    /// Agree `ours` (the client's features) with the hub's `welcome`.
    pub fn new<S: AsRef<str>>(ours: &[S], welcome: &crate::Welcome) -> Agreement {
        Agreement {
            protocol: welcome.protocol,
            notice: welcome.notice.clone(),
            ..Agreement::between(ours, &welcome.machine, &welcome.shelbi_version, &welcome.features)
        }
    }

    /// Agree `ours` with the list `machine` gave some other way than in a
    /// welcome (a remote window's comes with the machine's listing, see
    /// [`crate::window`]).
    pub fn between<S: AsRef<str>>(ours: &[S], machine: &str, shelbi_version: &str, theirs: &[HubFeature]) -> Agreement {
        let mut agreement = Agreement {
            protocol: 0,
            machine: machine.to_string(),
            shelbi_version: shelbi_version.to_string(),
            notice: None,
            ours: ours.iter().map(|f| f.as_ref().to_string()).collect(),
            available: BTreeSet::new(),
            missing: BTreeMap::new(),
        };
        agreement.update(theirs);
        agreement
    }

    /// Agree again with the hub's new list. Answers whether anything changed.
    pub fn update(&mut self, theirs: &[HubFeature]) -> bool {
        let listed: BTreeMap<&str, Option<Missing>> =
            theirs.iter().map(|f| (f.name.as_str(), f.missing)).collect();
        let mut available = BTreeSet::new();
        let mut missing = BTreeMap::new();
        for feature in &self.ours {
            match listed.get(feature.as_str()) {
                Some(None) => {
                    available.insert(feature.clone());
                }
                Some(Some(why)) => {
                    missing.insert(feature.clone(), *why);
                }
                None => {
                    missing.insert(feature.clone(), Missing::Unsupported);
                }
            }
        }
        let changed = available != self.available || missing != self.missing;
        self.available = available;
        self.missing = missing;
        changed
    }

    /// Whether both sides have `feature`.
    pub fn has(&self, feature: &str) -> bool {
        self.available.contains(feature)
    }

    /// `Ok` when both sides have `feature`, else why not. A feature the client
    /// itself doesn't list is [`Missing::Unsupported`] on its side: the hub
    /// is never asked.
    pub fn check(&self, feature: &str) -> Result<(), MissingFeature> {
        match self.missing(feature) {
            None => Ok(()),
            Some(missing) => Err(missing),
        }
    }

    /// Why `feature` is missing, or `None` when both have it.
    pub fn missing(&self, feature: &str) -> Option<MissingFeature> {
        if self.has(feature) {
            return None;
        }
        let reason = self.missing.get(feature).copied().unwrap_or(Missing::Unsupported);
        Some(MissingFeature {
            feature: feature.to_string(),
            reason,
            machine: self.machine.clone(),
            shelbi_version: self.shelbi_version.clone(),
        })
    }

    /// The features both sides have.
    pub fn available(&self) -> impl Iterator<Item = &str> {
        self.available.iter().map(String::as_str)
    }

    /// The client's features the hub doesn't offer, with why.
    pub fn missing_all(&self) -> impl Iterator<Item = (&str, Missing)> {
        self.missing.iter().map(|(f, why)| (f.as_str(), *why))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Welcome;

    fn welcome(features: Vec<HubFeature>) -> Welcome {
        Welcome {
            protocol: 1,
            shelbi_version: "0.19.0".into(),
            machine: "devbox".into(),
            features,
            project: None,
            notice: None,
        }
    }

    #[test]
    fn no_built_in_feature_is_a_plugins_and_each_is_listed_once() {
        let mut seen = BTreeSet::new();
        for f in ALL {
            assert!(!is_plugin(f), "{f}");
            assert!(seen.insert(*f), "{f} twice");
            assert!(f.contains('.'), "{f} reads as <area>.<what>");
        }
        assert_eq!(plugin_feature("lint", "run"), "plugin.lint.run");
        assert!(is_plugin(&plugin_feature("lint", "run")));
    }

    #[test]
    fn only_what_both_have_is_agreed() {
        let w = welcome(vec![
            HubFeature::available(BOARD_READ),
            HubFeature::available("teleport.start"),
            HubFeature::missing(REVIEW_DIFF, Missing::TurnedOff),
            HubFeature::missing(ZEN_SET, Missing::NotAllowed),
        ]);
        let a = Agreement::new(&[BOARD_READ, REVIEW_DIFF, ZEN_SET, ISSUES_MOVE], &w);
        assert!(a.has(BOARD_READ));
        assert!(!a.has("teleport.start"), "the hub's extra feature isn't the client's to use");
        assert_eq!(a.missing(REVIEW_DIFF).unwrap().reason, Missing::TurnedOff);
        assert_eq!(a.missing(ZEN_SET).unwrap().reason, Missing::NotAllowed);
        assert_eq!(a.missing(ISSUES_MOVE).unwrap().reason, Missing::Unsupported);
        assert_eq!(a.check("not.mine").unwrap_err().reason, Missing::Unsupported);
    }

    #[test]
    fn a_new_list_is_followed() {
        let mut a = Agreement::new(&[BOARD_READ, ZEN_SET], &welcome(vec![HubFeature::available(BOARD_READ)]));
        assert!(!a.has(ZEN_SET));
        assert!(a.update(&[HubFeature::available(BOARD_READ), HubFeature::available(ZEN_SET)]));
        assert!(a.has(ZEN_SET));
        assert!(!a.update(&[HubFeature::available(BOARD_READ), HubFeature::available(ZEN_SET)]));
        assert!(a.update(&[HubFeature::missing(BOARD_READ, Missing::TurnedOff)]));
        assert_eq!(a.missing(BOARD_READ).unwrap().reason, Missing::TurnedOff);
        assert_eq!(a.missing(ZEN_SET).unwrap().reason, Missing::Unsupported);
    }

    #[test]
    fn an_unknown_reason_still_reads_as_missing() {
        let f: HubFeature = serde_json::from_str(r#"{"name":"board.read","missing":"on_fire","since":3}"#).unwrap();
        assert_eq!(f.missing, Some(Missing::Other));
        let a = Agreement::new(&[BOARD_READ], &welcome(vec![f]));
        assert!(!a.has(BOARD_READ));
    }

    #[test]
    fn each_reason_reads_as_a_sentence() {
        let m = |reason| MissingFeature {
            feature: REVIEW_DIFF.into(),
            reason,
            machine: "devbox".into(),
            shelbi_version: "0.19.0".into(),
        };
        assert_eq!(
            m(Missing::Unsupported).explain(),
            "Shelbi on devbox (0.19.0) can't do this yet. Update Shelbi on devbox to use it."
        );
        assert_eq!(m(Missing::TurnedOff).explain(), "This is turned off in Shelbi on devbox.");
        assert_eq!(m(Missing::NotAllowed).explain(), "This device isn't allowed to do this on devbox.");
        assert_eq!(
            m(Missing::Unsettled).explain(),
            "Shelbi on devbox can't read its settings for this app, so it's offering nothing until they're fixed."
        );
    }
}
