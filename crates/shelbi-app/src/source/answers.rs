//! Answers a [`ProjectSource`](super::ProjectSource) returns whose readers live
//! in `shelbi-orchestrator`. The types live here, not beside their readers, so
//! the toolkit-free trait can name them (this crate must not depend on the
//! orchestrator); the orchestrator re-exports each at its old path.
//!
//! Serializable like the rest of the read models (`crate::wire`): every field
//! decodes when missing, so a field added later still decodes.

use serde::{Deserialize, Serialize};

/// Everything a client's workspace view shows about a workspace, on any
/// machine: where it lives, its worktree, and the task it is working.
///
/// The JSON shape is pinned by `workspace_details_json_shape_is_pinned`
/// (`shelbi-orchestrator`'s `workspace_session` tests).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WorkspaceDetails {
    /// The machine the workspace is declared on.
    pub machine: String,
    /// Whether that machine is reached over SSH.
    pub is_remote: bool,
    /// Absolute workspace worktree path (on the workspace's machine).
    pub worktree: String,
    /// A remote worktree's `<ssh host>:<path>` address (what Reveal copies,
    /// since there's no local folder to show). `None` for a local workspace.
    pub remote_address: Option<String>,
    /// Display name of the resolved editor (`Vim`, `Helix`, `Zed`, …): for a
    /// remote workspace, the terminal editor its Edit pane runs there.
    pub editor_name: String,
    /// Which of Edit and View Diff open an app instead of a pane (the
    /// orchestrator's `tools::app_tools`). Neither, for a remote workspace: an
    /// app opens local worktrees only, so both open panes on its machine.
    pub apps: shelbi_state::AppTools,
    /// The branch the workspace is on: its in-progress task's branch, else
    /// the worktree's checked-out branch (read on its machine). `None` when
    /// unknown.
    pub branch: Option<String>,
    /// The in-progress task on this workspace, from the published board index.
    pub task: Option<Box<shelbi_state::IssueFile>>,
}

/// Everything a client needs to build its review panel for a task, resolved
/// from durable state in one place (so the client stays thin and the slot
/// resolution matches the spawn path).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ReviewOpenInfo {
    /// The review slot (workspace) the task is loaded on.
    pub slot: String,
    /// Absolute review worktree path (shown truncated, revealed on click).
    pub worktree: String,
    /// Display name of the resolved editor (`Vim`, `Helix`, `Zed`, …).
    pub editor_name: String,
    /// Which of Edit and View Diff open an app instead of a pane.
    pub apps: shelbi_state::AppTools,
    /// Whether the workflow declares a review URL (gates the Browser entry).
    pub has_review_url: bool,
    /// The review server's base URL (the workflow's `review:` template with
    /// the slot's `$PORT` / `$SLOT` substituted), when declared. The browser
    /// opens it with [`review_path`](Self::review_path) joined on.
    pub review_url: Option<String>,
    /// The task's review entry point (`/about`), checked: a value naming
    /// another origin reads as none. Joined onto
    /// [`review_url`](Self::review_url) with [`shelbi_core::join_review_url`].
    pub review_path: Option<String>,
    /// Whether the workflow declares a `ready:` health check for the review
    /// server.
    pub has_health_check: bool,
    /// The slot's machine when it is remote (reached over SSH), `None` for a
    /// local slot.
    pub remote_machine: Option<String>,
    /// The reviewed task as read from the issue store, for the panel's title /
    /// description preview and the full-description popover. `None` when the
    /// store couldn't produce it (the panel degrades to no task info). Boxed
    /// (it's ~500 bytes) to keep the [`ReviewOpenTarget`] variants balanced.
    pub task: Option<Box<shelbi_state::IssueFile>>,
}

/// How a client should open a review-column task, resolved from durable state
/// in one read (`rt-tui-review-load-queued`): either it is already loaded on a
/// review slot (open the interface straight away) or it is still queued and
/// must be loaded onto a slot first.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewOpenTarget {
    /// The task is on a review slot; open the interface with these inputs.
    Serving(ReviewOpenInfo),
    /// The task is a review-column task not yet on a review slot; the client
    /// must load it onto one (the slot picker, then a daemon
    /// [`Load`](shelbi_proto::control::ReviewSessionOp::Load)). `title` is the
    /// card title the picker shows.
    Queued {
        #[serde(default)]
        title: String,
    },
    /// The task hands off a written result (its workflow says `produces:
    /// result`, or reads as one and a result was saved): it opens straight
    /// away, with no review slot and no Review agent, even when its status is
    /// tagged `review` (`Plans/standalone-project-workflows.md` §3). So does
    /// every issue of a project with No Git, whose changes are already in its
    /// folder (§9).
    Result(ResultOpenInfo),
}

/// A result issue's review, as the hub keeps it: the issue, every saved
/// round of its result, and with No Git the files it changed.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ResultOpenInfo {
    /// The issue as read from the issue store, for the title and the
    /// description. `None` when the store couldn't produce it.
    pub task: Option<Box<shelbi_state::IssueFile>>,
    /// Every saved round, oldest first. Empty when none was handed off (a
    /// card moved into review by hand).
    pub rounds: Vec<ResultRound>,
    /// The issue hands off changes, so a result is shown when there is one
    /// and not missed when there isn't.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub result_optional: bool,
    /// What the issue changed in the folder of a project with No Git.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub folder: Option<FolderReview>,
}

/// The folder a No Git issue worked in and what it changed there.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct FolderReview {
    /// The folder, on the hub's machine.
    pub path: String,
    /// `path` as the hub's user reads it (`~/Work/handbook`).
    pub label: String,
    /// `None` when nothing was recorded for the issue (it never started in
    /// the folder, say).
    pub changes: Option<shelbi_state::folder_listing::FolderChanges>,
}

/// One saved round of an issue's result (`shelbi_state::SavedResult`), as a
/// client reads it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResultRound {
    /// 1 for the first handoff, then one more per bounce.
    pub round: u32,
    #[serde(default)]
    pub outcome: shelbi_core::ResultOutcome,
    /// URLs or `docs:` references, as the worker wrote them.
    #[serde(default)]
    pub links: Vec<String>,
    /// The result's Markdown; its first line is the summary.
    #[serde(default)]
    pub body: String,
    /// The workspace that handed it off.
    #[serde(default)]
    pub workspace: Option<String>,
    pub saved_at: chrono::DateTime<chrono::Utc>,
}

impl ResultRound {
    /// The first line of the body, without a leading heading or list mark.
    pub fn summary(&self) -> &str {
        shelbi_core::result::summary_line(&self.body)
    }
}

/// One review-tagged workspace and the active task (if any) currently loaded
/// on it. The "load onto which review workspace?" picker lists *every* review
/// slot with its free/occupied state; eviction lets a load target an occupied
/// slot, so the picker must show them.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ReviewSlot {
    /// The `review`-tagged workspace name.
    pub name: String,
    /// The task currently loaded on this slot, or `None` when it's free.
    pub occupant: Option<ReviewSlotOccupant>,
    /// The issue a pending bump is waiting to load here (its title), so the
    /// picker can say a new bump replaces it. `None` from a hub too old to
    /// know bumps.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pending: Option<String>,
}

/// The task currently occupying a [`ReviewSlot`]: its id (what eviction acts
/// on) and title (what the picker shows in quotes).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ReviewSlotOccupant {
    pub task_id: String,
    pub title: String,
    /// Whether the slot's review agent is mid-turn (or parked on a job it
    /// started), as sampled when the slots were read. `None` when it wasn't
    /// sampled (a hub too old to say).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub busy: Option<bool>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn round_trip<T: Serialize + for<'de> Deserialize<'de> + PartialEq + std::fmt::Debug>(value: &T, json: &str) {
        let encoded = serde_json::to_string(value).unwrap();
        assert_eq!(encoded, json);
        let decoded: T = serde_json::from_str(&encoded).unwrap();
        assert_eq!(&decoded, value);
    }

    #[test]
    fn review_slots_round_trip_and_decode_from_nothing() {
        let slot = ReviewSlot {
            name: "rev-1".into(),
            occupant: Some(ReviewSlotOccupant {
                task_id: "t-7".into(),
                title: "Fix it".into(),
                busy: None,
            }),
            pending: None,
        };
        round_trip(&slot, r#"{"name":"rev-1","occupant":{"task_id":"t-7","title":"Fix it"}}"#);
        let sampled = ReviewSlot {
            name: "rev-1".into(),
            occupant: Some(ReviewSlotOccupant {
                task_id: "t-7".into(),
                title: "Fix it".into(),
                busy: Some(true),
            }),
            pending: Some("Next".into()),
        };
        round_trip(
            &sampled,
            r#"{"name":"rev-1","occupant":{"task_id":"t-7","title":"Fix it","busy":true},"pending":"Next"}"#,
        );
        assert_eq!(serde_json::from_str::<ReviewSlot>("{}").unwrap(), ReviewSlot::default());
    }

    #[test]
    fn review_open_targets_round_trip() {
        round_trip(
            &ReviewOpenTarget::Queued { title: "Queued one".into() },
            r#"{"queued":{"title":"Queued one"}}"#,
        );
        let serving = ReviewOpenTarget::Serving(ReviewOpenInfo {
            slot: "rev-1".into(),
            worktree: "/w".into(),
            editor_name: "Vim".into(),
            review_url: Some("http://localhost:4001".into()),
            review_path: None,
            has_review_url: true,
            ..Default::default()
        });
        let decoded: ReviewOpenTarget =
            serde_json::from_str(&serde_json::to_string(&serving).unwrap()).unwrap();
        assert_eq!(decoded, serving);
        // A field added later is missing from an older answer: it decodes.
        let older: ReviewOpenTarget = serde_json::from_str(r#"{"serving":{"slot":"rev-2"}}"#).unwrap();
        assert!(matches!(older, ReviewOpenTarget::Serving(ref i) if i.slot == "rev-2"));
    }

    #[test]
    fn result_targets_round_trip() {
        let at = chrono::DateTime::parse_from_rfc3339("2026-12-22T10:00:00Z").unwrap().to_utc();
        let target = ReviewOpenTarget::Result(ResultOpenInfo {
            task: None,
            result_optional: true,
            folder: Some(FolderReview {
                path: "/w".into(),
                label: "~/w".into(),
                changes: Some(shelbi_state::folder_listing::FolderChanges {
                    total: 1,
                    files: vec![shelbi_state::folder_listing::Change {
                        path: "a.md".into(),
                        kind: shelbi_state::folder_listing::ChangeKind::Deleted,
                    }],
                    gave_up: false,
                }),
            }),
            rounds: vec![ResultRound {
                round: 1,
                outcome: shelbi_core::ResultOutcome::Failed,
                links: vec!["docs:Plans/auth.md".into()],
                body: "# Deploy failed\n\nRolled back.".into(),
                workspace: Some("bravo".into()),
                saved_at: at,
            }],
        });
        let decoded: ReviewOpenTarget = serde_json::from_str(&serde_json::to_string(&target).unwrap()).unwrap();
        assert_eq!(decoded, target);
        let ReviewOpenTarget::Result(info) = decoded else { unreachable!() };
        assert_eq!(info.rounds[0].summary(), "Deploy failed");
        // Only the round and its time are required.
        let bare: ResultRound =
            serde_json::from_str(r#"{"round":2,"saved_at":"2026-12-22T10:00:00Z"}"#).unwrap();
        assert_eq!(bare.outcome, shelbi_core::ResultOutcome::Succeeded);
    }
}
