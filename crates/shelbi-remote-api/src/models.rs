//! What the reads answer, already shaped for a screen.
//!
//! Every field here reads with a default when it is missing, and every enum a
//! reader may meet a newer value of has a catch-all variant, so an older
//! client reads a newer hub's answer and the reverse. A field is added, never
//! changed or removed.

use serde::{Deserialize, Serialize};
use shelbi_proto::SessionTarget;

/// One reply's answer. On the wire it is `{"answer": "<kind>", ...}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "answer", rename_all = "snake_case")]
pub enum Answer {
    MachineSummary(MachineSummary),
    Projects {
        #[serde(default)]
        projects: Vec<ProjectInfo>,
    },
    NeedsYou {
        #[serde(default)]
        items: Vec<NeedsYouItem>,
        /// Projects that couldn't be read, so what needs the user there
        /// isn't in `items`.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        unread: Vec<UnreadProject>,
    },
    Board(Board),
    Issue(IssueDetail),
    Sessions {
        #[serde(default)]
        sessions: Vec<SessionInfo>,
    },
    Jobs {
        #[serde(default)]
        jobs: Vec<JobInfo>,
    },
    Review(Review),
    ReviewDiff(ReviewDiff),
    /// A write to an issue went through: where it is now, when the hub knows.
    Written {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        revision: Option<IssueRevision>,
    },
    /// An issue was added.
    Added {
        /// Its id, when the hub knows it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
    },
    /// Zen Mode is now `zen`.
    Zen {
        #[serde(default)]
        zen: ZenState,
    },
    /// A kind this build doesn't know.
    #[serde(other)]
    Unknown,
}

/// An issue's state as a client saw it, which a write says it expects: its
/// status id and its `updated_at` (RFC 3339), the stand-in revision.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub struct IssueRevision {
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub updated_at: String,
}

/// The machine as a whole.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct MachineSummary {
    /// The machine's name.
    #[serde(default)]
    pub machine: String,
    /// Its Shelbi version.
    #[serde(default)]
    pub shelbi_version: String,
    /// Whether the hub's daemon is running (writes need it).
    #[serde(default)]
    pub daemon_running: bool,
    /// How many projects it has.
    #[serde(default)]
    pub projects: u32,
    /// How many agents are working now, across projects.
    #[serde(default)]
    pub working: u32,
    /// How many things need the user, across projects.
    #[serde(default)]
    pub needs_you: u32,
}

/// Zen Mode's state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ZenState {
    #[default]
    Off,
    On,
    /// On, held back for now.
    Paused,
    #[serde(other)]
    Other,
}

impl ZenState {
    /// Whether Zen Mode is on, paused counting as on.
    pub fn is_on(self) -> bool {
        matches!(self, ZenState::On | ZenState::Paused)
    }
}

/// One project on the machine.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ProjectInfo {
    /// Its id: what every call names.
    #[serde(default)]
    pub name: String,
    /// What it is called on screen.
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub zen: ZenState,
    /// How many agents are working.
    #[serde(default)]
    pub working: u32,
    /// How many things need the user.
    #[serde(default)]
    pub needs_you: u32,
    /// How many issues are in review.
    #[serde(default)]
    pub in_review: u32,
    /// How many jobs are running.
    #[serde(default)]
    pub running_jobs: u32,
    /// Its project couldn't be read, and why.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// What kind of thing needs the user.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NeedsYouKind {
    /// An agent finished a turn and waits for an answer.
    #[default]
    Question,
    /// A permission dialog is open.
    Permission,
    /// An issue is ready for review.
    Review,
    /// Something failed (a job).
    Failure,
    #[serde(other)]
    Other,
}

/// What a "needs you" item opens.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum NeedsYouTarget {
    /// The project's orchestrator.
    Orchestrator,
    /// A workspace's agent.
    Workspace { workspace: String },
    /// An issue in review.
    Review { id: String },
    /// A job.
    Job { id: String },
    #[default]
    #[serde(other)]
    Other,
}

/// One thing that needs the user.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct NeedsYouItem {
    #[serde(default)]
    pub project: String,
    #[serde(default)]
    pub project_label: String,
    #[serde(default)]
    pub kind: NeedsYouKind,
    #[serde(default)]
    pub target: NeedsYouTarget,
    /// A short line: `alpha is waiting for you`.
    #[serde(default)]
    pub title: String,
    /// The detail: `web-12 finished a turn and needs input.`
    #[serde(default)]
    pub body: String,
    /// The issue it is about.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub issue: Option<String>,
}

/// A project that couldn't be read, and why.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct UnreadProject {
    #[serde(default)]
    pub project: String,
    #[serde(default)]
    pub project_label: String,
    /// Why, in words.
    #[serde(default)]
    pub error: String,
}

/// A project's open issues, by status.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Board {
    #[serde(default)]
    pub project: String,
    /// The statuses, in board order, each with its issues in priority order.
    #[serde(default)]
    pub columns: Vec<BoardColumn>,
    /// Why the board may be out of date or incomplete, for a banner.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub banner: Option<String>,
}

/// One status on the board.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct BoardColumn {
    /// The status id: what a move names.
    #[serde(default)]
    pub id: String,
    /// What it is called on screen.
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub issues: Vec<IssueCard>,
}

/// An issue as a board card shows it.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct IssueCard {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub title: String,
    /// What a write to it says it expects.
    #[serde(default)]
    pub revision: IssueRevision,
    /// The workspace working it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
    /// Its number on its tracker (`#401`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub number: Option<i64>,
}

/// One issue, with its body.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct IssueDetail {
    #[serde(default)]
    pub card: IssueCard,
    /// Its status's label.
    #[serde(default)]
    pub status_label: String,
    /// Its Markdown body.
    #[serde(default)]
    pub body: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workflow: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    #[serde(default)]
    pub depends_on: Vec<String>,
    /// Its pull request.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pr: Option<PullRequest>,
}

/// A pull request.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct PullRequest {
    #[serde(default)]
    pub number: u64,
    #[serde(default)]
    pub url: String,
}

/// What a session is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionKind {
    #[default]
    Orchestrator,
    Workspace,
    Shell,
    #[serde(other)]
    Other,
}

/// What an agent is doing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentState {
    /// Running a turn.
    Working,
    /// Finished a turn; needs the user.
    AwaitingInput,
    /// A permission dialog is open.
    AwaitingPermission,
    /// Finished a turn; a job it started will wake it.
    Waiting,
    /// Paused at a limit or a rate limit.
    Paused,
    /// No work.
    Idle,
    /// Not read yet, or a value this build doesn't know.
    #[default]
    #[serde(other)]
    Unknown,
}

/// One of a project's sessions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionInfo {
    #[serde(default)]
    pub kind: SessionKind,
    /// What it is called on screen: `Orchestrator`, or the workspace.
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub state: AgentState,
    /// The issue it works.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub issue: Option<String>,
    /// The machine it runs on.
    #[serde(default)]
    pub machine: String,
    /// Why it is paused, in a few words.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// What to open with the relay's `session` service to show it.
    #[serde(default = "unknown_target")]
    pub attach: SessionTarget,
}

fn unknown_target() -> SessionTarget {
    SessionTarget::Unknown
}

/// Where a job stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobState {
    #[default]
    Running,
    Succeeded,
    Failed,
    Canceled,
    /// Ended some other way (a watched PR merged or closed, a process exited).
    Ended,
    #[serde(other)]
    Other,
}

/// One job.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct JobInfo {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub state: JobState,
    /// When it started, RFC 3339.
    #[serde(default)]
    pub started_at: String,
    /// When it ended, RFC 3339.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<String>,
    /// How long it was expected to take, in seconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub estimate_secs: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    /// Its last output line, or why it ended.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_line: Option<String>,
    /// The workspace that started it. `None`: the orchestrator.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
}

/// How a review's last round came out.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewOutcome {
    /// No result was handed off.
    #[default]
    None,
    Done,
    Partial,
    Blocked,
    Failed,
    #[serde(other)]
    Other,
}

/// How a changed file changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FileChange {
    #[default]
    Modified,
    Added,
    Deleted,
    Renamed,
    #[serde(other)]
    Other,
}

/// One changed file.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ChangedFile {
    #[serde(default)]
    pub path: String,
    /// Where a renamed file was.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub old_path: Option<String>,
    #[serde(default)]
    pub change: FileChange,
    #[serde(default)]
    pub added: u32,
    #[serde(default)]
    pub removed: u32,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub binary: bool,
}

/// A review: what the agent handed off and what changed.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Review {
    #[serde(default)]
    pub card: IssueCard,
    #[serde(default)]
    pub outcome: ReviewOutcome,
    /// The agent's summary of its last round.
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub branch: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pr: Option<PullRequest>,
    /// The changed files. Empty when they couldn't be read: `files_error`
    /// says why.
    #[serde(default)]
    pub files: Vec<ChangedFile>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub files_error: Option<String>,
    /// The commit `files` were read at: what an accept names
    /// ([`crate::Call::Accept`]). Empty when the changes couldn't be read.
    #[serde(default)]
    pub head: String,
}

/// What a diff line is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LineKind {
    #[default]
    Context,
    Added,
    Removed,
    #[serde(other)]
    Other,
}

/// One diff line.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct DiffLine {
    #[serde(default)]
    pub kind: LineKind,
    #[serde(default)]
    pub text: String,
}

/// One hunk.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct DiffHunk {
    /// Its `@@ ... @@` line.
    #[serde(default)]
    pub header: String,
    #[serde(default)]
    pub lines: Vec<DiffLine>,
}

/// One file's diff.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct FileDiff {
    #[serde(default)]
    pub file: ChangedFile,
    #[serde(default)]
    pub hunks: Vec<DiffHunk>,
}

/// A review's diff, plain and read-only.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ReviewDiff {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub files: Vec<FileDiff>,
    /// Files left out because the diff was too large to send whole.
    #[serde(default)]
    pub omitted: Vec<String>,
    /// The commit the diff was read at: what an accept names
    /// ([`crate::Call::Accept`]).
    #[serde(default)]
    pub head: String,
    /// Why the diff is shorter than the review, for a banner (it was too
    /// large to send whole). `None`: it is all here.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_answer_from_a_newer_hub_still_reads() {
        let a: Answer = serde_json::from_str(
            r#"{"answer":"board","project":"web","sparkle":true,"columns":[
                {"id":"review","label":"Review","color":"green","issues":[
                    {"id":"web-1","title":"T","revision":{"status":"review","updated_at":"x","etag":"e"}}]}]}"#,
        )
        .unwrap();
        let Answer::Board(board) = a else { panic!() };
        assert_eq!(board.columns[0].issues[0].revision.status, "review");
        let a: Answer = serde_json::from_str(r#"{"answer":"weather","sunny":true}"#).unwrap();
        assert_eq!(a, Answer::Unknown);
    }

    #[test]
    fn new_kinds_in_an_answer_fall_back() {
        let s: SessionInfo = serde_json::from_str(
            r#"{"kind":"hologram","name":"x","state":"dreaming","attach":{"kind":"orchestrator"}}"#,
        )
        .unwrap();
        assert_eq!((s.kind, s.state), (SessionKind::Other, AgentState::Unknown));
        let i: NeedsYouItem = serde_json::from_str(r#"{"kind":"prophecy","target":{"kind":"oracle"}}"#).unwrap();
        assert_eq!((i.kind, i.target), (NeedsYouKind::Other, NeedsYouTarget::Other));
    }
}
