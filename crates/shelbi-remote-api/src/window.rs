//! The desktop's remote window: the features two machines agree on before a
//! project on one of them opens in full on the other.
//!
//! Same list shape and same rules as the phone's ([`crate::features`]): a
//! feature is a name, within one only add, a change that can't be made that
//! way is a new name, and the Shelbi version is shown and explained but never
//! decides. What differs is the traffic: a phone speaks this crate's
//! [`crate::Call`]s, a window speaks the relay's `query`, `control`, `changes`
//! and other services, so its features have names of their own (`window.*`).
//!
//! Each side lists what it has ([`current`]; the far machine's is in its
//! `RemoteListing`), and says of each feature what it is called and whether
//! its own window can't do without it. [`agree`] compares the two lists:
//!
//! - Each side's needed features must be in the other's list. Either machine
//!   may be the older one, so the check goes both ways. A missing one is a
//!   [`Refusal`], which says which side to update, and the project opens in
//!   the terminal view.
//! - Any other missing feature is explained where it would be used
//!   ([`WindowAgreement::check`]) and named once for the window
//!   ([`WindowAgreement::notice`]).
//! - A machine from before these lists sends none: [`Refusal::TooOld`].
//!
//! ## Changing what a window reads or sends
//!
//! - A new query, request or message that an older side would not know belongs
//!   to a **new** optional feature here, and its caller checks it. Without one,
//!   the older side answers that it can't read it, which is only an error.
//! - A new field, or a new kind inside an answer, needs nothing: readers skip
//!   what they don't know.
//! - Changing or removing something takes a new name, kept beside the old one
//!   for as long as machines on the old one should open in full.
//! - Making a feature needed turns every machine without it to the terminal
//!   view. Only do that for something a window truly can't do without.

use serde::{Deserialize, Serialize};

use crate::features::{Agreement, HubFeature, Missing};

/// The project's data, over the relay's `query` service: the sidebar, the
/// board, issues, Activity, workspaces, reviews and machines.
pub const READ: &str = "window.read";
/// Commands, over its `control` service: issue changes, reviews, Zen Mode and
/// the project's other state.
pub const COMMAND: &str = "window.command";
/// What changed, over its `changes` service.
pub const CHANGES: &str = "window.changes";
/// The project's terminals, over its `session` service.
pub const SESSIONS: &str = "window.sessions";

/// Split panes and shell tabs (the relay's `pane` service).
pub const PANES: &str = "window.panes";
/// Simulators (its `simulator` service).
pub const SIMULATORS: &str = "window.simulators";
/// Files dropped on a terminal (its `drop` service).
pub const DROPS: &str = "window.drops";
/// The Jobs screen.
pub const JOBS: &str = "window.jobs";
/// The project's docs.
pub const DOCS: &str = "window.docs";
/// The changelog, and where it is stored.
pub const CHANGELOG: &str = "window.changelog";
/// The diff view.
pub const DIFF: &str = "window.diff";
/// Files opened in an editor on the project's machine.
pub const EDITOR: &str = "window.editor";
/// The project's settings: its workflow, agent and key files, and saving them.
pub const SETTINGS: &str = "window.settings";
/// Adding, changing and checking machines and workspaces.
pub const WORKSPACES: &str = "window.workspaces";
/// Connecting the project to an issue tracker.
pub const TRACKER: &str = "window.tracker";
/// Settings ▸ Issues' Board rules.
pub const BOARD_RULES: &str = "window.board_rules";
/// Moving a running session to another provider.
pub const SWITCH: &str = "window.switch";
/// Images and attachments in the docs and the changelog, and the project's
/// icon.
pub const FILES: &str = "window.files";

/// What a window can't do without, and what each is called in a sentence.
const NEEDED: &[(&str, &str)] = &[
    (READ, "reading the project"),
    (COMMAND, "sending it commands"),
    (CHANGES, "following its changes"),
    (SESSIONS, "showing its terminals"),
];

/// The rest, each opened without when one side lacks it.
const OPTIONAL: &[(&str, &str)] = &[
    (PANES, "split panes and shells"),
    (SIMULATORS, "simulators"),
    (DROPS, "dropping files on a terminal"),
    (JOBS, "jobs"),
    (DOCS, "docs"),
    (CHANGELOG, "the changelog"),
    (DIFF, "diffs"),
    (EDITOR, "opening files in an editor"),
    (SETTINGS, "project settings"),
    (WORKSPACES, "changing machines and workspaces"),
    (TRACKER, "connecting an issue tracker"),
    (BOARD_RULES, "board rules"),
    (SWITCH, "switching providers"),
    (FILES, "images and attachments"),
];

/// One feature in a side's list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowFeature {
    #[serde(flatten)]
    pub feature: HubFeature,
    /// What it is called in a sentence ("split panes and shells"), so a side
    /// that doesn't have it can still name it.
    #[serde(default)]
    pub title: String,
    /// The side that lists it can't show or serve a window without it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub needed: bool,
}

impl WindowFeature {
    fn new(&(name, title): &(&str, &str), needed: bool) -> WindowFeature {
        WindowFeature {
            feature: HubFeature::available(name),
            title: title.to_string(),
            needed,
        }
    }

    pub fn name(&self) -> &str {
        &self.feature.name
    }

    /// What a sentence calls it: its title, else its name.
    fn called(&self) -> &str {
        if self.title.is_empty() {
            self.name()
        } else {
            &self.title
        }
    }
}

/// The features this build has.
pub fn current() -> Vec<WindowFeature> {
    let needed = NEEDED.iter().map(|f| WindowFeature::new(f, true));
    needed.chain(OPTIONAL.iter().map(|f| WindowFeature::new(f, false))).collect()
}

/// One of the two machines, as [`agree`] sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Side {
    /// What a sentence calls it: "this Mac", "devbox".
    pub machine: String,
    pub shelbi_version: String,
    /// Its list. `None`: its Shelbi predates these lists.
    pub features: Option<Vec<WindowFeature>>,
}

/// Which of the two machines to update.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Update {
    /// The one the window is on.
    Here,
    /// The one the project is on.
    There,
}

/// Why a project can't open in full.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
    /// The far Shelbi lists no features: it predates them.
    TooOld,
    /// A feature one side can't do without is missing on the other.
    Needs {
        feature: WindowFeature,
        /// Why it is missing there. [`Missing::Unsupported`] when that side
        /// doesn't list it.
        reason: Missing,
        update: Update,
    },
}

impl Refusal {
    /// Which side to update.
    pub fn update(&self) -> Update {
        match self {
            Refusal::TooOld => Update::There,
            Refusal::Needs { update, .. } => *update,
        }
    }
}

/// `0.19.2` as numbers; what follows a `-` or `+` doesn't count.
fn numbers(version: &str) -> Vec<u64> {
    let core = version.trim().trim_start_matches('v');
    let core = core.split(['-', '+']).next().unwrap_or_default();
    core.split('.').map(|n| n.parse().unwrap_or(0)).collect()
}

/// Whether version `a` is older than version `b`.
pub fn older(a: &str, b: &str) -> bool {
    numbers(a) < numbers(b)
}

/// Whose update would bring a feature that one side has and `lacks` hasn't:
/// the older side's. A newer Shelbi without a feature has replaced it, so
/// updating the newer side wouldn't help. At the same version, the side
/// without it.
fn whose_update(lacks: Update, here: &Side, there: &Side) -> Update {
    match numbers(&here.shelbi_version).cmp(&numbers(&there.shelbi_version)) {
        std::cmp::Ordering::Less => Update::Here,
        std::cmp::Ordering::Greater => Update::There,
        std::cmp::Ordering::Equal => lacks,
    }
}

/// Decide whether a project on `there` opens in full on `here`, and with what.
/// See the module docs for the rule.
pub fn agree(here: &Side, there: &Side) -> Result<WindowAgreement, Refusal> {
    let Some(theirs) = &there.features else {
        return Err(Refusal::TooOld);
    };
    let ours = here.features.as_deref().unwrap_or_default();
    let hub: Vec<HubFeature> = theirs.iter().map(|f| f.feature.clone()).collect();
    let names: Vec<&str> = ours.iter().filter(|f| f.feature.missing.is_none()).map(WindowFeature::name).collect();
    let agreed = Agreement::between(&names, &there.machine, &there.shelbi_version, &hub);
    if let Some(feature) = ours.iter().find(|f| f.needed && !agreed.has(f.name())) {
        return Err(Refusal::Needs {
            feature: feature.clone(),
            reason: agreed.missing(feature.name()).map_or(Missing::Unsupported, |m| m.reason),
            update: whose_update(Update::There, here, there),
        });
    }
    let unknown_here = |f: &&WindowFeature| f.feature.missing.is_none() && !names.contains(&f.name());
    if let Some(feature) = theirs.iter().filter(unknown_here).find(|f| f.needed) {
        return Err(Refusal::Needs {
            feature: feature.clone(),
            reason: Missing::Unsupported,
            update: whose_update(Update::Here, here, there),
        });
    }
    Ok(WindowAgreement {
        newer_there: whose_update(Update::There, here, there) == Update::Here,
        newer_here: whose_update(Update::Here, here, there) == Update::There,
        here: here.machine.clone(),
        ours: ours.to_vec(),
        extra: theirs.iter().filter(unknown_here).cloned().collect(),
        agreed,
    })
}

/// What a window on a project on another machine may use.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowAgreement {
    agreed: Agreement,
    here: String,
    ours: Vec<WindowFeature>,
    /// What the far side has and this one doesn't.
    extra: Vec<WindowFeature>,
    newer_there: bool,
    newer_here: bool,
}

impl WindowAgreement {
    /// The project's machine, as sentences call it.
    pub fn machine(&self) -> &str {
        &self.agreed.machine
    }

    /// The far Shelbi's version.
    pub fn shelbi_version(&self) -> &str {
        &self.agreed.shelbi_version
    }

    /// Whether both sides have `feature`.
    pub fn has(&self, feature: &str) -> bool {
        self.agreed.has(feature)
    }

    /// `Ok` when both sides have `feature`, else the sentence a window shows
    /// where it would be used.
    pub fn check(&self, feature: &str) -> Result<(), String> {
        let Some(missing) = self.agreed.missing(feature) else {
            return Ok(());
        };
        if missing.reason == Missing::Unsupported && self.newer_there {
            return Err(format!(
                "Shelbi on {} ({}) does this in a new way. Update Shelbi on {} to use it.",
                missing.machine, missing.shelbi_version, self.here
            ));
        }
        Err(missing.explain())
    }

    /// The one line a window shows about everything it opened without, and
    /// which machine to update. `None` when nothing is missing.
    pub fn notice(&self) -> Option<String> {
        let there = self.machine();
        let (mut update_there, mut update_here, mut off) = (Vec::new(), Vec::new(), Vec::new());
        for feature in &self.ours {
            match self.agreed.missing(feature.name()).map(|m| m.reason) {
                None => {}
                Some(Missing::Unsupported) if self.newer_there => update_here.push(feature.called()),
                Some(Missing::Unsupported) => update_there.push(feature.called()),
                Some(_) => off.push(feature.called()),
            }
        }
        for feature in &self.extra {
            // One this side dropped is no news to its user.
            if !self.newer_here {
                update_here.push(feature.called());
            }
        }
        let mut said = Vec::new();
        for (titles, machine) in [(update_there, there), (update_here, self.here.as_str())] {
            if !titles.is_empty() {
                said.push(format!("Update Shelbi on {machine} to use {} in this window.", list(&titles)));
            }
        }
        if !off.is_empty() {
            said.push(format!("Shelbi on {there} isn't offering {} right now.", list(&off)));
        }
        (!said.is_empty()).then(|| said.join(" "))
    }
}

/// `a`, `a and b`, `a, b and c`.
fn list(items: &[&str]) -> String {
    match items {
        [] => String::new(),
        [one] => one.to_string(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn side(machine: &str, version: &str, features: Vec<WindowFeature>) -> Side {
        Side {
            machine: machine.into(),
            shelbi_version: version.into(),
            features: Some(features),
        }
    }

    fn without(names: &[&str]) -> Vec<WindowFeature> {
        current().into_iter().filter(|f| !names.contains(&f.name())).collect()
    }

    fn with(name: &str, title: &str, needed: bool) -> Vec<WindowFeature> {
        let mut all = current();
        all.push(WindowFeature::new(&(name, title), needed));
        all
    }

    #[test]
    fn each_feature_is_listed_once_and_named_for_the_window() {
        let mut seen = std::collections::BTreeSet::new();
        for f in current() {
            assert!(f.name().starts_with("window."), "{}", f.name());
            assert!(!crate::features::ALL.contains(&f.name()), "{}", f.name());
            assert!(!f.title.is_empty(), "{}", f.name());
            assert!(seen.insert(f.name().to_string()), "{} twice", f.name());
        }
    }

    #[test]
    fn two_versions_with_the_same_features_agree_either_way_round() {
        for (here, there) in [("0.19.0", "0.19.1"), ("0.20.0", "0.19.1"), ("0.19.0", "0.19.0")] {
            let a = agree(&side("this Mac", here, current()), &side("devbox", there, current())).unwrap();
            assert_eq!(a.notice(), None);
            assert!(current().iter().all(|f| a.check(f.name()).is_ok()));
        }
    }

    #[test]
    fn a_missing_optional_feature_says_which_machine_to_update() {
        // The far machine is the older one.
        let a = agree(&side("this Mac", "0.20.0", current()), &side("devbox", "0.19.0", without(&[DOCS, JOBS]))).unwrap();
        assert!(a.has(DIFF) && !a.has(DOCS));
        assert_eq!(
            a.check(DOCS).unwrap_err(),
            "Shelbi on devbox (0.19.0) can't do this yet. Update Shelbi on devbox to use it."
        );
        assert_eq!(a.notice().unwrap(), "Update Shelbi on devbox to use jobs and docs in this window.");

        // This one is: it names what it has never heard of.
        let far = with("window.maps", "maps", false);
        let a = agree(&side("this Mac", "0.19.0", current()), &side("devbox", "0.20.0", far)).unwrap();
        assert_eq!(a.notice().unwrap(), "Update Shelbi on this Mac to use maps in this window.");

        // A newer far side that replaced a feature: updating it wouldn't help.
        let mut far = without(&[DOCS]);
        far.push(WindowFeature::new(&("window.docs_two", "the new docs"), false));
        let a = agree(&side("this Mac", "0.19.0", current()), &side("devbox", "0.20.0", far)).unwrap();
        assert_eq!(
            a.check(DOCS).unwrap_err(),
            "Shelbi on devbox (0.20.0) does this in a new way. Update Shelbi on this Mac to use it."
        );
        assert_eq!(
            a.notice().unwrap(),
            "Update Shelbi on this Mac to use docs and the new docs in this window."
        );
    }

    #[test]
    fn a_feature_turned_off_there_is_not_an_update_away() {
        let mut far = without(&[DROPS]);
        far.push(WindowFeature {
            feature: HubFeature::missing(DROPS, Missing::TurnedOff),
            title: String::new(),
            needed: false,
        });
        let a = agree(&side("this Mac", "0.19.0", current()), &side("devbox", "0.19.0", far)).unwrap();
        assert_eq!(a.check(DROPS).unwrap_err(), "This is turned off in Shelbi on devbox.");
        assert_eq!(a.notice().unwrap(), "Shelbi on devbox isn't offering dropping files on a terminal right now.");
    }

    #[test]
    fn a_missing_needed_feature_refuses_and_names_the_side_to_update() {
        let refusal = |here: Side, there: Side| match agree(&here, &there).unwrap_err() {
            Refusal::Needs { feature, update, .. } => (feature.name().to_string(), update),
            Refusal::TooOld => panic!("both list features"),
        };
        // The far side is older and lacks what this one needs.
        let (feature, update) =
            refusal(side("this Mac", "0.20.0", current()), side("devbox", "0.19.0", without(&[SESSIONS])));
        assert_eq!((feature.as_str(), update), (SESSIONS, Update::There));
        // The far side is newer and needs what this one lacks.
        let (feature, update) =
            refusal(side("this Mac", "0.19.0", current()), side("devbox", "0.20.0", with("window.core", "its core", true)));
        assert_eq!((feature.as_str(), update), ("window.core", Update::Here));
        // The far side is newer and replaced what this one needs.
        let (_, update) =
            refusal(side("this Mac", "0.19.0", current()), side("devbox", "0.20.0", without(&[READ])));
        assert_eq!(update, Update::Here);
        // This side is newer and dropped what the far one needs.
        let (_, update) =
            refusal(side("this Mac", "0.20.0", without(&[READ])), side("devbox", "0.19.0", current()));
        assert_eq!(update, Update::There);
    }

    #[test]
    fn a_machine_that_lists_nothing_is_too_old() {
        let there = Side { machine: "devbox".into(), shelbi_version: "0.18.0".into(), features: None };
        let refused = agree(&side("this Mac", "0.19.0", current()), &there).unwrap_err();
        assert_eq!(refused, Refusal::TooOld);
        assert_eq!(refused.update(), Update::There);
    }

    #[test]
    fn the_list_has_a_pinned_shape_and_reads_with_more_in_it() {
        let json = serde_json::to_value(&current()[0]).unwrap();
        assert_eq!(
            json,
            serde_json::json!({ "name": "window.read", "title": "reading the project", "needed": true })
        );
        let newer = r#"{"name":"window.docs","title":"docs","since":"0.30.0","missing":"on_fire"}"#;
        let read: WindowFeature = serde_json::from_str(newer).unwrap();
        assert_eq!(read.feature.missing, Some(Missing::Other));
        assert!(!read.needed);
    }
}
