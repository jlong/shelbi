//! The requests: reads and writes, each belonging to one feature.
//!
//! On the wire a call is `{"method": "<name>", ...args}`. A method this build
//! doesn't know decodes as [`Call::Unknown`], which the hub refuses with
//! [`crate::ErrorKind::UnknownMethod`]. Arguments are only ever added, each
//! with a default, so an older hub reads a newer client's call as it always
//! did.
//!
//! Every write names the state it expects. The hub refuses it with
//! [`crate::ErrorKind::Stale`] when that is out of date, so a stale screen
//! never overwrites newer work. [`Call::Add`] is the one exception: it makes
//! something new, so there is nothing for it to be stale against.
//!
//! A known method whose arguments don't read (one missing, or of the wrong
//! shape) is answered [`crate::ErrorKind::BadRequest`], not
//! [`crate::ErrorKind::UnknownMethod`]: [`METHODS`] is every method this build
//! knows.

use serde::{Deserialize, Serialize};

use crate::features;
use crate::models::{IssueRevision, ZenState};

/// Every method this build knows, by its wire name.
pub const METHODS: &[&str] = &[
    "machine_summary",
    "projects",
    "needs_you",
    "board",
    "issue",
    "sessions",
    "jobs",
    "review",
    "review_diff",
    "move",
    "accept",
    "send_back",
    "add",
    "edit",
    "start",
    "set_zen",
];

/// One request's call.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "method", rename_all = "snake_case")]
pub enum Call {
    /// The machine as a whole ([`crate::MachineSummary`]).
    MachineSummary,
    /// The machine's projects ([`crate::ProjectInfo`]).
    Projects,
    /// What needs the user ([`crate::NeedsYouItem`]): in `project`, or in
    /// every project when `None`.
    NeedsYou {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        project: Option<String>,
    },
    /// A project's open issues by status ([`crate::Board`]).
    Board { project: String },
    /// One issue, with its body ([`crate::IssueDetail`]).
    Issue { project: String, id: String },
    /// A project's sessions: its orchestrator and workspaces
    /// ([`crate::SessionInfo`]).
    Sessions { project: String },
    /// A project's jobs, running and recently finished ([`crate::JobInfo`]).
    Jobs { project: String },
    /// A review: its summary, checks and changed files ([`crate::Review`]).
    Review { project: String, id: String },
    /// A review's diff ([`crate::ReviewDiff`]).
    ReviewDiff { project: String, id: String },
    /// Move issue `id` to status `to`.
    Move {
        project: String,
        id: String,
        to: String,
        expected: IssueRevision,
    },
    /// Accept review `id`: the gated merge runs. `head` is the commit the
    /// client reviewed ([`crate::Review::head`], [`crate::ReviewDiff::head`];
    /// empty when the hub couldn't name one): the hub refuses the accept as
    /// stale when the branch has moved past it.
    Accept {
        project: String,
        id: String,
        #[serde(default)]
        head: String,
        expected: IssueRevision,
    },
    /// Send review `id` back to its agent with `reason`.
    SendBack {
        project: String,
        id: String,
        reason: String,
        expected: IssueRevision,
    },
    /// Add an issue. Answers its id.
    Add {
        project: String,
        title: String,
        /// Its Markdown body. `None`: the title.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        body: Option<String>,
        /// The status it starts in. `None`: the backlog.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        status: Option<String>,
        /// The workflow. `None`: the project's default.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        workflow: Option<String>,
        /// Land it at the top of its status rather than the end.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        top: bool,
    },
    /// Edit issue `id`'s title or body. A `None` stays as it is. Each one
    /// changed names the text the client started from (`expect_title`,
    /// `expect_body`): the hub refuses the edit as stale when the stored text
    /// differs, so it never overwrites a change the client hasn't seen, even
    /// on a tracker whose revision can't tell.
    Edit {
        project: String,
        id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        body: Option<String>,
        /// The title the new `title` replaces. Needed with `title`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        expect_title: Option<String>,
        /// The body the new `body` replaces. Needed with `body`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        expect_body: Option<String>,
        expected: IssueRevision,
    },
    /// Start issue `id` on a workspace (`None`: the one the hub picks).
    Start {
        project: String,
        id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        workspace: Option<String>,
        expected: IssueRevision,
    },
    /// Set the project's Zen Mode to `to`, when it is `expected` (what the
    /// client last saw). Already at `to` is a success; anything else than
    /// `expected` is refused as stale, and nothing changes.
    SetZen {
        project: String,
        to: ZenState,
        expected: ZenState,
    },
    /// A method this build doesn't know (a newer client's, or one that was
    /// never a method).
    #[serde(other)]
    Unknown,
}

impl Call {
    /// The feature the call belongs to. `None` for [`Call::Unknown`].
    pub fn feature(&self) -> Option<&'static str> {
        Some(match self {
            Call::MachineSummary => features::MACHINE_SUMMARY,
            Call::Projects => features::PROJECTS_LIST,
            Call::NeedsYou { .. } => features::NEEDS_YOU,
            Call::Board { .. } => features::BOARD_READ,
            Call::Issue { .. } => features::ISSUE_READ,
            Call::Sessions { .. } => features::SESSIONS_LIST,
            Call::Jobs { .. } => features::JOBS_LIST,
            Call::Review { .. } => features::REVIEW_READ,
            Call::ReviewDiff { .. } => features::REVIEW_DIFF,
            Call::Move { .. } => features::ISSUES_MOVE,
            Call::Accept { .. } => features::REVIEW_ACCEPT,
            Call::SendBack { .. } => features::REVIEW_SEND_BACK,
            Call::Add { .. } => features::ISSUES_ADD,
            Call::Edit { .. } => features::ISSUES_EDIT,
            Call::Start { .. } => features::ISSUES_START,
            Call::SetZen { .. } => features::ZEN_SET,
            Call::Unknown => return None,
        })
    }

    /// The project the call touches. `None` for a machine-wide call (and for
    /// [`Call::NeedsYou`] across every project).
    pub fn project(&self) -> Option<&str> {
        match self {
            Call::MachineSummary | Call::Projects | Call::Unknown => None,
            Call::NeedsYou { project } => project.as_deref(),
            Call::Board { project }
            | Call::Issue { project, .. }
            | Call::Sessions { project }
            | Call::Jobs { project }
            | Call::Review { project, .. }
            | Call::ReviewDiff { project, .. }
            | Call::Move { project, .. }
            | Call::Accept { project, .. }
            | Call::SendBack { project, .. }
            | Call::Add { project, .. }
            | Call::Edit { project, .. }
            | Call::Start { project, .. }
            | Call::SetZen { project, .. } => Some(project),
        }
    }

    /// Whether the call changes something.
    pub fn is_write(&self) -> bool {
        matches!(
            self,
            Call::Move { .. }
                | Call::Accept { .. }
                | Call::SendBack { .. }
                | Call::Add { .. }
                | Call::Edit { .. }
                | Call::Start { .. }
                | Call::SetZen { .. }
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_built_in_feature_but_changes_has_a_call() {
        let calls = [
            Call::MachineSummary,
            Call::Projects,
            Call::NeedsYou { project: None },
            Call::Board { project: "p".into() },
            Call::Issue { project: "p".into(), id: "i".into() },
            Call::Sessions { project: "p".into() },
            Call::Jobs { project: "p".into() },
            Call::Review { project: "p".into(), id: "i".into() },
            Call::ReviewDiff { project: "p".into(), id: "i".into() },
            Call::Move { project: "p".into(), id: "i".into(), to: "done".into(), expected: IssueRevision::default() },
            Call::Accept { project: "p".into(), id: "i".into(), head: "abc".into(), expected: IssueRevision::default() },
            Call::SendBack { project: "p".into(), id: "i".into(), reason: "r".into(), expected: IssueRevision::default() },
            Call::Add { project: "p".into(), title: "t".into(), body: None, status: None, workflow: None, top: false },
            Call::Edit {
                project: "p".into(),
                id: "i".into(),
                title: Some("t".into()),
                body: None,
                expect_title: Some("old".into()),
                expect_body: None,
                expected: IssueRevision::default(),
            },
            Call::Start { project: "p".into(), id: "i".into(), workspace: None, expected: IssueRevision::default() },
            Call::SetZen { project: "p".into(), to: ZenState::On, expected: ZenState::Off },
        ];
        let covered: Vec<&str> = calls.iter().filter_map(Call::feature).collect();
        for f in features::ALL {
            assert!(covered.contains(f) || *f == features::CHANGES_NOTIFY, "{f} has no call");
        }
        let mut methods = Vec::new();
        for call in &calls {
            let json = serde_json::to_string(call).unwrap();
            assert_eq!(&serde_json::from_str::<Call>(&json).unwrap(), call, "{json}");
            methods.push(serde_json::to_value(call).unwrap()["method"].as_str().unwrap().to_string());
        }
        assert_eq!(methods, METHODS, "METHODS names every method, in order");
    }

    #[test]
    fn a_method_never_heard_of_is_unknown_and_belongs_to_no_feature() {
        for json in [r#"{"method":"quit_shelbi"}"#, r#"{"method":"detach_clients","all":true}"#] {
            let call: Call = serde_json::from_str(json).unwrap();
            assert_eq!(call, Call::Unknown);
            assert_eq!(call.feature(), None);
        }
    }

    #[test]
    fn a_newer_clients_extra_arguments_are_ignored() {
        let call: Call =
            serde_json::from_str(r#"{"method":"board","project":"web","columns":["review"],"sort":"age"}"#).unwrap();
        assert_eq!(call, Call::Board { project: "web".into() });
    }
}
