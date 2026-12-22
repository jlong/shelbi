//! The board rule a new connection starts with
//! (`Plans/tracker-matching-rules.md` §4.3): everything in the repository or
//! team, what's assigned to the connected account, or what carries a label.
//!
//! ```text
//!  Which issues belong on this board?
//!   ( ) Everything in acme/app                               64 open
//!   (•) Assigned to me                                       48 open
//!   ( ) Labelled …   [ shelbi                          ⌄ ]   12 open
//!   You can add and change rules any time in Settings ▸ Issues.
//! ```
//!
//! [`Starter`] is the pick, and what it writes: no rules, or the one rule
//! [`shelbi_core::matching::starter_rule`] builds. The desktop's guided flow
//! ([`super::flow::TrackerFlow`]) and Settings ▸ Issues in both clients
//! ([`crate::settings::tracker::TrackerForm`]) draw it.

use shelbi_core::matching::starter_rule;
use shelbi_core::LinearConnection;

use super::TrackerChoice;

/// The step's heading, and Settings' section title.
pub const HEADING: &str = "Which issues belong on this board?";
/// The line under it.
pub const SUBHEADING: &str = "You can add and change rules any time in Settings ▸ Issues.";
/// The same in Settings ▸ Issues itself, before the tracker is connected.
pub const SETTINGS_NOTE: &str = "You can add and change rules here once it's connected.";
/// The label option before a label is picked, and its field.
pub const LABELLED: &str = "Labelled…";
pub const LABEL_FIELD: &str = "Label";
pub const CHOOSE_LABEL: &str = "Choose a label";
pub const NO_LABELS: &str = "No labels";
/// Continue (or Connect) on the label option with no label.
pub const LABEL_REQUIRED: &str = "Choose the label whose issues belong on this board.";

/// Which issues a new connection's board starts with.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum StarterKind {
    /// No rules: every open issue in the repository or team.
    #[default]
    Everything,
    /// The connected account's issues.
    Mine,
    /// The issues with one label.
    Labelled,
}

impl StarterKind {
    /// In the order they're offered.
    pub const ALL: [StarterKind; 3] = [StarterKind::Everything, StarterKind::Mine, StarterKind::Labelled];
}

/// The starter as picked. The label is kept while another option is.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Starter {
    kind: StarterKind,
    label: String,
}

impl Starter {
    pub fn kind(&self) -> StarterKind {
        self.kind
    }

    /// The label as picked or typed; empty until one is.
    pub fn label(&self) -> &str {
        &self.label
    }

    pub fn select(&mut self, kind: StarterKind) {
        self.kind = kind;
    }

    /// Pick (or type) the label: the label option is the pick then.
    pub fn set_label(&mut self, label: &str) {
        self.label = label.to_string();
        self.kind = StarterKind::Labelled;
    }

    /// Forget the label (another repository or team has others).
    pub fn clear_label(&mut self) {
        self.label.clear();
    }

    /// The next (or previous) option, wrapping.
    pub fn step(&mut self, forward: bool) {
        let n = StarterKind::ALL.len();
        let at = StarterKind::ALL.iter().position(|k| *k == self.kind).unwrap_or(0);
        self.kind = StarterKind::ALL[if forward { (at + 1) % n } else { (at + n - 1) % n }];
    }

    /// The pick can be connected: the label option needs its label.
    pub fn ready(&self) -> bool {
        self.kind != StarterKind::Labelled || !self.label.trim().is_empty()
    }

    /// An option's words. `source` is what the connection reads
    /// (`acme/app`, `ENG`).
    pub fn title(&self, kind: StarterKind, source: &str) -> String {
        match kind {
            StarterKind::Everything if source.trim().is_empty() => "Everything".into(),
            StarterKind::Everything => format!("Everything in {}", source.trim()),
            StarterKind::Mine => "Assigned to me".into(),
            StarterKind::Labelled => match self.label.trim() {
                "" => LABELLED.into(),
                label => format!("Labelled {label}"),
            },
        }
    }

    fn values(&self) -> (Option<&str>, Option<&str>) {
        match self.kind {
            StarterKind::Everything => (None, None),
            StarterKind::Mine => (None, Some("me")),
            StarterKind::Labelled => (Some(self.label.as_str()), None),
        }
    }

    /// `repo` with this starter's rule.
    pub fn github(&self, repo: &str) -> TrackerChoice {
        let (label, assignee) = self.values();
        TrackerChoice::Github {
            repo: repo.trim().to_string(),
            rules: starter_rule(None, label, assignee).into_iter().collect(),
        }
    }

    /// `conn` with this starter's rule; a project picked with the team is
    /// part of it, so the board has one rule and no older filter fields.
    pub fn linear(&self, conn: &LinearConnection) -> TrackerChoice {
        let (label, assignee) = self.values();
        let mut conn = conn.clone();
        if self.kind != StarterKind::Everything {
            conn.label = label.map(str::to_string);
            conn.assignee = assignee.map(str::to_string);
        }
        TrackerChoice::Linear(conn.with_filters_as_rules())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use shelbi_core::matching::{Condition, Field, FieldCondition, Value};

    fn rules(choice: TrackerChoice) -> Vec<(String, Condition)> {
        let rules = match choice {
            TrackerChoice::Github { rules, .. } => rules,
            TrackerChoice::Linear(conn) => {
                assert!(!conn.has_legacy_filters(), "{conn:?}");
                conn.rules
            }
            TrackerChoice::FileSystem => Vec::new(),
        };
        rules.into_iter().map(|r| (r.name, r.matcher)).collect()
    }

    #[test]
    fn each_option_writes_no_rule_or_the_one_it_names() {
        let mut s = Starter::default();
        assert_eq!(s.kind(), StarterKind::Everything, "a connection's board as it was before rules");
        assert_eq!(s.github(" acme/app "), TrackerChoice::github("acme/app"));
        assert_eq!(s.title(StarterKind::Everything, "acme/app"), "Everything in acme/app");

        s.select(StarterKind::Mine);
        let mine = Condition::Fields(vec![FieldCondition::any_of(Field::Assignee, [Value::Me])]);
        assert_eq!(rules(s.github("acme/app")), vec![("Assigned to me".to_string(), mine)]);

        s.select(StarterKind::Labelled);
        assert!(!s.ready(), "the label is required");
        assert_eq!(s.title(StarterKind::Labelled, ""), LABELLED);
        s.set_label("shelbi");
        assert!(s.ready());
        assert_eq!(s.title(StarterKind::Labelled, ""), "Labelled shelbi");
        let labelled = Condition::Fields(vec![FieldCondition::any_of(Field::Label, [Value::name("shelbi")])]);
        assert_eq!(rules(s.github("acme/app")), vec![("Labelled shelbi".to_string(), labelled)]);
        s.step(true);
        assert_eq!((s.kind(), s.label()), (StarterKind::Everything, "shelbi"), "the label is kept");
        assert!(rules(s.github("acme/app")).is_empty());
    }

    #[test]
    fn a_linear_project_is_part_of_the_rule() {
        let conn = LinearConnection { project: Some("Shelbi".into()), ..LinearConnection::for_team("ENG") };
        let mut s = Starter::default();
        assert_eq!(rules(s.linear(&conn))[0].0, "Project Shelbi");
        assert!(rules(s.linear(&LinearConnection::for_team("ENG"))).is_empty());
        s.select(StarterKind::Mine);
        let both = Condition::Fields(vec![
            FieldCondition::any_of(Field::Project, [Value::name("Shelbi")]),
            FieldCondition::any_of(Field::Assignee, [Value::Me]),
        ]);
        assert_eq!(rules(s.linear(&conn)), vec![("Assigned to me in Shelbi".to_string(), both)]);
    }
}
