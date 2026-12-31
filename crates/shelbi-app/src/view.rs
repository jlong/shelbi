//! View models: plain data for each UI surface, built from the existing
//! `shelbi-state` readers.
//!
//! Every type here is plain, `Clone`, `Send` data — no toolkit types, no
//! IO. A renderer (the TUI today, the desktop app later) draws these; the
//! [`refresh`](crate::refresh) worker is what calls the readers and feeds
//! their output into these builders off the UI thread.
//!
//! The builders are pure functions over already-read data (an
//! `[IssueFile]` board slice, a `[Machine]` list, `[(ErrorLogEntry, bool)]`
//! rows). That is deliberate: it mirrors how the TUI derives its sidebar,
//! kanban, and activity views by filtering one freshly-read board, and it
//! keeps the mapping unit-testable without a `$SHELBI_HOME` or a `gh`.

use std::collections::{BTreeSet, HashMap};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use shelbi_core::{Column, IssuePr, Machine, MachineKind, NavView, Reachability, StatusCategory, WorkspaceSpec};
use shelbi_palette::{Decoration, DecorationColor};
use shelbi_state::awareness::{JobPlace, JobStarter};
use shelbi_state::machine_state::MachineRecord;
use shelbi_state::simulators::{SimState, Simulator};
use shelbi_state::tailnet::Offline;
use shelbi_state::{
    ErrorLogEntry, IssueFile, IssueHome, TrackerOwner, WorkspaceState, WorkspaceStatus,
    ZenModeState,
};

use crate::board::{self, BoardInput, BoardRules, WorkspaceFilter};
use crate::board_search::{BoardSearch, SearchStatus};
use crate::nav::View;
use crate::theme::Tone;

// ---------------------------------------------------------------------------
// Sidebar
// ---------------------------------------------------------------------------

/// The left navigation list.
///
/// Everything a renderer needs to draw the sidebar at parity with the former
/// tmux-runtime sidebar: the fixed nav, the machine-grouped workspace pool
/// (each row carrying its state badge), the review sections (split by
/// lifecycle state), and the footer chrome (zen state, version segment, status
/// line, unread-errors count). The board-derived parts are pure functions over
/// an already-read board slice; the disk-derived parts (badges, review
/// serving-markers, version probe) are filled by the host that owns IO.
///
/// Serializable, like every read model a client draws, so the remote window's
/// query service can send it from the far machine (`crate::wire` pins the JSON
/// shape). `#[serde(default)]` throughout: a field added later still decodes
/// from JSON that lacks it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SidebarModel {
    pub project_label: String,
    pub nav: Vec<NavItem>,
    pub workspaces: Vec<WorkspaceRow>,
    /// Tasks sitting in the review column. The renderer partitions these into
    /// the "Ready for Review" (`Serving` / `Loading`) and "Queued for Review"
    /// (`Pending`) sections by each row's [`ReviewRow::state`].
    pub reviews: Vec<ReviewRow>,
    /// The project config load error (present-but-broken config), surfaced
    /// inline under the Workspaces header instead of silently dropping the
    /// section. `None` for a healthy or genuinely-absent config.
    pub config_error: Option<String>,
    /// True on a cold process whose board hasn't loaded yet — drives the dim
    /// "Loading…" placeholder so the chrome paints instantly.
    pub board_loading: bool,
    /// The last read of the board, or of the project it is in, failed: the
    /// sections are empty because nobody knows what is in them. Not shown;
    /// it keeps a failed read from passing for every workspace and review
    /// having gone ([`SidebarModel::knows_its_rows`]).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub board_failed: bool,
    /// Machines the user has collapsed in the Workspaces tree (their workspace
    /// rows are hidden, the group header shows a count suffix).
    pub collapsed_machines: BTreeSet<String>,
    /// Board freshness banner: `None` for a local or not-yet-probed board. The
    /// desktop footer shows its warnings; the TUI sidebar doesn't show it (its
    /// Issues board does).
    pub board_banner: Option<String>,
    /// Preformatted daemon/CLI version line. `None` until probed. Both clients
    /// show it with the Settings button (tooltip / hover name) and, on a
    /// mismatch, in red in the footer.
    pub daemon_version_line: Option<String>,
    /// True when the probed daemon version differs from the running binary:
    /// the footer shows the version line, red, naming the fix.
    pub daemon_version_mismatch: bool,
    /// Launch-time sidebar status line (the first-run hint or a startup-warning
    /// count). Empty when there is nothing to surface.
    pub status_line: String,
    /// Latest Zen Mode state — drives the footer's green band (On) vs the
    /// hotkey hint (Off / Paused).
    pub zen_mode: ZenModeState,
    pub unread_errors: usize,
    /// Set when the hub daemon has recorded that it isn't in the macOS login
    /// session (the user logged out/in while it kept running, it was started
    /// over SSH, or nobody is logged in at the screen). Carries the
    /// user-facing banner text; the shell paints it as a persistent top banner
    /// in every view. `None` on a healthy session.
    pub session_lost: Option<String>,
    /// The daemon supervisor's status for a dead orchestrator it could not
    /// bring back (e.g. `supervisor gave up: <reason>`), painted on the
    /// sidebar's status row. `None` while the orchestrator is healthy.
    pub orchestrator_status: Option<String>,
    /// How many jobs are running in the project: the ones `shelbi job list`
    /// (without `--all`) shows, which are the Jobs screen's running rows
    /// ([`crate::jobs::running_jobs`]). The Jobs & Reminders nav row shows
    /// it while it is above zero ([`SidebarModel::nav_count`]). Read with the
    /// rest of the sidebar, off the UI thread; `0` from a far machine too old
    /// to send it.
    pub active_jobs: usize,
    /// Those jobs, oldest first, each with what started it: a client shows
    /// them on the pane they belong to ([`crate::panes::pages::Page::jobs`],
    /// [`crate::panes::pages::pane_jobs`]). Read together with
    /// [`SidebarModel::active_jobs`]; empty from a far machine too old to
    /// send them.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub running_jobs: Vec<RunningJob>,
    /// The simulators Shelbi runs on this machine for the project, oldest
    /// first, each with what started it, by the same rules as a job: a client
    /// shows each as a pill on the pane it belongs to, after its jobs
    /// ([`crate::panes::pages::Page::sims`], [`crate::panes::pages::pane_sims`]).
    /// One being stopped is left out. Read with the rest of the sidebar
    /// ([`crate::jobs::running_sims`]); empty from a far machine too old to
    /// send them, and without the ones a newer machine tells of in a way this
    /// build can't read.
    #[serde(default, skip_serializing_if = "Vec::is_empty", deserialize_with = "crate::sim_remote::readable")]
    pub running_sims: Vec<RunningSim>,
    /// The project's pending review bumps (`bump-queued-review`): a queued
    /// issue waiting for a review workspace's agent to finish its turn before
    /// it swaps in, or a bump that failed. Each shows on its issue's Queued
    /// for review row ([`SidebarModel::bump_for`]). Empty from a far machine
    /// too old to send them.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub review_bumps: Vec<ReviewBumpNote>,
}

/// A running job, as the pane it belongs to shows it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RunningJob {
    /// The store id (`j<N>`), which the Jobs screen opens it by.
    pub id: String,
    /// Its `--label`, or a short description of what it runs or watches, on
    /// one line.
    pub label: String,
    /// The worker that started it: its workspace, and the task it served then.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub started_by: Option<JobStarter>,
    /// Where one no worker started comes from: the orchestrator or a split
    /// pane. With neither, the job is nobody's and no pane shows it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub started_in: Option<JobPlace>,
}

impl RunningJob {
    pub fn from_job(job: &shelbi_state::awareness::Job) -> Self {
        RunningJob {
            id: job.id.clone(),
            label: crate::jobs::one_line(&job.display_label()),
            started_by: job.started_by.clone(),
            started_in: job.started_in.clone(),
        }
    }
}

/// A simulator Shelbi runs, as the pill of the pane it belongs to shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunningSim {
    /// The store id (`s3`), which its pane shows it by.
    pub id: String,
    /// The project's machine it runs on, by its name in the project, when
    /// that isn't the hub (`sim-relay`): the hub heard of it from that
    /// machine's relay.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine: Option<String>,
    /// The device's name: `iPhone 17`.
    pub device: String,
    /// Its system: `iOS 26.3`.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub os: String,
    /// Starting, running, or failed and why.
    pub state: SimState,
    /// The worker that started it: its workspace, and the task it served then.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_by: Option<JobStarter>,
    /// Where one no worker started comes from, or the pane it was opened
    /// from: the orchestrator or a split pane. With neither, it is nobody's
    /// and no pane shows it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_in: Option<JobPlace>,
}

impl RunningSim {
    /// `sim`, on the hub's machine.
    pub fn from_sim(sim: &Simulator) -> Self {
        Self::on(None, sim)
    }

    /// `sim`, on `machine` (`None`: the hub's).
    pub fn on(machine: Option<&str>, sim: &Simulator) -> Self {
        RunningSim {
            id: sim.id.clone(),
            machine: machine.map(str::to_string),
            device: sim.device.name.clone(),
            os: sim.device.os.clone(),
            state: sim.state.clone(),
            started_by: sim.started_by.clone(),
            started_in: sim.started_in.clone(),
        }
    }

    /// What its pane and menus go by ([`crate::sim_remote::key`]).
    pub fn key(&self) -> String {
        crate::sim_remote::key(self.machine.as_deref(), &self.id)
    }

    /// Why it failed, once it has.
    pub fn failed(&self) -> Option<&str> {
        match &self.state {
            SimState::Failed { reason } => Some(reason),
            SimState::Starting | SimState::Running => None,
        }
    }
}

/// A pending review bump, as the sidebar shows it on the bumped issue's
/// Queued for review row: a spinner and [`ReviewBumpNote::row_note`] while it
/// waits, the failure once it failed. Activating the row offers to stop it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ReviewBumpNote {
    /// The queued issue being bumped in.
    pub task_id: String,
    /// The review workspace it goes onto.
    pub workspace: String,
    /// The bumped issue's title.
    pub title: String,
    /// The title of the issue the workspace serves, the one it waits on.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub waiting_for: Option<String>,
    /// Why the swap failed. `None` while it waits.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl ReviewBumpNote {
    /// Still waiting (not failed): draw the spinner.
    pub fn is_waiting(&self) -> bool {
        self.error.is_none()
    }

    /// The row's second line: `Waiting for review…` / `Couldn't load onto review`.
    pub fn row_note(&self) -> String {
        if self.is_waiting() {
            format!("Waiting for {}…", self.workspace)
        } else {
            format!("Couldn't load onto {}", self.workspace)
        }
    }

    /// The whole sentence, for the row's tooltip and the dialog: the wait
    /// ([`bump_waiting_message`]), or the failure and what to do next.
    pub fn message(&self) -> String {
        match &self.error {
            None => bump_waiting_message(&self.workspace, &self.title),
            Some(error) => bump_failed_message(&self.workspace, &self.title, error),
        }
    }
}

/// `Waiting for review to finish its turn, then loading "Session reconnect"…`
pub fn bump_waiting_message(workspace: &str, title: &str) -> String {
    format!("Waiting for {workspace} to finish its turn, then loading \"{title}\"…")
}

/// A failed bump: what happened and what to do next.
pub fn bump_failed_message(workspace: &str, title: &str, error: &str) -> String {
    let error = error.trim_end_matches('.');
    format!(
        "Couldn't load \"{title}\" onto {workspace}: {error}. \
         It's still queued: pick a review workspace for it again, or dismiss this."
    )
}

/// A nav row: one of the views Settings ▸ Navigation shows ([`nav_items`]).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct NavItem {
    pub label: String,
    pub view: View,
}

/// A dev workspace row.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct WorkspaceRow {
    pub name: String,
    /// The machine this workspace lives on — used to group rows under a
    /// `▾ <machine>` header when the project declares more than one.
    pub machine: String,
    /// Whether `machine` is a remote (SSH) host.
    pub is_remote: bool,
    /// The task id this workspace is currently working, if any.
    pub current_task: Option<String>,
    /// The agent name (from the task's `agent:` frontmatter), if known.
    pub agent: Option<String>,
    /// Per-workspace state glyph shown in the badge column.
    pub badge: WorkspaceBadge,
    /// Why a [`WorkspaceBadge::Paused`] or [`WorkspaceBadge::LimitReached`]
    /// workspace is paused, in a few words: its runner's own report, such as
    /// an OpenCode pane on a provider limit ([`pause_reason_label`]), or the
    /// limit read off a Claude pane (`Weekly limit · resumes 11pm`,
    /// [`limit_pause_label`]). On a [`WorkspaceBadge::Unknown`] one, for how
    /// long the hub couldn't poll it ([`no_update_label`]). Shown as the row's
    /// right label in place of the agent. `None` when there is no reason to
    /// give.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pause_reason: Option<String>,
    /// The same as a sentence, for a pause with the detail the short label drops
    /// (the reset's timezone): `Stopped at its weekly limit. Continues
    /// automatically at 11pm (America/New_York).` ([`limit_pause_sentence`]).
    /// The row's tooltip, through [`WorkspaceRow::state_detail`]. `None` when
    /// the pause has no reason on record.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pause_detail: Option<String>,
    /// What a [`WorkspaceBadge::Waiting`] workspace waits on, in words
    /// ([`waiting_on_label`]): the Shelbi jobs it started that will wake it,
    /// such as `job j372 · bravo desktop checks`. `None` in any other state,
    /// or when it waits on its runner's own background work, which the hub
    /// can't name. [`WorkspaceRow::state_detail`] reads it as a sentence.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waiting_on: Option<String>,
}

/// A review-column task row.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ReviewRow {
    pub task_id: String,
    pub title: String,
    /// Branch name shown dim on the entry's second line.
    pub branch: String,
    /// `machine:port` URL badge — `Some` only for a `Serving` task.
    pub location: Option<String>,
    /// The `review`-tagged workspace this task is loaded onto, when assigned.
    pub workspace: Option<String>,
    /// Which lifecycle state drives the row's section and glyph.
    pub state: ReviewState,
    /// The issue's number on its GitHub-backed tracker (`#401`), when it has
    /// one. `None` on the file-system backend, or before the daemon's board
    /// index has recorded it.
    pub number: Option<i64>,
    /// The task's pull request, as of the latest board read: what keeps an
    /// open Review panel's PR current.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pr: Option<IssuePr>,
    /// The task's review entry point (`/about`), checked, as of the latest
    /// board read: what keeps an open Review panel's Open Browser current.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_path: Option<String>,
    /// What a result issue handed off, shown where the branch goes. `Some`
    /// marks an issue that opens with no review slot (a result issue, or any
    /// issue of a project with No Git), so its row reads ready
    /// ([`ReviewState::Serving`]) with no location.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<ReviewRowResult>,
}

/// A result issue's review row: the latest round's outcome and summary.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ReviewRowResult {
    /// The latest round's outcome. `None` when no result was handed off (a
    /// card moved into review by hand).
    pub outcome: Option<shelbi_core::ResultOutcome>,
    /// The latest round's summary line; empty with no round.
    pub summary: String,
    /// For an issue of a project with No Git that hands off changes and wrote
    /// no result: how many files it changed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub files: Option<FilesChanged>,
}

/// `50000` as `50,000`.
pub(crate) fn thousands(n: usize) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// How many files a No Git issue changed in the project's folder.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FilesChanged {
    Count(usize),
    /// The folder is too big to list, or wasn't listed.
    Unknown,
}

impl FilesChanged {
    /// `3 files changed`, `No files changed`, `Changes not listed`.
    pub fn label(self) -> String {
        match self {
            FilesChanged::Count(0) => "No files changed".to_string(),
            FilesChanged::Count(1) => "1 file changed".to_string(),
            FilesChanged::Count(n) => format!("{} files changed", thousands(n)),
            FilesChanged::Unknown => "Changes not listed".to_string(),
        }
    }
}

impl ReviewRowResult {
    /// The row's second line: `✓ Deployed v1.8.2.`, `3 files changed`, or
    /// `No result yet`.
    pub fn line(&self) -> String {
        match self.outcome {
            Some(o) if self.summary.is_empty() => format!("{} {o}", o.glyph()),
            Some(o) => format!("{} {}", o.glyph(), self.summary),
            None => self.files.map_or_else(|| "No result yet".to_string(), FilesChanged::label),
        }
    }
}

/// Per-workspace state glyph shown in the sidebar's badge column. The plain
/// data twin of the former tmux-runtime `WorkspaceBadge`; the glyph + colour
/// are the single source both the sidebar renderer and the palette consume so
/// the two surfaces can't drift.
///
/// Defaults to [`WorkspaceBadge::Loading`]: a row decoded without a badge
/// shows "state not read yet", never a made-up state.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkspaceBadge {
    /// ⏵ — the agent is actively running a turn.
    Working,
    /// ? — finished a turn and sitting at the prompt, needing the user.
    AwaitingInput,
    /// ⋯ — finished a turn, but a job it started or background work it holds
    /// will wake it without the user ([`WorkspaceState::Waiting`]). Busy for
    /// every purpose but display: never notifies, never idle capacity.
    Waiting,
    /// ⚠ — a permission dialog is up.
    AwaitingPermission,
    /// ⏸ — the runner paused and will carry on by itself: a transient
    /// provider rate limit it retries on a schedule
    /// ([`WorkspaceState::Paused`] with a retry time).
    Paused,
    /// ✋ — the runner stopped at a usage limit (Claude's weekly or session
    /// limit, an OpenCode provider's free or quota limit) and can't continue
    /// until it resets ([`WorkspaceState::Paused`] on a limit). Still holds its
    /// task: never idle capacity.
    LimitReached,
    /// · — no in-flight task assigned.
    Idle,
    /// … — state not read yet: the row comes from the project's config (a
    /// cold project switch paints its workspace rows before the first board /
    /// status read lands), and the real badge replaces it within ~one refresh.
    #[default]
    Loading,
    /// ○ — state unknown, so what the row last read may no longer be true.
    /// Either the hub hasn't been able to poll the workspace for a while
    /// (`pause_reason` says for how long), or the hub daemon is unreachable: a
    /// client draws that over its model while its link is down
    /// ([`SidebarModel::with_statuses_unknown`], [`crate::daemon_link`]).
    Unknown,
}

impl WorkspaceBadge {
    /// Single-char glyph — paired with one trailing space in the renderer.
    pub fn glyph(self) -> &'static str {
        match self {
            WorkspaceBadge::Working => "⏵",
            WorkspaceBadge::AwaitingInput => "?",
            WorkspaceBadge::Waiting => "⋯",
            WorkspaceBadge::AwaitingPermission => "⚠",
            WorkspaceBadge::Paused => "⏸",
            WorkspaceBadge::LimitReached => "✋",
            WorkspaceBadge::Idle => "·",
            WorkspaceBadge::Loading => "…",
            WorkspaceBadge::Unknown => "○",
        }
    }

    /// Colour the glyph paints in.
    pub fn decoration_color(self) -> DecorationColor {
        match self {
            WorkspaceBadge::Working => DecorationColor::Green,
            WorkspaceBadge::AwaitingInput => DecorationColor::Yellow,
            WorkspaceBadge::Waiting => DecorationColor::Blue,
            WorkspaceBadge::AwaitingPermission => DecorationColor::Red,
            WorkspaceBadge::Paused | WorkspaceBadge::LimitReached => DecorationColor::Yellow,
            WorkspaceBadge::Idle | WorkspaceBadge::Loading | WorkspaceBadge::Unknown => {
                DecorationColor::DarkGray
            }
        }
    }

    pub fn decoration(self) -> Decoration {
        Decoration {
            glyph: self.glyph().to_string(),
            color: self.decoration_color(),
        }
    }
}

/// Which of the three review lifecycle states a [`ReviewRow`] is in. `Serving`
/// and `Loading` both read "Ready for Review" (the slot is already assigned —
/// serving shows a ✓, loading a ▶ with no ✓ yet); `Pending` reads "Queued for
/// Review" (no slot yet).
///
/// Defaults to [`ReviewState::Pending`], the state that claims nothing about a
/// slot or a server.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewState {
    /// The review slot's dev server is confirmed up. Ready for Review, ✓, with
    /// the `machine:port` location.
    Serving,
    /// Assigned to a review slot but the server isn't confirmed serving yet.
    /// Ready for Review, ▶, no ✓ and no location yet.
    Loading,
    /// In Review but not yet assigned to any review slot. Queued for Review, ·.
    #[default]
    Pending,
}

impl ReviewState {
    /// Glyph + colour for the entry's badge — the single source shared with the
    /// palette so the ✓ is gated on serving, never on section membership.
    pub fn decoration(self) -> Decoration {
        match self {
            ReviewState::Serving => Decoration {
                glyph: "✓".into(),
                color: DecorationColor::Cyan,
            },
            ReviewState::Loading => Decoration {
                glyph: "▶".into(),
                // Muted `#7a7a7a`, not yellow: a still-starting review is quiet
                // chrome, not an alert. A loading glyph only shows while the
                // review session is actually coming up.
                color: DecorationColor::Muted,
            },
            ReviewState::Pending => Decoration {
                glyph: "·".into(),
                color: DecorationColor::DarkGray,
            },
        }
    }
}

impl WorkspaceRow {
    /// The right-aligned label on the workspace's row: the agent's name in
    /// title case, `idle` with no task, nothing for a skeleton row whose
    /// state hasn't been read yet (its `…` badge carries that), or `—` while
    /// its state is unknown (`No update 7m` when the hub couldn't poll it).
    pub fn right_label(&self) -> String {
        if self.badge == WorkspaceBadge::Unknown {
            return self.pause_reason.clone().unwrap_or_else(|| crate::daemon_link::UNKNOWN_MARK.to_string());
        }
        if matches!(self.badge, WorkspaceBadge::Paused | WorkspaceBadge::LimitReached) {
            if let Some(reason) = &self.pause_reason {
                return reason.clone();
            }
        }
        match &self.agent {
            Some(a) => title_case(a),
            None if self.badge == WorkspaceBadge::Loading => String::new(),
            None => "idle".to_string(),
        }
    }
}

impl WorkspaceRow {
    /// The row's state as a sentence when the glyph alone doesn't say enough:
    /// what a Waiting workspace waits on (`Waiting on job j372 · bravo
    /// desktop checks`). For a tooltip or a subtitle; `None` otherwise.
    pub fn state_detail(&self) -> Option<String> {
        match (&self.badge, &self.waiting_on) {
            (WorkspaceBadge::Waiting, Some(on)) => Some(format!("Waiting on {on}")),
            (WorkspaceBadge::Paused | WorkspaceBadge::LimitReached, _) => self
                .pause_detail
                .clone()
                .or_else(|| self.pause_reason.as_ref().map(|r| format!("Paused: {r}"))),
            (WorkspaceBadge::Unknown, _) => {
                Some(self.pause_detail.clone().unwrap_or_else(|| crate::daemon_link::UNKNOWN_STATUS_TIP.to_string()))
            }
            _ => None,
        }
    }
}

/// The right label of a workspace the hub couldn't poll for `age` (`7m`).
pub fn no_update_label(age: &str) -> String {
    format!("No update {age}")
}

/// [`no_update_label`] as a sentence, for a tooltip or a subtitle.
pub fn no_update_sentence(machine: &str, age: &str) -> String {
    format!("No update from {machine} for {age}, so what it's doing isn't known.")
}

/// What a waiting workspace waits on, from the running jobs it started
/// (`(id, label)`, oldest first): `job j372 · bravo desktop checks` for one
/// (just `job j372` without a label), `2 jobs · j372, j375` for several.
/// `None` with none.
pub fn waiting_on_label<'a>(jobs: impl IntoIterator<Item = (&'a str, Option<&'a str>)>) -> Option<String> {
    let jobs: Vec<_> = jobs.into_iter().collect();
    match jobs.as_slice() {
        [] => None,
        [(id, label)] => Some(match label.map(str::trim).filter(|l| !l.is_empty()) {
            Some(label) => format!("job {id} · {label}"),
            None => format!("job {id}"),
        }),
        many => {
            let ids: Vec<&str> = many.iter().map(|(id, _)| *id).collect();
            Some(format!("{} jobs · {}", many.len(), ids.join(", ")))
        }
    }
}

impl WorkspaceBadge {
    /// The state in words, for a header or tooltip beside the glyph.
    pub fn label(self) -> &'static str {
        match self {
            WorkspaceBadge::Working => "Working",
            WorkspaceBadge::AwaitingInput => "Awaiting input",
            WorkspaceBadge::Waiting => "Waiting",
            WorkspaceBadge::AwaitingPermission => "Needs permission",
            WorkspaceBadge::Paused => "Paused",
            WorkspaceBadge::LimitReached => "Usage limit reached",
            WorkspaceBadge::Idle => "Idle",
            WorkspaceBadge::Loading => "Loading",
            WorkspaceBadge::Unknown => "Unknown",
        }
    }
}

// ---------------------------------------------------------------------------
// Workspace view
// ---------------------------------------------------------------------------

/// What a workspace view resolved about its workspace's task, read off the UI
/// thread (`shelbi_orchestrator::workspace_session::workspace_details`). The
/// sidebar row carries the live state and the task id; this carries what the
/// row doesn't: the title, the branch, the body.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WorkspaceDetailsInfo {
    /// The in-progress task's id and title, when the workspace has one.
    pub task: Option<(String, String)>,
    /// The task's markdown body (the description the header's More opens).
    pub body: String,
    /// The branch: the task's, else the worktree's (on its machine).
    pub branch: Option<String>,
    /// The worktree path on the workspace's machine.
    pub worktree: String,
    /// A remote worktree's `<ssh host>:<path>`, what the folder row copies
    /// in place of revealing it (there is no local folder). `None` when local.
    pub remote_address: Option<String>,
    /// The resolved editor's display name (`Vim`, ...).
    pub editor_name: String,
    /// Which of Edit and View Diff open an app instead of a pane.
    pub apps: shelbi_state::AppTools,
    /// The task's pull request, when it has one (the panel's PR row).
    pub pr: Option<IssuePr>,
}

/// The header above a workspace's agent: which task it is working (id and
/// title), on which branch and machine, and its live state. Built from the
/// sidebar's [`WorkspaceRow`] (live: the state and the task id move with every
/// refresh) and the resolved [`WorkspaceDetailsInfo`] (the title and branch,
/// read once per task).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceHeader {
    pub name: String,
    /// The task id, when the workspace is working one.
    pub task_id: Option<String>,
    /// The task's title, once resolved for *that* task (a title read for the
    /// previous task is never shown under a new id).
    pub title: Option<String>,
    pub branch: Option<String>,
    pub machine: String,
    pub is_remote: bool,
    /// The agent's display name (`Developer`), when the row knows it.
    pub agent: Option<String>,
    /// The live state: the sidebar's badge, so the two never disagree.
    pub state: WorkspaceBadge,
}

impl WorkspaceHeader {
    /// The header for `row`, filling the title (and the task's branch) from
    /// `details` only when they describe the task the row says is running.
    pub fn build(row: &WorkspaceRow, details: Option<&WorkspaceDetailsInfo>) -> Self {
        let task_details = details.and_then(|d| d.task.as_ref());
        let same_task = matches!(
            (row.current_task.as_deref(), task_details),
            (Some(id), Some((resolved, _))) if id == resolved
        );
        let title = if same_task {
            task_details.map(|(_, title)| title.clone())
        } else {
            None
        };
        // A branch resolved for a different task (or for the worktree while
        // idle) is stale once the row moves on.
        let details_current = same_task || (row.current_task.is_none() && task_details.is_none());
        let branch = details
            .filter(|_| details_current)
            .and_then(|d| d.branch.clone());
        WorkspaceHeader {
            name: row.name.clone(),
            task_id: row.current_task.clone(),
            title,
            branch,
            machine: row.machine.clone(),
            is_remote: row.is_remote,
            agent: row.agent.as_deref().map(title_case),
            state: row.badge,
        }
    }

    /// Whether `details` is out of date for this header: the row names a task
    /// the details don't describe (or the reverse), so the view re-reads them.
    pub fn needs_details(row: &WorkspaceRow, details: Option<&WorkspaceDetailsInfo>) -> bool {
        let resolved = details.and_then(|d| d.task.as_ref()).map(|(id, _)| id.as_str());
        details.is_none() || row.current_task.as_deref() != resolved
    }

    /// The task line: `id  title`, the id alone until the title resolves, or
    /// `None` while idle.
    pub fn task_line(&self) -> Option<String> {
        let id = self.task_id.as_ref()?;
        Some(match &self.title {
            Some(title) if !title.is_empty() => format!("{id}  {title}"),
            _ => id.clone(),
        })
    }

    /// The location line: `machine · branch`, with the branch dropped when
    /// unknown and `(remote)` marking a machine reached over SSH.
    pub fn location_line(&self) -> String {
        let mut machine = self.machine.clone();
        if self.is_remote {
            machine.push_str(" (remote)");
        }
        match &self.branch {
            Some(branch) if !branch.is_empty() => format!("{machine} · {branch}"),
            _ => machine,
        }
    }

    /// The state badge as the sidebar draws it, plus its words.
    pub fn state_decoration(&self) -> Decoration {
        self.state.decoration()
    }
}

/// The nav row for `view`: its sidebar label and the view it opens. Jobs &
/// Reminders opens the Jobs segment ([`View::Jobs`]); its row stays
/// highlighted on the Reminders segment too ([`NavItem::shows`]).
pub fn nav_item(view: NavView) -> NavItem {
    let (label, view) = match view {
        NavView::Orchestrator => ("Orchestrator", View::Session("orch".into())),
        NavView::Issues => ("Issues", View::Issues),
        NavView::JobsReminders => (JOBS_REMINDERS_LABEL, View::Jobs),
        NavView::Docs => ("Documentation", View::Docs),
        NavView::Changelog => ("Changelog", View::Changelog),
    };
    NavItem {
        label: label.into(),
        view,
    }
}

/// The Jobs & Reminders nav row's label.
pub const JOBS_REMINDERS_LABEL: &str = "Jobs & Reminders";

/// The nav rows for `views`, in the order they come in (Settings ▸
/// Navigation picks and orders them: [`shelbi_core::NavConfig::shown`]),
/// each once.
pub fn nav_items(views: &[NavView]) -> Vec<NavItem> {
    let mut seen = Vec::with_capacity(views.len());
    for v in views {
        if !seen.contains(v) {
            seen.push(*v);
        }
    }
    seen.into_iter().map(nav_item).collect()
}

/// The nav a project with no `nav:` setting shows: the orchestrator chat,
/// the issues board, the docs, the changelog. The other views (Jobs &
/// Reminders, Activity, Machines) are reachable from the command palette.
pub fn default_nav_items() -> Vec<NavItem> {
    nav_items(&NavView::DEFAULTS)
}

impl NavItem {
    /// Whether this row is the one for `shown` (the view in the main area):
    /// its own view, or for Jobs & Reminders either of its segments.
    pub fn shows(&self, shown: &View) -> bool {
        match (&self.view, shown) {
            (View::Jobs, View::Reminders) => true,
            (mine, shown) => mine == shown,
        }
    }
}

impl SidebarModel {
    /// Whether the nav lists a row for `view` (as [`NavItem::shows`] reads
    /// it): a view left off it keeps no chord or hotkey.
    pub fn nav_shows(&self, view: &View) -> bool {
        self.nav.iter().any(|n| n.shows(view))
    }

    /// The count `item`'s nav row shows: the running jobs on Jobs &
    /// Reminders while there are any. `None` (no number, no empty badge, no
    /// `0`) for every other row and for Jobs & Reminders with nothing running.
    pub fn nav_count(&self, item: &NavItem) -> Option<usize> {
        match item.view {
            View::Jobs if self.active_jobs > 0 => Some(self.active_jobs),
            _ => None,
        }
    }
}

/// What a screen reader hears for a nav row: its label, then its count in
/// words (`Jobs & Reminders, 3 running jobs`). The label alone without one.
pub fn nav_accessible_label(label: &str, count: Option<usize>) -> String {
    match count {
        Some(1) => format!("{label}, 1 running job"),
        Some(n) => format!("{label}, {n} running jobs"),
        None => label.to_string(),
    }
}

/// Uppercase the first character of a lowercase identifier (`developer` →
/// `Developer`). Empty input is preserved.
pub fn title_case(s: &str) -> String {
    let mut chars = s.chars();
    match chars.next() {
        Some(c) => c.to_uppercase().collect::<String>() + chars.as_str(),
        None => String::new(),
    }
}

/// One laid-out sidebar row: the flat, ordered list every renderer draws, so
/// the TUI and the desktop app show the same items in the same order with the
/// same labels. Built by [`SidebarModel::rows`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SidebarRow {
    /// A fixed nav builtin, with the count it shows at its right
    /// ([`SidebarModel::nav_count`]): `None` draws no number at all.
    Nav { label: String, view: View, count: Option<usize> },
    /// A section header (`Workspaces`, `Ready for Review`, `Queued for Review`).
    Section(String),
    /// A present-but-broken project config, shown under the Workspaces header.
    ConfigError(String),
    /// Vertical breathing room between sections.
    Blank,
    /// The dim "Loading…" placeholder of a cold board.
    Loading,
    /// A machine group header (only when the project spans several machines).
    MachineGroup {
        name: String,
        collapsed: bool,
        total: usize,
        active: usize,
    },
    /// A dev workspace.
    Workspace {
        name: String,
        badge: WorkspaceBadge,
        /// The right-aligned label ([`WorkspaceRow::right_label`]).
        right_label: String,
        /// Indented under a machine group header.
        indent: bool,
    },
    /// A review-column task (a two-line entry: title, then `⎇ branch`).
    Review {
        task_id: String,
        title: String,
        branch: String,
        location: Option<String>,
        state: ReviewState,
        /// A result issue's outcome and summary, drawn in place of the
        /// branch.
        result: Option<ReviewRowResult>,
    },
}

/// What a selectable [`SidebarRow`] opens.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SidebarTarget {
    /// A nav builtin's view.
    View(View),
    /// A dev workspace, by name.
    Workspace(String),
    /// A review-column task, by id.
    Review(String),
    /// A machine group header: toggles its collapse state.
    Machine(String),
}

impl SidebarRow {
    /// Whether keyboard selection stops on this row. Headers, blanks, the
    /// loading placeholder and the config error are skipped.
    pub fn is_selectable(&self) -> bool {
        self.target().is_some()
    }

    /// What opening this row does, or `None` for a non-selectable row.
    pub fn target(&self) -> Option<SidebarTarget> {
        match self {
            SidebarRow::Nav { view, .. } => Some(SidebarTarget::View(view.clone())),
            SidebarRow::MachineGroup { name, .. } => Some(SidebarTarget::Machine(name.clone())),
            SidebarRow::Workspace { name, .. } => Some(SidebarTarget::Workspace(name.clone())),
            SidebarRow::Review { task_id, .. } => Some(SidebarTarget::Review(task_id.clone())),
            SidebarRow::Section(_)
            | SidebarRow::ConfigError(_)
            | SidebarRow::Blank
            | SidebarRow::Loading => None,
        }
    }
}

impl SidebarModel {
    /// A zero-IO sidebar for `project`: the fixed nav, the raw project name,
    /// and the board-loading flag. Painted the instant a cold project switch
    /// lands, before any read for the target project has finished, so the
    /// chrome shows the target project immediately and data cascades in.
    pub fn skeleton(project: &str) -> SidebarModel {
        SidebarModel {
            project_label: project.to_string(),
            nav: default_nav_items(),
            workspaces: Vec::new(),
            reviews: Vec::new(),
            config_error: None,
            board_loading: true,
            board_failed: false,
            collapsed_machines: BTreeSet::new(),
            board_banner: None,
            daemon_version_line: None,
            daemon_version_mismatch: false,
            status_line: String::new(),
            zen_mode: ZenModeState::Off,
            unread_errors: 0,
            session_lost: None,
            orchestrator_status: None,
            active_jobs: 0,
            running_jobs: Vec::new(),
            running_sims: Vec::new(),
            review_bumps: Vec::new(),
        }
    }

    /// This model as a client draws it while the hub daemon is unreachable:
    /// every workspace's live state [`WorkspaceBadge::Unknown`], with what
    /// only the live state knew (a pause reason, what it waits on) dropped.
    /// The rows, their tasks and the reviews stay as last read.
    pub fn with_statuses_unknown(&self) -> SidebarModel {
        let mut model = self.clone();
        for w in &mut model.workspaces {
            w.badge = WorkspaceBadge::Unknown;
            w.pause_reason = None;
            w.pause_detail = None;
            w.waiting_on = None;
        }
        model
    }

    /// The footer's status row text: the orchestrator supervisor's failure
    /// (`Orchestrator: <status>`, painted red) takes the row while there is one,
    /// else [`SidebarModel::status_line`]. Empty means no status row.
    pub fn footer_status(&self) -> String {
        match &self.orchestrator_status {
            Some(status) => format!("Orchestrator: {status}"),
            None => self.status_line.clone(),
        }
    }

    /// Whether the workspaces and reviews listed are all there are: the board
    /// is read, and neither it nor the project's config failed to.
    pub fn knows_its_rows(&self) -> bool {
        !self.board_loading && !self.board_failed && self.config_error.is_none()
    }

    /// The pending (or failed) bump of review issue `task_id`, if any.
    pub fn bump_for(&self, task_id: &str) -> Option<&ReviewBumpNote> {
        self.review_bumps.iter().find(|b| b.task_id == task_id)
    }

    /// Lay the model out as the ordered row list: the fixed nav, then the
    /// machine-grouped workspace pool (or the config-error / loading
    /// placeholder), then the Ready / Queued review sections. Each section
    /// header and its rows drop together when empty.
    pub fn rows(&self) -> Vec<SidebarRow> {
        let mut rows: Vec<SidebarRow> = self
            .nav
            .iter()
            .map(|nav| SidebarRow::Nav {
                label: nav.label.clone(),
                view: nav.view.clone(),
                count: self.nav_count(nav),
            })
            .collect();

        // Cold board, nothing loaded yet: a dim "Loading…" placeholder.
        if self.board_loading {
            rows.push(SidebarRow::Blank);
            rows.push(SidebarRow::Loading);
            return rows;
        }

        if let Some(message) = &self.config_error {
            rows.push(SidebarRow::Blank);
            rows.push(SidebarRow::Section("Workspaces".into()));
            rows.push(SidebarRow::ConfigError(message.clone()));
        } else if !self.workspaces.is_empty() {
            rows.push(SidebarRow::Blank);
            rows.push(SidebarRow::Section("Workspaces".into()));
            // Group by machine when the project declares more than one; a
            // single-machine project collapses to a flat list.
            let mut machines: Vec<&str> = Vec::new();
            for w in &self.workspaces {
                if !machines.contains(&w.machine.as_str()) {
                    machines.push(&w.machine);
                }
            }
            let workspace_row = |w: &WorkspaceRow, indent: bool| SidebarRow::Workspace {
                name: w.name.clone(),
                badge: w.badge,
                right_label: w.right_label(),
                indent,
            };
            if machines.len() > 1 {
                for machine in machines {
                    let on_machine: Vec<&WorkspaceRow> = self
                        .workspaces
                        .iter()
                        .filter(|w| w.machine == machine)
                        .collect();
                    let collapsed = self.collapsed_machines.contains(machine);
                    rows.push(SidebarRow::MachineGroup {
                        name: machine.to_string(),
                        collapsed,
                        total: on_machine.len(),
                        active: on_machine
                            .iter()
                            .filter(|w| w.current_task.is_some())
                            .count(),
                    });
                    if !collapsed {
                        rows.extend(on_machine.into_iter().map(|w| workspace_row(w, true)));
                    }
                }
            } else {
                rows.extend(self.workspaces.iter().map(|w| workspace_row(w, false)));
            }
        }

        let review_row = |r: &ReviewRow| SidebarRow::Review {
            task_id: r.task_id.clone(),
            title: r.title.clone(),
            branch: r.branch.clone(),
            location: r.location.clone(),
            state: r.state,
            result: r.result.clone(),
        };
        // Ready for Review: Serving / Loading rows (already on a slot).
        let ready: Vec<&ReviewRow> = self
            .reviews
            .iter()
            .filter(|r| r.state != ReviewState::Pending)
            .collect();
        if !ready.is_empty() {
            rows.push(SidebarRow::Blank);
            rows.push(SidebarRow::Section("Ready for Review".into()));
            rows.extend(ready.into_iter().map(review_row));
        }
        // Queued for Review: Pending rows (waiting for a free slot).
        let queued: Vec<&ReviewRow> = self
            .reviews
            .iter()
            .filter(|r| r.state == ReviewState::Pending)
            .collect();
        if !queued.is_empty() {
            rows.push(SidebarRow::Blank);
            rows.push(SidebarRow::Section("Queued for Review".into()));
            rows.extend(queued.into_iter().map(review_row));
        }

        rows
    }

    /// Build the sidebar from one already-read board slice, mirroring the
    /// TUI's approach of filtering the single board rather than making a
    /// second round trip.
    ///
    /// `workspace_names` is the project's declared workspace pool; each
    /// row's `current_task` / `agent` is derived from any board task
    /// assigned to that workspace and sitting in an active (non-terminal,
    /// non-review) column.
    pub fn from_board(
        project_label: impl Into<String>,
        board: &[IssueFile],
        workspace_names: &[String],
        zen_on: bool,
        unread_errors: usize,
    ) -> SidebarModel {
        let review = Column::review();
        let reviews = board
            .iter()
            .filter(|f| f.task.column == review)
            .map(|f| ReviewRow {
                task_id: f.task.id.clone(),
                title: f.task.title.clone(),
                // Structural builder: no project/orchestrator context, so the
                // branch falls back to the task's recorded branch (or the
                // `user/<id>` default) and every row reads Queued/Pending with
                // no serving location. A host with IO overrides these.
                branch: f
                    .task
                    .branch
                    .clone()
                    .unwrap_or_else(|| format!("user/{}", f.task.id)),
                location: None,
                workspace: None,
                state: ReviewState::Pending,
                number: None,
                pr: None,
                review_path: f.task.review_path(),
                result: None,
            })
            .collect();

        let workspaces = workspace_names
            .iter()
            .map(|name| {
                let task = board.iter().find(|f| {
                    f.task.assigned_to.as_deref() == Some(name.as_str())
                        && f.task.column.category() == StatusCategory::Active
                });
                let current_task = task.map(|f| f.task.id.clone());
                // Without a `status.yaml` read the badge is a structural guess:
                // a workspace with an active task reads Working, otherwise Idle.
                let badge = if current_task.is_some() {
                    WorkspaceBadge::Working
                } else {
                    WorkspaceBadge::Idle
                };
                WorkspaceRow {
                    name: name.clone(),
                    machine: String::new(),
                    is_remote: false,
                    current_task,
                    agent: task.and_then(|f| f.task.param_str("agent").map(str::to_string)),
                    badge,
                    pause_reason: None,
                    pause_detail: None,
                    waiting_on: None,
                }
            })
            .collect();

        SidebarModel {
            project_label: project_label.into(),
            nav: default_nav_items(),
            workspaces,
            reviews,
            config_error: None,
            board_loading: false,
            board_failed: false,
            collapsed_machines: BTreeSet::new(),
            board_banner: None,
            daemon_version_line: None,
            daemon_version_mismatch: false,
            status_line: String::new(),
            zen_mode: if zen_on {
                ZenModeState::On
            } else {
                ZenModeState::Off
            },
            unread_errors,
            // The structural builder is fed pre-read board data and does no disk
            // IO of its own; the richer disk builder reads the hub-global marker
            // and sets this (`sidebar_model::read_sidebar_model`).
            session_lost: None,
            orchestrator_status: None,
            active_jobs: 0,
            running_jobs: Vec::new(),
            running_sims: Vec::new(),
            review_bumps: Vec::new(),
        }
    }
}

// ---------------------------------------------------------------------------
// Issues board
// ---------------------------------------------------------------------------

/// The kanban board, ready to draw: the visible columns (each with its cards
/// in board order), plus the board-level chrome. Built by
/// [`IssuesModel::build`] from a [`BoardInput`] and the active
/// [`BoardFilters`]; every decision in it (which columns, which column a card
/// sits in, card order, what a card shows) comes from [`crate::board`], so the
/// TUI and the desktop board agree.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct IssuesModel {
    pub columns: Vec<IssueColumn>,
    /// The board label: the project's `display_name`, else its slug.
    pub title: String,
    /// True while no warm read has landed (a cold index): paint the columns
    /// with a loading state instead of empty lanes that look real.
    pub loading: bool,
    /// The board freshness banner, when the index lags or is cached.
    pub banner: Option<String>,
    /// "Connected · acme/app" while the project's issues come from an
    /// external tracker (`tracker-connect`); `None` on the local board.
    pub connection: Option<String>,
    /// The last read's error, for the status line.
    pub error: Option<String>,
    /// True until the first terminal-history page lands, while no read has
    /// failed: the done column is still filling (the open board never waits
    /// on it).
    pub done_loading: bool,
    /// Why the done column has no history, when the first read failed and no
    /// page has landed since: the column shows it with a retry in place of
    /// the loading row. The board keeps re-reading on its refresh cadence.
    pub done_error: Option<String>,
    /// The history shown is old and the tracker couldn't be read to replace
    /// it: said above the cards ([`crate::board::stale_history_note`]), with a
    /// way to retry. `None` while an old page's refresh is merely running.
    pub done_stale: Option<shelbi_state::StaleHistory>,
    /// The done column offers "load more": more terminal history, or, while
    /// a remote search's results show, more of them.
    pub has_more_done: bool,
    /// The text search's state for the search box (searching, the match
    /// count, the local-results notice), or `None` with no query.
    pub search: Option<SearchStatus>,
    /// Whether cards carry their workflow-name badge (more than one workflow
    /// loaded and no workflow filter).
    pub show_workflow_badges: bool,
    /// The active filters' chip labels.
    pub workflow_filter_label: String,
    pub workspace_filter_label: String,
}

/// A column definition: one status from `workflows/statuses.yaml`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ColumnDef {
    pub status_id: String,
    pub status_name: String,
    pub category: StatusCategory,
}

/// A rendered column with its cards.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IssueColumn {
    pub status_id: String,
    pub status_name: String,
    /// The header label (`IN PROGRESS`), see [`crate::board::column_label`].
    pub label: String,
    pub category: StatusCategory,
    /// Renders as the narrow collapsed strip (empty, or the user collapsed it).
    pub collapsed: bool,
    pub cards: Vec<IssueCard>,
}

/// A card on the board.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IssueCard {
    pub id: String,
    pub title: String,
    /// The body's first prose paragraph as plain text, the card's excerpt
    /// ([`crate::board::card_summary`]); empty when the body has none.
    pub summary: String,
    /// True when a dependency is not yet done (renders the lock badge).
    pub blocked: bool,
    /// The meta-line branch: the task's own branch, or a resolved
    /// `base_branch` template ([`crate::board::card_branch`]).
    pub branch: Option<String>,
    /// The task's own `workflow:` field, as written.
    pub workflow: Option<String>,
    /// The workflow the card belongs to (its own, else the project default).
    pub workflow_name: String,
    /// The workspace the card is assigned to (`assigned_to`, no `@`).
    pub assignee: Option<String>,
    /// Whose the issue is on a remote tracker, or `None` on a filesystem board
    /// (no ownership). A card that isn't the user's is marked, and isn't offered
    /// to start ([`IssueCard::startable`]).
    pub tracker_owner: Option<TrackerOwner>,
    /// Where the issue lives: Shelbi's board ([`IssueHome::Local`]) or the
    /// tracker, with its identifier (`ENG-123`, `#123`) and url.
    pub home: IssueHome,
    pub priority: u32,
    /// Dependency badges, in `depends_on` order.
    pub depends_on: Vec<DepBadge>,
    /// The column the card buckets under (its status resolved against its
    /// workflow).
    pub status_id: String,
    /// The status as stored (`Issue::column`) and `updated_at` as RFC3339:
    /// the state this card was read at, which a mutation carries so the daemon
    /// refuses it if another client changed the issue first.
    pub stored_status: String,
    pub updated_at: String,
    /// The issue's estimate while it is active, or `None` (no estimate, or not
    /// active): the card's progress bar ([`crate::estimate`]).
    pub estimate: Option<crate::estimate::IssueEstimate>,
}

/// One `depends_on` entry and where that dependency stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DepBadge {
    pub id: String,
    /// The dependency's status id, or `None` when it isn't on the board.
    pub status: Option<String>,
    pub done: bool,
}

/// The view-only filters a client applies over the board. The workflow
/// filter is per-session; the workspace filter is persisted in `state.json`
/// (the client reads it back through [`BoardInput::workspace_filter`]). The
/// text search is per-session too.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BoardFilters {
    pub workflow: Option<String>,
    pub workspace: Option<WorkspaceFilter>,
    /// The board's text search ([`board::card_matches_search`]): blank
    /// shows every card.
    pub search: String,
}

/// A card's tracker mark (`Plans/tracker-per-workflow.md` [D16], U5): for an
/// issue that lives in the tracker, its backend (the client draws its mark)
/// and its identifier (`ENG-482`, `#123`; the tracker's name when the store
/// gave none). `None` for a local issue, which is drawn as a card always was.
pub fn tracker_tag(home: &IssueHome) -> Option<(shelbi_core::IssueTrackerBackend, String)> {
    let backend = home.backend()?;
    let text = match home.identifier() {
        Some(id) => id.to_string(),
        None => crate::settings::workflows::tracker_title(backend)
            .unwrap_or(backend.as_str())
            .to_string(),
    };
    Some((backend, text))
}

impl IssueCard {
    /// The card's tracker mark and identifier, or `None` for a local card
    /// ([`tracker_tag`]).
    pub fn tracker_tag(&self) -> Option<(shelbi_core::IssueTrackerBackend, String)> {
        tracker_tag(&self.home)
    }

    /// Whether the board offers to start this card: always on a filesystem
    /// board, and on a remote tracker only when it's assigned to the user, or
    /// is one that starting assigns to them (starting someone else's takes the
    /// explicit `issue start --take`).
    pub fn startable(&self) -> bool {
        start_refusal(&self.id, self.tracker_owner.as_ref()).is_none()
    }

    /// Why the board won't start this card, for the status line, or `None`
    /// when it will ([`IssueCard::startable`]).
    pub fn start_refusal(&self) -> Option<String> {
        start_refusal(&self.id, self.tracker_owner.as_ref())
    }

    /// The expected state a mutation of this card carries.
    pub fn expected(&self) -> shelbi_proto::control::ExpectedState {
        shelbi_proto::control::ExpectedState {
            status: self.stored_status.clone(),
            updated_at: self.updated_at.clone(),
        }
    }
}

impl IssuesModel {
    /// Render a board: every visible column (from `statuses.yaml`, narrowed by
    /// the workflow filter) with the cards that bucket under it, filtered by
    /// workspace and workflow, in board order (priority, or newest-first in a
    /// done column).
    pub fn build(input: &BoardInput, filters: &BoardFilters) -> IssuesModel {
        Self::build_searched(input, filters, &BoardSearch::local(&filters.search))
    }

    /// [`IssuesModel::build`] under a [`BoardSearch`]: which cards show is the
    /// search's call ([`BoardSearch::shows`]) rather than a local filter of
    /// `filters.search`. While the tracker's results show, "load more" pages
    /// them and the done column isn't waiting on history.
    pub fn build_searched(
        input: &BoardInput,
        filters: &BoardFilters,
        search: &BoardSearch,
    ) -> IssuesModel {
        let rules = input.rules();
        let tasks = input.tasks();
        let by_id: HashMap<String, Column> = tasks
            .iter()
            .map(|f| (f.task.id.clone(), f.task.column.clone()))
            .collect();
        let workflow_filter = filters.workflow.as_deref();
        let resolved: Vec<String> = tasks
            .iter()
            .map(|tf| rules.resolved_status_id(&tf.task))
            .collect();
        let columns = input
            .columns(workflow_filter)
            .into_iter()
            .map(|def| {
                let mut members: Vec<&IssueFile> = tasks
                    .iter()
                    .zip(&resolved)
                    .filter(|(tf, status)| {
                        status.as_str() == def.status_id
                            && filters
                                .workspace
                                .as_ref()
                                .is_none_or(|f| f.matches(tf.task.assigned_to.as_deref()))
                            && workflow_filter.is_none_or(|w| rules.workflow_name(&tf.task) == w)
                    })
                    .map(|(tf, _)| tf)
                    .collect();
                board::sort_column_cards(def.category, &mut members);
                let cards: Vec<IssueCard> = members
                    .into_iter()
                    .map(|tf| card_for(tf, &by_id, &rules, &def.status_id, input))
                    .filter(|c| search.shows(&c.title, &c.id, c.branch.as_deref()))
                    .collect();
                let collapsed = input
                    .expansion(workflow_filter, &def.status_id)
                    .is_collapsed(cards.len());
                IssueColumn {
                    label: board::column_label(&def.status_name),
                    status_id: def.status_id,
                    status_name: def.status_name,
                    category: def.category,
                    collapsed,
                    cards,
                }
            })
            .collect();
        IssuesModel {
            columns,
            title: input.display_name.clone().unwrap_or_default(),
            loading: input.loading,
            banner: input.banner.clone(),
            connection: input.connection.as_deref().map(crate::tracker_connect::import_copy::connected),
            error: input.error.clone(),
            done_loading: input.closed.filling() && !search.showing_results(),
            done_error: input
                .closed
                .failure()
                .filter(|_| !search.showing_results())
                .map(str::to_string),
            done_stale: input.closed.stale().filter(|_| !search.showing_results()).cloned(),
            has_more_done: match search.status() {
                Some(status) if search.showing_results() => status.has_more,
                _ => input.closed.has_more(),
            },
            search: search.status(),
            show_workflow_badges: board::show_card_workflow_label(
                input.workflows.len(),
                filters.workflow.is_some(),
            ),
            workflow_filter_label: filters
                .workflow
                .clone()
                .unwrap_or_else(|| "All workflows".to_string()),
            workspace_filter_label: filters
                .workspace
                .as_ref()
                .map(WorkspaceFilter::label)
                .unwrap_or_else(|| "All workspaces".to_string()),
        }
    }

    /// The card with `id`, wherever it sits.
    pub fn card(&self, id: &str) -> Option<&IssueCard> {
        self.columns
            .iter()
            .flat_map(|c| c.cards.iter())
            .find(|c| c.id == id)
    }

    /// `(column, row)` of the card with `id`.
    pub fn position(&self, id: &str) -> Option<(usize, usize)> {
        self.columns.iter().enumerate().find_map(|(ci, col)| {
            col.cards
                .iter()
                .position(|c| c.id == id)
                .map(|ri| (ci, ri))
        })
    }
}

/// The task detail: the issue's frontmatter fields and its markdown body, as
/// the board's detail view (the TUI's popover, the desktop's task detail)
/// shows them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskDetailModel {
    pub id: String,
    pub title: String,
    /// The stored status id and its display label (`IN PROGRESS`).
    pub status_id: String,
    pub status_label: String,
    /// The status's name as the workflow spells it (`In Progress`).
    pub status_name: String,
    pub category: StatusCategory,
    pub priority: u32,
    pub assignee: Option<String>,
    /// Whose the issue is on a remote tracker ([`IssueCard::tracker_owner`]).
    pub tracker_owner: Option<TrackerOwner>,
    pub branch: Option<String>,
    pub workflow_name: String,
    pub depends_on: Vec<DepBadge>,
    pub blocked: bool,
    /// The task's pull request ([`crate::board::task_pr`]): number and link,
    /// and its state and CI when known.
    pub pr: Option<IssuePr>,
    /// The issue's estimate while it is active ([`IssueCard::estimate`]): the
    /// Estimate property row.
    pub estimate: Option<crate::estimate::IssueEstimate>,
    /// The session its agent runs, while a slot holds the issue: its id, and
    /// whether a relaunch brings it back.
    pub agent_session: Option<crate::agent_session::AgentSessionInfo>,
    /// `YYYY-MM-DD HH:MM UTC`.
    pub created: String,
    pub updated: String,
    /// The markdown body.
    pub body: String,
    /// Why the issue is on the board ([`BoardInput::board_reason`]): the line
    /// under the tracker identifier and the trace it expands to. `None` with
    /// no board rules.
    pub board_reason: Option<BoardReason>,
}

/// Why an issue is on the board (`Plans/tracker-matching-rules.md` §5): the
/// issue pane's line, and the per-rule trace it expands to. Built from the
/// board index with no API call ([`BoardInput::board_reason`]); the same
/// words `shelbi issue why` prints.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BoardReason {
    /// "On the board through My work, Triage"; "Held: no longer matches,
    /// kept while alpha is working on it"; "A local issue: board rules don't
    /// apply".
    pub line: String,
    /// The issue no longer matches the rules and is kept while work is under
    /// way (shown as a warning).
    pub held: bool,
    /// Each rule's conditions checked against the issue
    /// ([`shelbi_core::matching::trace_rows`]); empty for a local issue.
    pub rows: Vec<shelbi_core::matching::TraceRow>,
    /// What the rules give the issue ("Workflow: bugfix (from Bugs from
    /// support)"), when a rule sets something.
    pub attrs: Option<String>,
}

impl BoardReason {
    /// The pane's reason for `why`.
    pub fn from_why(why: &shelbi_core::matching::IssueWhy) -> Self {
        BoardReason {
            line: why.outcome.pane_line(),
            held: matches!(why.outcome, shelbi_core::matching::WhyOutcome::Held { .. }),
            rows: why.trace.as_ref().map(shelbi_core::matching::trace_rows).unwrap_or_default(),
            attrs: why.trace.as_ref().and_then(shelbi_core::matching::attrs_line),
        }
    }
}

/// Why a board won't start issue `id` with this tracker owner: it is someone
/// else's, or unassigned, on a remote tracker (starting it takes the explicit
/// `issue start --take` claim). `None` when it's the user's, when starting it
/// assigns it to them, or when the board has no ownership (filesystem). Shared by both clients' Start affordances.
pub fn start_refusal(id: &str, owner: Option<&TrackerOwner>) -> Option<String> {
    let owner = owner.filter(|o| !o.is_mine())?;
    let whose = match owner {
        TrackerOwner::ClaimOnStart => return None,
        TrackerOwner::Unassigned => "unassigned on the tracker".to_string(),
        TrackerOwner::Unknown(_) => "not known to be yours (your tracker login is unresolved)"
            .to_string(),
        other => format!("assigned to {}", other.label()),
    };
    Some(format!(
        "{id} is {whose}; run `shelbi issue start {id} --take` to claim and start it"
    ))
}

/// What a detail says beside whose issue `id` is: that starting it assigns it
/// to the user, or that it isn't theirs and how to claim it. `None` for the
/// user's own.
pub fn owner_note(id: &str, owner: &TrackerOwner) -> Option<String> {
    match owner {
        TrackerOwner::Me => None,
        TrackerOwner::ClaimOnStart => Some("starting it assigns it to you".to_string()),
        _ => Some(format!("not yours: `shelbi issue start {id} --take` claims it")),
    }
}

impl TaskDetailModel {
    /// Whether the detail offers Start ([`IssueCard::startable`]).
    pub fn startable(&self) -> bool {
        start_refusal(&self.id, self.tracker_owner.as_ref()).is_none()
    }

    /// The detail of issue `id` on `input`'s board, or `None` when it is no
    /// longer there.
    pub fn build(input: &BoardInput, id: &str) -> Option<TaskDetailModel> {
        let tasks = input.tasks();
        let tf = tasks.iter().find(|tf| tf.task.id == id)?;
        let by_id: HashMap<String, Column> = tasks
            .iter()
            .map(|f| (f.task.id.clone(), f.task.column.clone()))
            .collect();
        let rules = input.rules();
        let status_id = rules.resolved_status_id(&tf.task);
        let card = card_for(tf, &by_id, &rules, &status_id, input);
        let status = input
            .project_statuses
            .statuses
            .iter()
            .find(|st| st.id == status_id);
        let task = &tf.task;
        let status_name = status
            .map(|st| st.name.clone())
            .unwrap_or_else(|| task.column.default_status_name().to_string());
        Some(TaskDetailModel {
            id: task.id.clone(),
            title: task.title.clone(),
            status_label: board::column_label(&status_name),
            status_name,
            category: status.map(|st| st.category).unwrap_or(task.column.category()),
            status_id,
            priority: task.priority,
            assignee: card.assignee,
            tracker_owner: card.tracker_owner,
            branch: card.branch,
            workflow_name: card.workflow_name,
            depends_on: card.depends_on,
            blocked: card.blocked,
            pr: board::task_pr(task),
            estimate: card.estimate,
            agent_session: input.agent_session(&task.id).cloned(),
            created: task.created_at.format("%Y-%m-%d %H:%M UTC").to_string(),
            updated: task.updated_at.format("%Y-%m-%d %H:%M UTC").to_string(),
            body: tf.body.clone(),
            board_reason: input.board_reason(&task.id),
        })
    }
}

fn card_for(
    tf: &IssueFile,
    by_id: &HashMap<String, Column>,
    rules: &BoardRules<'_>,
    status_id: &str,
    input: &BoardInput,
) -> IssueCard {
    let task = &tf.task;
    let workflow_name = rules.workflow_name(task).to_string();
    IssueCard {
        id: task.id.clone(),
        title: task.title.clone(),
        summary: board::card_summary(&tf.body),
        blocked: task.is_blocked(by_id),
        branch: board::card_branch(task, rules.workflows, &workflow_name),
        workflow: task.workflow.clone(),
        workflow_name,
        assignee: task.assigned_to.clone(),
        tracker_owner: input.tracker_owner(tf),
        home: tf.home.clone(),
        priority: task.priority,
        depends_on: task
            .depends_on
            .iter()
            .map(|dep| {
                let status = by_id.get(dep);
                DepBadge {
                    id: dep.clone(),
                    status: status.map(|c| c.as_str().to_string()),
                    done: status.is_some_and(|c| c.category() == StatusCategory::Done),
                }
            })
            .collect(),
        status_id: status_id.to_string(),
        stored_status: task.column.as_str().to_string(),
        updated_at: task.updated_at.to_rfc3339(),
        estimate: input.estimate(&task.id),
    }
}

// ---------------------------------------------------------------------------
// Machines
// ---------------------------------------------------------------------------

/// The machines view: every machine the project declares, each with every
/// workspace that lives on it (review slots included). Shared by the TUI's
/// machines view and the desktop's; `shelbi_orchestrator::machines_model`
/// reads the inputs and [`MachinesModel::build`] maps them.
///
/// Serializable for the remote window (see [`SidebarModel`]).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct MachinesModel {
    /// The project's display name (or label), for the view's title.
    pub display_name: Option<String>,
    pub machines: Vec<MachineRow>,
}

/// A machine and the workspaces on it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MachineRow {
    #[serde(default)]
    pub name: String,
    #[serde(default = "crate::wire::default_machine_kind")]
    pub kind: MachineKind,
    /// SSH host, when this is a remote machine.
    #[serde(default)]
    pub host: Option<String>,
    #[serde(default)]
    pub is_local: bool,
    /// Capability tags declared on the machine.
    #[serde(default)]
    pub tags: Vec<String>,
    /// The resolved remote `shelbi` binary (path + version) once `shelbi
    /// machine setup` has run for it. `None` for a local machine or a remote
    /// not set up yet.
    #[serde(default)]
    pub remote: Option<MachineRecord>,
    /// Live reachability, folded in from a [`ReachabilityProber`]
    /// (`fold_reachability`). A local machine is the hub itself: always
    /// [`Reachability::Reachable`] and never probed. A remote reads
    /// [`Reachability::Unknown`] ("checking…") until its first probe lands.
    ///
    /// [`ReachabilityProber`]: crate::reachability::ReachabilityProber
    #[serde(default)]
    pub reachability: Reachability,
    /// What the user has to do about this machine, on a line of its own under
    /// the heading ([`CUT_OFF_NOTICE`], [`approval_notice`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notice: Option<String>,
    #[serde(default)]
    pub workspaces: Vec<MachineWorkspace>,
}

/// What a machine whose connection was replaced under its workers says, until
/// none of them is left.
pub const CUT_OFF_NOTICE: &str = "Workers here can't report back. Restart them when you can.";

/// What a machine says while a sign-in to it waits for someone to open `link`.
pub fn approval_notice(link: &str) -> String {
    format!("Needs approval. Approve the sign-in on Tailscale: {link}")
}

impl MachineRow {
    /// Whether `w` waits for this machine to come back: Tailscale says the
    /// machine is offline and the workspace has no work on it.
    fn waits_for_machine(&self, w: &MachineWorkspace) -> bool {
        let is_offline = matches!(self.reachability, Reachability::Unreachable { offline: Some(_), .. });
        is_offline && w.state.is_none() && w.assignment == SlotAssignment::Idle
    }

    /// The badge of `w`, a workspace on this machine: its observed state
    /// ([`workspace_state_badge`]), or `offline` where that would be `idle` and
    /// the machine is offline.
    pub fn workspace_badge(&self, w: &MachineWorkspace) -> (&'static str, Tone) {
        match self.waits_for_machine(w) {
            true => (OFFLINE, Tone::DarkGray),
            false => workspace_state_badge(w.state),
        }
    }

    /// [`MachineWorkspace::task_cell`] of `w`, a workspace on this machine, or
    /// `offline` as [`Self::workspace_badge`] says.
    pub fn task_cell(&self, w: &MachineWorkspace) -> String {
        if self.waits_for_machine(w) { OFFLINE.to_string() } else { w.task_cell() }
    }
}

/// What a workspace with nothing to do is while its machine is offline.
const OFFLINE: &str = "offline";

/// A workspace under its machine.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct MachineWorkspace {
    pub name: String,
    /// Whether this is a `review`-tagged slot.
    pub is_review_slot: bool,
    /// The hub poller's last observed state (`status.yaml`), or `None` when
    /// the workspace has none yet.
    pub state: Option<WorkspaceState>,
    /// The task the observed status names, if any.
    pub current_task: Option<String>,
    /// What the workspace is assigned, as `shelbi workspace list` reads it from
    /// the board.
    pub assignment: SlotAssignment,
    /// The agent `shelbi workspace list` shows: the in-progress task's
    /// `agent:` (default `developer`), `review` for a serving review slot.
    /// `None` when idle.
    pub agent: Option<String>,
    /// The agent CLI that task's agent runs on (`Claude`, `Codex`, or a
    /// generic runner's command name), resolved the way dispatch resolves
    /// it. `None` when idle.
    pub runner: Option<String>,
    /// The assigned task's title, when the board has it.
    pub task_title: Option<String>,
    /// The assigned task's branch.
    pub branch: Option<String>,
    /// For a review slot holding a review task: its server state and URL.
    pub review: Option<ReviewSlot>,
}

impl MachineWorkspace {
    /// The assignment as `<status>: <task title>` (`in_progress: Add project
    /// switching`, `review: Desktop application`), or `idle`. Falls back to
    /// the ids ([`SlotAssignment::cell`]) when the board has no title, or
    /// when a diverged board assigns several in-progress tasks.
    pub fn task_cell(&self) -> String {
        let title = self.task_title.as_deref();
        match (&self.assignment, title) {
            (SlotAssignment::InProgress(ids), Some(title)) if ids.len() == 1 => {
                format!("in_progress: {title}")
            }
            (SlotAssignment::Review(_), Some(title)) => format!("review: {title}"),
            (assignment, _) => assignment.cell(),
        }
    }
}

/// A workspace's assignment, matching `shelbi workspace list`'s STATE cell.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SlotAssignment {
    /// Nothing assigned.
    #[default]
    Idle,
    /// In-progress task(s) assigned to it (normally one; more means the board
    /// diverged, and the cell shows them all).
    InProgress(Vec<String>),
    /// A review slot serving (or loading) a review-column task.
    Review(String),
}

impl SlotAssignment {
    /// The STATE cell text `shelbi workspace list` prints for this assignment:
    /// `in_progress: <ids>`, `review: <id>`, or `idle`.
    pub fn cell(&self) -> String {
        match self {
            SlotAssignment::Idle => "idle".to_string(),
            SlotAssignment::InProgress(ids) => format!("in_progress: {}", ids.join(", ")),
            SlotAssignment::Review(id) => format!("review: {id}"),
        }
    }

    /// The task the slot holds (the first one, for a diverged board).
    pub fn task(&self) -> Option<&str> {
        match self {
            SlotAssignment::Idle => None,
            SlotAssignment::InProgress(ids) => ids.first().map(String::as_str),
            SlotAssignment::Review(id) => Some(id),
        }
    }
}

/// A review slot's server: whether it is up and where.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ReviewSlot {
    pub task_id: String,
    /// [`ReviewState::Serving`] once the server is confirmed up, else
    /// [`ReviewState::Loading`].
    pub state: ReviewState,
    /// The review URL (the workflow's `review:` template with `$PORT`/`$SLOT`
    /// substituted, and the task's review path joined on), when the workflow
    /// declares one.
    pub url: Option<String>,
}

impl ReviewSlot {
    /// `serving` or `starting`.
    pub fn label(&self) -> &'static str {
        match self.state {
            ReviewState::Serving => "serving",
            _ => "starting",
        }
    }
}

/// Everything [`MachinesModel::build`] maps: plain data the host has already
/// read (the project's declarations, the machine records, the workspace
/// statuses, the board's in-progress tasks, and the resolved review slots).
#[derive(Debug, Clone, Default)]
pub struct MachinesInput {
    pub display_name: Option<String>,
    pub machines: Vec<Machine>,
    /// The project's workspaces, each with whether it is a review slot.
    pub workspaces: Vec<(WorkspaceSpec, bool)>,
    pub records: HashMap<String, MachineRecord>,
    /// Machine name -> [`MachineRow::notice`].
    pub notices: HashMap<String, String>,
    pub statuses: HashMap<String, WorkspaceStatus>,
    /// The board's in-progress tasks.
    pub in_progress: Vec<IssueFile>,
    /// Review slot name -> the review task it holds.
    pub review_slots: HashMap<String, ReviewSlot>,
    /// Task id -> the task's branch (as the orchestrator names it).
    pub branches: HashMap<String, String>,
    /// Task id -> title, for tasks in neither `in_progress` (review tasks).
    pub titles: HashMap<String, String>,
    /// Task id -> the runner its agent launches on (`Claude`, `Codex`, ...).
    pub runners: HashMap<String, String>,
}

/// The default agent `shelbi workspace list` shows for a task with no
/// `agent:`.
pub const DEFAULT_TASK_AGENT: &str = "developer";
/// The agent `shelbi workspace list` shows for a review slot.
pub const REVIEW_SLOT_AGENT: &str = "review";

impl MachinesModel {
    /// Map the read inputs. Machines keep their declared order and each
    /// lists its workspaces in declared order.
    pub fn build(input: &MachinesInput) -> MachinesModel {
        let machines = input
            .machines
            .iter()
            .map(|m| {
                let is_local = m.kind == MachineKind::Local;
                let workspaces = input
                    .workspaces
                    .iter()
                    .filter(|(w, _)| w.machine == m.name)
                    .map(|(w, review)| machine_workspace(input, w, *review))
                    .collect();
                MachineRow {
                    name: m.name.clone(),
                    kind: m.kind,
                    host: m.host.clone(),
                    is_local,
                    tags: m.tags.clone(),
                    remote: if is_local {
                        None
                    } else {
                        let host = m.host.as_deref().unwrap_or(&m.name);
                        input
                            .records
                            .get(&m.name)
                            .filter(|r| r.is_for_host(host))
                            .cloned()
                    },
                    reachability: if is_local {
                        Reachability::Reachable
                    } else {
                        Reachability::Unknown
                    },
                    notice: input.notices.get(&m.name).cloned(),
                    workspaces,
                }
            })
            .collect();
        MachinesModel {
            display_name: input.display_name.clone(),
            machines,
        }
    }

    /// The `(machine, ssh host)` pairs a reachability prober should probe:
    /// the remotes only (a local machine is never probed). An SSH machine with
    /// no explicit host is reached by its name, as `Machine::host()` does.
    pub fn probe_targets(&self) -> Vec<(String, String)> {
        self.machines
            .iter()
            .filter(|m| !m.is_local)
            .map(|m| {
                let host = m.host.clone().unwrap_or_else(|| m.name.clone());
                (m.name.clone(), host)
            })
            .collect()
    }

    /// Overlay a prober's latest results onto the remotes. A remote with no
    /// result yet keeps [`Reachability::Unknown`].
    pub fn fold_reachability(&mut self, results: &HashMap<String, Reachability>) {
        for m in &mut self.machines {
            if m.is_local {
                continue;
            }
            if let Some(r) = results.get(&m.name) {
                m.reachability = r.clone();
            }
        }
    }

    /// Every workspace, in render order, as `(machine index, workspace index)`.
    pub fn workspace_positions(&self) -> Vec<(usize, usize)> {
        self.machines
            .iter()
            .enumerate()
            .flat_map(|(mi, m)| (0..m.workspaces.len()).map(move |wi| (mi, wi)))
            .collect()
    }

    /// Total workspaces across every machine.
    pub fn workspace_count(&self) -> usize {
        self.machines.iter().map(|m| m.workspaces.len()).sum()
    }
}

fn machine_workspace(input: &MachinesInput, w: &WorkspaceSpec, is_review_slot: bool) -> MachineWorkspace {
    let status = input.statuses.get(&w.name);
    let mine: Vec<&IssueFile> = input
        .in_progress
        .iter()
        .filter(|tf| tf.task.assigned_to.as_deref() == Some(w.name.as_str()))
        .collect();
    let review = input.review_slots.get(&w.name).cloned();
    // `shelbi workspace list` precedence: an in-progress assignment, else a
    // review slot's task, else idle.
    let (assignment, agent) = if let Some(first) = mine.first() {
        let agent = first
            .task
            .param_str("agent")
            .unwrap_or(DEFAULT_TASK_AGENT)
            .to_string();
        (
            SlotAssignment::InProgress(mine.iter().map(|tf| tf.task.id.clone()).collect()),
            Some(agent),
        )
    } else if let Some(r) = &review {
        (
            SlotAssignment::Review(r.task_id.clone()),
            Some(REVIEW_SLOT_AGENT.to_string()),
        )
    } else {
        (SlotAssignment::Idle, None)
    };
    let task = assignment.task().map(str::to_string);
    let task_title = task.as_deref().and_then(|id| {
        mine.iter()
            .find(|tf| tf.task.id == id)
            .map(|tf| tf.task.title.clone())
            .or_else(|| input.titles.get(id).cloned())
    });
    let branch = task.as_deref().and_then(|id| {
        input.branches.get(id).cloned().or_else(|| {
            mine.iter()
                .find(|tf| tf.task.id == id)
                .and_then(|tf| tf.task.branch.clone())
        })
    });
    let runner = task.as_deref().and_then(|id| input.runners.get(id).cloned());
    MachineWorkspace {
        name: w.name.clone(),
        is_review_slot,
        state: status.map(|s| s.state),
        current_task: status.and_then(|s| s.current_task.clone()),
        assignment,
        agent,
        runner,
        task_title,
        branch,
        review: review.filter(|_| mine.is_empty()),
    }
}

/// The reachability badge text and tone the machines views show next to a
/// remote's `ssh <host>` label. `error_max` bounds the unreachable reason. An
/// offline machine's [`offline_detail`] goes with it.
pub fn reachability_label(r: &Reachability, error_max: usize) -> (String, Tone) {
    match r {
        Reachability::Reachable => ("● reachable".to_string(), Tone::Green),
        Reachability::Unknown => ("○ checking…".to_string(), Tone::DarkGray),
        Reachability::Unreachable { offline: Some(_), .. } => ("● offline".to_string(), Tone::Red),
        Reachability::Unreachable { error, .. } => (
            format!("● unreachable: {}", truncate_chars(error, error_max)),
            Tone::Red,
        ),
    }
}

/// What is known about a machine Tailscale says is offline: "last seen 2h ago",
/// or that its key expired. `None` for any other, and when nothing is known.
pub fn offline_detail(r: &Reachability, now: DateTime<Utc>) -> Option<String> {
    match r {
        Reachability::Unreachable { offline: Some(offline), .. } => Offline::from(*offline).detail(now),
        _ => None,
    }
}

/// A remote's binary line: `<path> v<version>` (flagged when incompatible), or
/// the prompt to set it up.
pub fn remote_binary_label(remote: Option<&MachineRecord>) -> (String, Tone) {
    match remote {
        Some(rec) if rec.compatible => (format!("{} v{}", rec.path, rec.version), Tone::Green),
        Some(rec) => (
            format!("{} v{} (incompatible)", rec.path, rec.version),
            Tone::Red,
        ),
        None => (
            "not set up — run `shelbi machine setup`".to_string(),
            Tone::Yellow,
        ),
    }
}

/// The short badge for an observed workspace state, and its tone.
pub fn workspace_state_badge(state: Option<WorkspaceState>) -> (&'static str, Tone) {
    match state {
        Some(WorkspaceState::Working) => ("working", Tone::Green),
        Some(WorkspaceState::AwaitingInput) => ("awaiting", Tone::Yellow),
        Some(WorkspaceState::Waiting) => ("waiting", Tone::Blue),
        Some(WorkspaceState::Blocked) => ("blocked", Tone::Red),
        Some(WorkspaceState::Paused) => ("paused", Tone::Magenta),
        Some(WorkspaceState::Serving) => ("serving", Tone::Cyan),
        None => ("idle", Tone::DarkGray),
    }
}

/// A paused runner's reason in words, for the sidebar row: the token a
/// runner reported (`provider.free-limit`, `provider.rate-limit`, ...) as a
/// short phrase. `retrying` marks a pause the runner will end by itself (a
/// scheduled retry), which reads as `Retrying` when the reason isn't a named
/// limit. `None` when there is nothing to say.
pub fn pause_reason_label(reason: Option<&str>, retrying: bool) -> Option<String> {
    let token = reason.map(|r| r.strip_prefix("provider.").unwrap_or(r));
    let named = match token {
        Some("free-limit") => Some("Free limit"),
        Some("go-limit") => Some("Go limit"),
        Some("rate-limit") => Some("Rate limited"),
        Some("quota") => Some("Quota reached"),
        Some("budget-limit" | "model-budget-limit") => Some("Budget limit"),
        Some("chatgpt-limit" | "chatgpt-workspace-limit") => Some("ChatGPT limit"),
        Some("usage-limit") => Some("Usage limit"),
        _ => None,
    };
    if let Some(named) = named {
        return Some(named.to_string());
    }
    if retrying {
        return Some("Retrying".to_string());
    }
    let words: String = token?
        .chars()
        .map(|c| if matches!(c, '-' | '_' | '.' | ':') { ' ' } else { c })
        .collect();
    let words = words.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut chars = words.chars();
    let first = chars.next()?;
    Some(first.to_uppercase().chain(chars).collect())
}

/// True when a runner's own pause report means it stopped at a limit rather
/// than paused to retry: no retry time, and not a rate limit (which a runner
/// retries by itself). Picks [`WorkspaceBadge::LimitReached`] over
/// [`WorkspaceBadge::Paused`] for a reporting runner (OpenCode).
pub fn reported_pause_is_limit(reason: Option<&str>, retrying: bool) -> bool {
    let token = reason.map(|r| r.strip_prefix("provider.").unwrap_or(r));
    !retrying && token != Some("rate-limit")
}

/// A pause read off a runner's screen, as the sidebar row's short label:
/// `Weekly limit · resumes 11pm` when the runner continues by itself at the
/// reset, `Session limit · resets 7:20am` when it waits for someone, just
/// `Weekly limit` with no reset shown. The reset's timezone is left to
/// [`limit_pause_sentence`], so the label stays short.
pub fn limit_pause_label(detail: &shelbi_state::PauseDetail) -> String {
    let name = limit_name(detail.limit.as_deref());
    let mut label = {
        let mut chars = name.chars();
        match chars.next() {
            Some(first) => first.to_uppercase().chain(chars).collect::<String>(),
            None => name,
        }
    };
    if let Some(time) = detail.resets.as_deref().map(reset_wall_time).filter(|t| !t.is_empty()) {
        let verb = if detail.continues_automatically { "resumes" } else { "resets" };
        label.push_str(&format!(" · {verb} {time}"));
    }
    label
}

/// The same pause as [`limit_pause_label`], as a sentence for a tooltip,
/// keeping the reset's timezone: `Stopped at its weekly limit. Continues
/// automatically at 11pm (America/New_York).`
pub fn limit_pause_sentence(detail: &shelbi_state::PauseDetail) -> String {
    let name = limit_name(detail.limit.as_deref());
    let mut sentence = format!("Stopped at its {name}.");
    if let Some(reset) = detail.resets.as_deref().map(str::trim).filter(|r| !r.is_empty()) {
        if detail.continues_automatically {
            sentence.push_str(&format!(" Continues automatically at {reset}."));
        } else {
            sentence.push_str(&format!(" The limit resets at {reset}."));
        }
    }
    sentence
}

/// `weekly limit`, `session limit`, `usage limit` (the name when the runner
/// gave none), lowercase.
fn limit_name(limit: Option<&str>) -> String {
    match limit.map(str::trim).filter(|l| !l.is_empty()) {
        Some(l) => format!("{} limit", l.to_lowercase()),
        None => "usage limit".to_string(),
    }
}

/// A reset hint without its parenthesized timezone: `11pm` from
/// `11pm (America/New_York)`.
pub(crate) fn reset_wall_time(reset: &str) -> String {
    reset.split('(').next().unwrap_or(reset).trim().to_string()
}

/// A workspace row's right label from its longest form to its shortest, for
/// a client to draw the longest that fits beside the name (which always
/// keeps its room first; [`fit_label`]). A label of clauses
/// (`Weekly limit · resumes 11pm`) drops the limit's qualifier
/// (`Limit · resumes 11pm`), then everything before the reset
/// (`Resumes 11pm`): the raised hand already says it's a limit, and the
/// row's tooltip keeps the whole sentence. Any other label is its only
/// form, and [`fit_label`] cuts it at its end.
pub fn right_label_steps(label: &str) -> Vec<String> {
    let mut steps = vec![label.to_string()];
    let Some((first, rest)) = label.split_once(" · ") else {
        return steps;
    };
    // `Weekly limit` → `Limit`: the qualifier goes before the reset does.
    if let Some((_, last)) = first.rsplit_once(' ').filter(|(_, last)| last.eq_ignore_ascii_case("limit")) {
        steps.push(format!("{} · {rest}", capitalize(last)));
    }
    steps.push(capitalize(rest));
    steps.dedup();
    steps
}

/// The fewest characters [`fit_label`] keeps of a label it cuts; any fewer
/// and the label says nothing, so it draws none.
const FIT_MIN_CHARS: usize = 2;

/// The longest of `steps` (longest first, [`right_label_steps`]) that
/// `measure` says fits in `width`. When none does, the last cut at its end
/// to fit with `…`: after a whole word when one fits (a time is never cut
/// into a different time, `Resumes 1…`), else inside its first word, or
/// `None` when not even [`FIT_MIN_CHARS`] of it fit. `measure` is the
/// client's: terminal cells for the TUI, shaped points for the desktop.
pub fn fit_label(steps: &[String], width: f32, mut measure: impl FnMut(&str) -> f32) -> Option<String> {
    if let Some(step) = steps.iter().find(|s| measure(s) <= width) {
        return Some(step.clone());
    }
    let last = steps.last()?;
    let cut = |head: &str| format!("{}…", head.trim_end_matches([' ', '·']));
    let words: Vec<&str> = last.split(' ').collect();
    let by_word = (1..words.len()).rev().find_map(|keep| {
        let head = words[..keep].join(" ");
        let cut = cut(&head);
        (cut != "…" && measure(&cut) <= width).then_some(cut)
    });
    by_word.or_else(|| {
        let chars: Vec<char> = words[0].chars().collect();
        (FIT_MIN_CHARS..chars.len()).rev().find_map(|keep| {
            let cut = cut(&chars[..keep].iter().collect::<String>());
            (measure(&cut) <= width).then_some(cut)
        })
    })
}

/// `s` with its first letter in upper case.
pub fn capitalize(s: &str) -> String {
    let mut chars = s.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

/// Truncate `s` to `max` chars, marking an elision with `…`.
pub fn truncate_chars(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        let keep = max.saturating_sub(1);
        let mut out: String = s.chars().take(keep).collect();
        out.push('…');
        out
    }
}

// ---------------------------------------------------------------------------
// Review panel
// ---------------------------------------------------------------------------

// The review panel's model lives with its state machine in [`crate::review`];
// re-exported here so `view::ReviewPanelModel` keeps naming it.
pub use crate::review::{ReviewPanelModel, ReviewSwitch};

// ---------------------------------------------------------------------------
// Error log
// ---------------------------------------------------------------------------

/// The per-project error log.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ErrorLogModel {
    pub entries: Vec<ErrorRow>,
    /// The count of entries that are unread (relative to the read marker).
    pub unread: usize,
}

/// One error-log row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ErrorRow {
    pub timestamp: String,
    pub message: String,
    pub source: Option<String>,
    pub unread: bool,
}

impl ErrorLogModel {
    /// Build from [`shelbi_state::read_errors_with_unread`] output — a
    /// list of `(entry, is_unread)`, newest last on disk.
    pub fn from_entries(rows: &[(ErrorLogEntry, bool)]) -> ErrorLogModel {
        let entries: Vec<ErrorRow> = rows
            .iter()
            .map(|(e, unread)| ErrorRow {
                timestamp: e.ts.clone(),
                message: e.message.clone(),
                source: e.source.clone(),
                unread: *unread,
            })
            .collect();
        let unread = entries.iter().filter(|r| r.unread).count();
        ErrorLogModel { entries, unread }
    }
}

// ---------------------------------------------------------------------------
// Orchestrator onboarding
// ---------------------------------------------------------------------------

/// The Orchestrator view's onboarding, as a client draws it: the step, its
/// pickers' choices, the instructions draft, and the error to show. Built by
/// [`crate::onboarding::OnboardingState::model`]; the copy is in
/// [`crate::onboarding`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OnboardingModel {
    pub step: OnboardingStep,
    /// The project's agents are still being read (step 2 and 3 wait).
    pub loading: bool,
    /// The harnesses Shelbi supports, in picker order.
    pub harnesses: Vec<HarnessOption>,
    /// The selected harness's models, after "Use runner default". Empty for a
    /// runner that takes none.
    pub models: Vec<ModelOption>,
    /// What the Default model picker shows.
    pub model_label: String,
    /// The Default model picker can be used (the runner takes a model).
    pub model_enabled: bool,
    /// A note under Default model in place of its helper: why it's disabled,
    /// or that the project's settings set the model over it.
    pub model_note: Option<String>,
    /// The orchestrator instructions draft (step 3's editor).
    pub instructions: String,
    /// The error the current step shows above its buttons.
    pub error: Option<String>,
    /// A save is running: the step's buttons wait.
    pub busy: bool,
}

/// The Orchestrator view's Switch provider, as a client draws it: the header
/// chip, and the panel's pickers, progress, error and buttons. Built by
/// [`crate::orchestrator_switch::SwitchState::model`]; the copy is in
/// [`crate::orchestrator_switch`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrchestratorSwitchModel {
    /// The header chip: the runner and model the session runs on ("Claude
    /// Code · Opus"), its own override included. `None` until the agents
    /// are read.
    pub chip: Option<String>,
    /// The switch panel shows.
    pub open: bool,
    /// The agents are still being read: the pickers wait.
    pub loading: bool,
    /// The harnesses Shelbi supports, the chosen one selected.
    pub harnesses: Vec<HarnessOption>,
    /// The chosen harness's models, after "Use runner default". Empty for a
    /// runner that takes none.
    pub models: Vec<ModelOption>,
    /// What the Model picker shows.
    pub model_label: String,
    /// The Model picker can be used.
    pub model_enabled: bool,
    /// A note under Model: why it's disabled, or that the project's settings
    /// set the model over it.
    pub model_note: Option<String>,
    /// The panel's title: "Switch provider for alpha (Developer)".
    pub title: String,
    /// Apply to: This session, <Agent> default, the chosen one selected.
    pub scopes: Vec<ScopeOption>,
    /// The scope choice can be changed.
    pub scope_enabled: bool,
    /// Why the agent's default can't take this choice (the project pins the
    /// agent to another runner); Switch waits while it shows.
    pub scope_note: Option<String>,
    /// What the switch does, for the scope chosen.
    pub body: String,
    /// The session is out of usage, so it can't write a handoff: which runner,
    /// when it resets, and what the new session won't have. Hidden while a
    /// switch runs.
    pub warning: Option<String>,
    /// A running switch's phase ("Writing handoff…", "Starting Codex…").
    pub progress: Option<String>,
    /// Why the last switch failed (and which runner is on now), or why the
    /// settings don't read.
    pub error: Option<String>,
    /// The secondary button: Cancel, or Keep <previous runner> after a
    /// failure.
    pub cancel_label: String,
    /// The primary button: Switch & reload, Switch without handoff (the
    /// session is out of usage, or a running switch is waiting for its turn or
    /// its handoff), or Try again after a failure.
    pub switch_label: String,
    /// The primary button can be pressed: the choice differs from the
    /// current one and nothing runs, or a running switch's wait can be ended.
    pub can_switch: bool,
    /// A switch is running: the pickers and Cancel wait.
    pub busy: bool,
}

/// Which onboarding step shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OnboardingStep {
    /// "Your project’s orchestrator" with Get started.
    Intro,
    /// "Choose your Orchestrator": Harness and Default model.
    Harness,
    /// "Make it yours": the orchestrator instructions.
    Instructions,
}

/// One Harness choice: the runner, its label, the provider shown beside it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HarnessOption {
    pub kind: shelbi_core::RunnerKind,
    pub label: String,
    pub provider: Option<String>,
    pub selected: bool,
}

/// One choice of what a provider switch applies to
/// ([`OrchestratorSwitchModel::scopes`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScopeOption {
    pub scope: shelbi_proto::control::SwitchScope,
    /// "This session", "Developer default".
    pub label: String,
    pub selected: bool,
}

/// One Default model choice (`model: None` is "Use runner default").
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelOption {
    pub model: Option<String>,
    pub label: String,
    pub selected: bool,
}

/// The New task dialog, as a client draws it: the draft, each picker's
/// value and rows, the switch, where the keyboard is, the open picker, and
/// the create's state. Built by [`crate::new_task::NewTaskForm::model`]; the
/// copy is in [`crate::new_task`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewTaskModel {
    pub title: String,
    /// The Workflow picker's value (`Task`) and its rows.
    pub workflow: String,
    pub workflows: Vec<NewTaskOption>,
    /// The Status picker's value, its glyph's category, and its rows (the
    /// chosen workflow's statuses).
    pub status: String,
    pub status_category: StatusCategory,
    pub statuses: Vec<NewTaskOption>,
    /// The Priority picker's value (`End of queue`) and its rows.
    pub priority: String,
    pub priorities: Vec<NewTaskOption>,
    /// The Board rule picker's value, shown when the new issue goes to the
    /// issue tracker and the project has board rules: the rule and the
    /// either/or option picked ("My work · project Desktop"), or a prompt to
    /// choose while one is needed. `None` hides the picker.
    pub rule: Option<String>,
    /// The Board rule picker's rows: each rule that can hold a new issue, once
    /// per way to settle its either/or choices.
    pub rules: Vec<NewTaskOption>,
    /// The line under the Board rule picker: what the new issue gets, what
    /// still needs picking, or why no rule can hold it.
    pub rule_note: Option<String>,
    /// The picker still needs a choice before Create Task (drawn as
    /// required).
    pub rule_needed: bool,
    /// The Markdown body.
    pub description: String,
    /// "Let Orchestrator write this up" is on.
    pub write_up: bool,
    pub focus: NewTaskField,
    /// The open picker and its keyboard row.
    pub menu: Option<(NewTaskMenu, usize)>,
    /// Create Task is enabled (a title, nothing out).
    pub can_create: bool,
    /// The create is out: Create Task reads "Creating…", nothing else acts.
    pub creating: bool,
    /// A failed create, shown over the footer.
    pub error: Option<String>,
}

/// One row of a New task picker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewTaskOption {
    pub label: String,
    /// A status row's category (its glyph); `None` for the other pickers.
    pub category: Option<StatusCategory>,
    pub selected: bool,
}

/// A New task control the keyboard can be on, in visual (and Tab) order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NewTaskField {
    Title,
    Workflow,
    Status,
    Priority,
    /// The Board rule picker (only while it shows).
    Rule,
    Description,
    WriteUp,
    Cancel,
    Create,
}

impl NewTaskField {
    /// Tab order (the Board rule picker is skipped while it's hidden).
    pub const ALL: [NewTaskField; 9] = [
        NewTaskField::Title,
        NewTaskField::Workflow,
        NewTaskField::Status,
        NewTaskField::Priority,
        NewTaskField::Rule,
        NewTaskField::Description,
        NewTaskField::WriteUp,
        NewTaskField::Cancel,
        NewTaskField::Create,
    ];

    /// Whether it's a text field (which takes typing, Space and the
    /// arrows).
    pub fn is_text(self) -> bool {
        matches!(self, NewTaskField::Title | NewTaskField::Description)
    }
}

/// A New task picker.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NewTaskMenu {
    Workflow,
    Status,
    Priority,
    Rule,
}

impl NewTaskMenu {
    /// The field the picker belongs to.
    pub fn field(self) -> NewTaskField {
        match self {
            NewTaskMenu::Workflow => NewTaskField::Workflow,
            NewTaskMenu::Status => NewTaskField::Status,
            NewTaskMenu::Priority => NewTaskField::Priority,
            NewTaskMenu::Rule => NewTaskField::Rule,
        }
    }

    /// The picker a field opens, if it's a picker.
    pub fn of(field: NewTaskField) -> Option<NewTaskMenu> {
        match field {
            NewTaskField::Workflow => Some(NewTaskMenu::Workflow),
            NewTaskField::Status => Some(NewTaskMenu::Status),
            NewTaskField::Priority => Some(NewTaskMenu::Priority),
            NewTaskField::Rule => Some(NewTaskMenu::Rule),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_no_git_issues_row_says_how_many_files_it_changed() {
        let line = |files| ReviewRowResult { files, ..Default::default() }.line();
        assert_eq!(line(None), "No result yet");
        assert_eq!(line(Some(FilesChanged::Count(0))), "No files changed");
        assert_eq!(line(Some(FilesChanged::Count(1))), "1 file changed");
        assert_eq!(line(Some(FilesChanged::Count(1_234_567))), "1,234,567 files changed");
        assert_eq!(line(Some(FilesChanged::Unknown)), "Changes not listed");
        // A result from a hub that predates the field.
        let older: ReviewRowResult = serde_json::from_str(r#"{"outcome":"succeeded","summary":"Done"}"#).unwrap();
        assert_eq!((older.line().as_str(), older.files), ("✓ Done", None));
    }

    #[test]
    fn a_tracked_issue_is_tagged_with_its_identifier_and_a_local_one_is_not() {
        use shelbi_core::IssueTrackerBackend::{Github, Linear};
        let tracker = |backend, identifier: Option<&str>| IssueHome::Tracker {
            backend,
            identifier: identifier.map(str::to_string),
            url: None,
            rank: None,
        };
        assert_eq!(super::tracker_tag(&IssueHome::Local), None);
        assert_eq!(super::tracker_tag(&tracker(Linear, Some("ENG-482"))), Some((Linear, "ENG-482".into())));
        assert_eq!(super::tracker_tag(&tracker(Github, Some("#123"))), Some((Github, "#123".into())));
        assert_eq!(super::tracker_tag(&tracker(Linear, None)), Some((Linear, "Linear".into())));
    }

    use super::*;
    use shelbi_core::Issue;
    use std::collections::BTreeMap;

    fn issue(id: &str, column: &str) -> IssueFile {
        issue_full(id, column, &[], None)
    }

    fn issue_full(id: &str, column: &str, depends_on: &[&str], assigned: Option<&str>) -> IssueFile {
        let now = chrono::Utc::now();
        let task = Issue {
            id: id.to_string(),
            title: format!("Task {id}"),
            column: Column::from_status_id(column),
            priority: 0,
            assigned_to: assigned.map(str::to_string),
            workflow: None,
            branch: None,
            pr: None,
            depends_on: depends_on.iter().map(|s| s.to_string()).collect(),
            prefers_machine: None,
            zen: None,
            launch: None,
            created_at: now,
            updated_at: now,
            params: BTreeMap::new(),
        };
        IssueFile {
            task,
            body: String::new(),
            tracker_assignees: Vec::new(),
            home: shelbi_state::IssueHome::Local,
        }
    }

    #[test]
    fn sidebar_splits_reviews_and_maps_workspaces() {
        let board = vec![
            issue_full("T-1", "in-progress", &[], Some("alpha-1")),
            issue("T-2", "review"),
            issue("T-3", "todo"),
        ];
        let model = SidebarModel::from_board(
            "Alpha",
            &board,
            &["alpha-1".to_string(), "alpha-2".to_string()],
            true,
            4,
        );
        assert_eq!(model.project_label, "Alpha");
        assert_eq!(model.zen_mode, ZenModeState::On);
        assert_eq!(model.unread_errors, 4);
        // Activity and Machines live in the command palette; the default
        // nav is Orchestrator / Issues / Documentation / Changelog.
        assert_eq!(model.nav.len(), 4);
        assert_eq!(model.nav[1].view, View::Issues);
        assert_eq!(model.nav[2].view, View::Docs);
        assert_eq!(model.nav[3].view, View::Changelog);
        for palette_only in [View::Machines, View::Activity, View::Jobs, View::Reminders] {
            assert!(
                !model.nav.iter().any(|n| n.view == palette_only),
                "{palette_only:?} is not a sidebar nav entry"
            );
        }

        // One review task.
        assert_eq!(model.reviews.len(), 1);
        assert_eq!(model.reviews[0].task_id, "T-2");

        // alpha-1 is working T-1; alpha-2 is idle.
        let a1 = model.workspaces.iter().find(|w| w.name == "alpha-1").unwrap();
        assert_eq!(a1.current_task.as_deref(), Some("T-1"));
        let a2 = model.workspaces.iter().find(|w| w.name == "alpha-2").unwrap();
        assert_eq!(a2.current_task, None);
    }

    fn ws_row(name: &str, machine: &str, task: Option<&str>, badge: WorkspaceBadge) -> WorkspaceRow {
        WorkspaceRow {
            name: name.into(),
            machine: machine.into(),
            is_remote: false,
            current_task: task.map(str::to_string),
            agent: task.map(|_| "developer".to_string()),
            badge,
            pause_reason: None,
            pause_detail: None,
            waiting_on: None,
        }
    }

    fn review_row(id: &str, state: ReviewState) -> ReviewRow {
        ReviewRow {
            task_id: id.into(),
            title: format!("Task {id}"),
            branch: format!("jlong/{id}"),
            location: None,
            workspace: None,
            state,
            number: None,
            pr: None,
            review_path: None,
            result: None,
        }
    }

    #[test]
    fn the_default_nav_is_orchestrator_issues_documentation_changelog() {
        let labels = |items: Vec<NavItem>| items.into_iter().map(|n| n.label).collect::<Vec<_>>();
        assert_eq!(
            labels(default_nav_items()),
            ["Orchestrator", "Issues", "Documentation", "Changelog"]
        );
        assert_eq!(SidebarModel::skeleton("demo").nav, default_nav_items());
        // The order they come in (the saved one), each once.
        assert_eq!(
            labels(nav_items(&[
                NavView::Changelog,
                NavView::Docs,
                NavView::JobsReminders,
                NavView::Orchestrator,
                NavView::Docs
            ])),
            ["Changelog", "Documentation", "Jobs & Reminders", "Orchestrator"]
        );
        assert_eq!(nav_items(&[]), Vec::<NavItem>::new());
    }

    #[test]
    fn the_jobs_row_shows_for_either_segment() {
        let jobs = nav_item(NavView::JobsReminders);
        assert_eq!(jobs.view, View::Jobs);
        assert!(jobs.shows(&View::Jobs) && jobs.shows(&View::Reminders));
        assert!(!jobs.shows(&View::Issues));
        let mut model = SidebarModel::skeleton("demo");
        assert!(model.nav_shows(&View::Docs), "Documentation is on by default");
        assert!(!model.nav_shows(&View::Jobs), "Jobs & Reminders is off by default");
        assert!(model.nav_shows(&View::Changelog));
        model.nav = nav_items(&[NavView::Docs]);
        assert!(model.nav_shows(&View::Docs) && !model.nav_shows(&View::Changelog));
    }

    /// The Jobs & Reminders row carries the running-job count while it is
    /// above zero, and no other row ever carries one: none, one, several,
    /// and back to none once the last job finishes.
    #[test]
    fn only_jobs_and_reminders_counts_its_running_jobs() {
        let mut model = SidebarModel::skeleton("demo");
        model.nav = nav_items(&[NavView::Orchestrator, NavView::Issues, NavView::JobsReminders, NavView::Docs]);
        let counts = |model: &SidebarModel| -> Vec<(String, Option<usize>)> {
            model
                .rows()
                .into_iter()
                .filter_map(|r| match r {
                    SidebarRow::Nav { label, count, .. } => Some((label, count)),
                    _ => None,
                })
                .collect()
        };
        let jobs_count = |model: &SidebarModel| {
            counts(model).into_iter().find(|(l, _)| l == JOBS_REMINDERS_LABEL).and_then(|(_, c)| c)
        };
        assert_eq!(jobs_count(&model), None, "no jobs: no number, no 0");
        for (running, shown) in [(1, Some(1)), (3, Some(3)), (12, Some(12)), (0, None)] {
            model.active_jobs = running;
            assert_eq!(jobs_count(&model), shown, "{running} running");
        }
        model.active_jobs = 3;
        for (label, count) in counts(&model) {
            if label != JOBS_REMINDERS_LABEL {
                assert_eq!(count, None, "{label} shows no count");
            }
        }
        // Hidden from the nav (its default): no row, so no count anywhere.
        model.nav = default_nav_items();
        assert!(counts(&model).iter().all(|(_, c)| c.is_none()));
    }

    #[test]
    fn a_screen_reader_hears_the_count_with_the_name() {
        assert_eq!(nav_accessible_label(JOBS_REMINDERS_LABEL, None), "Jobs & Reminders");
        assert_eq!(nav_accessible_label(JOBS_REMINDERS_LABEL, Some(1)), "Jobs & Reminders, 1 running job");
        assert_eq!(nav_accessible_label(JOBS_REMINDERS_LABEL, Some(4)), "Jobs & Reminders, 4 running jobs");
    }

    /// An older far machine sends no count: it reads as none.
    #[test]
    fn a_sidebar_without_a_count_decodes_as_none_running() {
        let json = serde_json::to_value(SidebarModel::skeleton("demo")).unwrap();
        let mut json = json.as_object().unwrap().clone();
        json.remove("active_jobs").expect("the field serializes");
        let model: SidebarModel = serde_json::from_value(serde_json::Value::Object(json)).unwrap();
        assert_eq!(model.active_jobs, 0);
    }

    #[test]
    fn rows_lay_out_nav_workspaces_then_ready_and_queued_reviews() {
        let mut model = SidebarModel::skeleton("demo");
        model.board_loading = false;
        model.workspaces = vec![
            ws_row("alpha", "hub", Some("T-1"), WorkspaceBadge::Working),
            ws_row("bravo", "hub", None, WorkspaceBadge::Idle),
        ];
        model.reviews = vec![
            review_row("T-2", ReviewState::Pending),
            review_row("T-3", ReviewState::Serving),
        ];
        let rows = model.rows();
        let labels: Vec<String> = rows
            .iter()
            .map(|r| match r {
                SidebarRow::Nav { label, .. } => format!("nav:{label}"),
                SidebarRow::Section(s) => format!("section:{s}"),
                SidebarRow::Blank => "blank".into(),
                SidebarRow::Workspace {
                    name, right_label, indent, ..
                } => format!("ws:{name}:{right_label}:{indent}"),
                SidebarRow::Review { task_id, .. } => format!("review:{task_id}"),
                other => format!("{other:?}"),
            })
            .collect();
        assert_eq!(
            labels,
            [
                "nav:Orchestrator",
                "nav:Issues",
                "nav:Documentation",
                "nav:Changelog",
                "blank",
                "section:Workspaces",
                // Single machine: a flat, unindented list.
                "ws:alpha:Developer:false",
                "ws:bravo:idle:false",
                "blank",
                "section:Ready for Review",
                "review:T-3",
                "blank",
                "section:Queued for Review",
                "review:T-2",
            ]
        );
        let targets: Vec<SidebarTarget> = rows.iter().filter_map(SidebarRow::target).collect();
        assert_eq!(targets[0], SidebarTarget::View(View::Session("orch".into())));
        assert_eq!(targets[3], SidebarTarget::View(View::Changelog));
        assert_eq!(targets[4], SidebarTarget::Workspace("alpha".into()));
        assert_eq!(targets[6], SidebarTarget::Review("T-3".into()));
        assert_eq!(targets.len(), 8, "headers and blanks are not selectable");
    }

    #[test]
    fn rows_group_by_machine_and_hide_collapsed_groups() {
        let mut model = SidebarModel::skeleton("demo");
        model.board_loading = false;
        model.workspaces = vec![
            ws_row("alpha", "hub", Some("T-1"), WorkspaceBadge::Working),
            ws_row("delta", "devbox", None, WorkspaceBadge::Idle),
            ws_row("echo", "devbox", Some("T-4"), WorkspaceBadge::AwaitingInput),
        ];
        model.collapsed_machines.insert("devbox".into());
        let rows = model.rows();
        assert!(rows.contains(&SidebarRow::MachineGroup {
            name: "hub".into(),
            collapsed: false,
            total: 1,
            active: 1,
        }));
        assert!(rows.contains(&SidebarRow::MachineGroup {
            name: "devbox".into(),
            collapsed: true,
            total: 2,
            active: 1,
        }));
        let workspaces: Vec<(&str, bool)> = rows
            .iter()
            .filter_map(|r| match r {
                SidebarRow::Workspace { name, indent, .. } => Some((name.as_str(), *indent)),
                _ => None,
            })
            .collect();
        assert_eq!(workspaces, [("alpha", true)], "a collapsed group hides its rows");
    }

    #[test]
    fn footer_status_names_the_orchestrator_failure_over_the_status_line() {
        let mut model = SidebarModel::skeleton("demo");
        assert_eq!(model.footer_status(), "", "no status, no row");
        model.status_line = "hint".into();
        assert_eq!(model.footer_status(), "hint");
        model.orchestrator_status = Some("supervisor gave up: spawn refused".into());
        assert_eq!(model.footer_status(), "Orchestrator: supervisor gave up: spawn refused");
    }

    #[test]
    fn skeleton_and_config_error_rows() {
        let skeleton = SidebarModel::skeleton("demo");
        assert_eq!(skeleton.project_label, "demo");
        let rows = skeleton.rows();
        assert_eq!(rows.len(), 6);
        assert_eq!(rows[5], SidebarRow::Loading);

        let mut broken = SidebarModel::skeleton("demo");
        broken.board_loading = false;
        broken.config_error = Some("demo.yaml: bad".into());
        assert_eq!(
            broken.rows()[4..],
            [
                SidebarRow::Blank,
                SidebarRow::Section("Workspaces".into()),
                SidebarRow::ConfigError("demo.yaml: bad".into()),
            ]
        );
    }

    #[test]
    fn workspace_right_label_reads_agent_idle_or_nothing() {
        let mut row = ws_row("alpha", "hub", Some("T-1"), WorkspaceBadge::Working);
        assert_eq!(row.right_label(), "Developer");
        row.agent = None;
        row.badge = WorkspaceBadge::Idle;
        assert_eq!(row.right_label(), "idle");
        row.badge = WorkspaceBadge::Loading;
        assert_eq!(row.right_label(), "");
        assert_eq!(title_case(""), "");
    }

    /// A paused workspace whose runner said why shows the reason where the
    /// agent would be; with no reason, or in any other state, the agent stays.
    #[test]
    fn a_paused_rows_right_label_is_its_reason() {
        let mut row = ws_row("alpha", "hub", Some("T-1"), WorkspaceBadge::Paused);
        assert_eq!(row.right_label(), "Developer");
        row.pause_reason = Some("Free limit".into());
        assert_eq!(row.right_label(), "Free limit");
        let paused = SidebarModel {
            workspaces: vec![row.clone()],
            ..SidebarModel::default()
        };
        assert!(paused.rows().iter().any(|r| matches!(
            r,
            SidebarRow::Workspace { right_label, badge: WorkspaceBadge::Paused, .. } if right_label == "Free limit"
        )));
        row.badge = WorkspaceBadge::Working;
        assert_eq!(row.right_label(), "Developer");
    }

    /// A workspace stopped at a usage limit draws the raised hand, names the
    /// limit and its reset where the agent would be, and says it in full
    /// (with the reset's timezone) as its detail.
    #[test]
    fn a_limit_reached_row_names_the_limit_and_its_reset() {
        let detail = shelbi_state::PauseDetail {
            limit: Some("weekly".into()),
            resets: Some("11pm (America/New_York)".into()),
            continues_automatically: true,
        };
        let mut row = ws_row("alpha", "hub", Some("T-1"), WorkspaceBadge::LimitReached);
        row.pause_reason = Some(limit_pause_label(&detail));
        row.pause_detail = Some(limit_pause_sentence(&detail));
        assert_eq!(row.right_label(), "Weekly limit · resumes 11pm");
        assert_eq!(
            row.state_detail().as_deref(),
            Some("Stopped at its weekly limit. Continues automatically at 11pm (America/New_York).")
        );
        assert_eq!(WorkspaceBadge::LimitReached.glyph(), "✋");
        assert_eq!(WorkspaceBadge::LimitReached.label(), "Usage limit reached");
        let model = SidebarModel { workspaces: vec![row], ..SidebarModel::default() };
        assert!(model.rows().iter().any(|r| matches!(
            r,
            SidebarRow::Workspace { right_label, badge: WorkspaceBadge::LimitReached, .. }
                if right_label == "Weekly limit · resumes 11pm"
        )));
    }

    #[test]
    fn limit_pause_labels_follow_what_the_runner_showed() {
        let detail = |limit: Option<&str>, resets: Option<&str>, auto| shelbi_state::PauseDetail {
            limit: limit.map(str::to_string),
            resets: resets.map(str::to_string),
            continues_automatically: auto,
        };
        let session = detail(Some("session"), Some("7:20am (America/New_York)"), false);
        assert_eq!(limit_pause_label(&session), "Session limit · resets 7:20am");
        assert_eq!(
            limit_pause_sentence(&session),
            "Stopped at its session limit. The limit resets at 7:20am (America/New_York)."
        );
        let unnamed = detail(None, None, false);
        assert_eq!(limit_pause_label(&unnamed), "Usage limit");
        assert_eq!(limit_pause_sentence(&unnamed), "Stopped at its usage limit.");
        assert_eq!(limit_pause_label(&detail(Some("weekly"), Some("11pm"), true)), "Weekly limit · resumes 11pm");
    }

    /// A limit's label gives way a clause at a time: its qualifier, then
    /// everything but the reset. A label of one clause is its only form.
    #[test]
    fn a_right_label_shortens_a_clause_at_a_time() {
        assert_eq!(
            right_label_steps("Weekly limit · resumes 11pm"),
            ["Weekly limit · resumes 11pm", "Limit · resumes 11pm", "Resumes 11pm"]
        );
        assert_eq!(
            right_label_steps("Session limit · resets 7:20am"),
            ["Session limit · resets 7:20am", "Limit · resets 7:20am", "Resets 7:20am"]
        );
        // Nothing to drop before the reset but the clause itself.
        assert_eq!(right_label_steps("Limit · resumes 11pm"), ["Limit · resumes 11pm", "Resumes 11pm"]);
        assert_eq!(right_label_steps("Weekly limit"), ["Weekly limit"]);
        assert_eq!(right_label_steps("Developer"), ["Developer"]);
        assert_eq!(right_label_steps(""), [""]);
    }

    /// The longest form that fits wins; with none fitting, the shortest is
    /// cut at its end, and too little room draws nothing.
    #[test]
    fn fit_label_takes_the_longest_form_that_fits() {
        let chars = |s: &str| s.chars().count() as f32;
        let steps = right_label_steps("Weekly limit · resumes 11pm");
        assert_eq!(fit_label(&steps, 40.0, chars).as_deref(), Some("Weekly limit · resumes 11pm"));
        assert_eq!(fit_label(&steps, 20.0, chars).as_deref(), Some("Limit · resumes 11pm"));
        assert_eq!(fit_label(&steps, 19.0, chars).as_deref(), Some("Resumes 11pm"));
        assert_eq!(fit_label(&steps, 10.0, chars).as_deref(), Some("Resumes…"), "never `Resumes 1…`");
        assert_eq!(fit_label(&steps, 7.0, chars).as_deref(), Some("Resume…"));
        // The cut never ends on its own separator.
        assert_eq!(fit_label(&["Ab · cdefgh".to_string()], 5.0, chars).as_deref(), Some("Ab…"));
        let long = right_label_steps("Unexpected provider state");
        assert_eq!(fit_label(&long, 12.0, chars).as_deref(), Some("Unexpected…"));
        assert_eq!(fit_label(&long, 3.0, chars).as_deref(), Some("Un…"));
        assert_eq!(fit_label(&long, 2.0, chars), None, "too little room says nothing");
        assert_eq!(fit_label(&[], 10.0, chars), None);
    }

    #[test]
    fn a_reported_pause_is_a_limit_unless_it_retries() {
        assert!(reported_pause_is_limit(Some("provider.free-limit"), false));
        assert!(reported_pause_is_limit(Some("provider.quota"), false));
        assert!(reported_pause_is_limit(None, false));
        assert!(!reported_pause_is_limit(Some("provider.free-limit"), true), "a scheduled retry");
        assert!(!reported_pause_is_limit(Some("provider.rate-limit"), false), "rate limits retry");
    }

    /// While the daemon is unreachable every workspace row draws an unknown
    /// state: no Idle, no Working, no pause reason or wait, a `—` on the
    /// right and the reason as its detail. The tasks stay as last read.
    #[test]
    fn statuses_unknown_claims_no_live_state() {
        let mut paused = ws_row("charlie", "hub", Some("T-3"), WorkspaceBadge::Paused);
        paused.pause_reason = Some("Free limit".into());
        let mut waiting = ws_row("delta", "hub", Some("T-4"), WorkspaceBadge::Waiting);
        waiting.waiting_on = Some("job j1".into());
        let model = SidebarModel {
            workspaces: vec![
                ws_row("alpha", "hub", Some("T-1"), WorkspaceBadge::Working),
                ws_row("bravo", "hub", None, WorkspaceBadge::Idle),
                paused,
                waiting,
            ],
            ..SidebarModel::default()
        };
        let unknown = model.with_statuses_unknown();
        for w in &unknown.workspaces {
            assert_eq!(w.badge, WorkspaceBadge::Unknown, "{}", w.name);
            assert_eq!(w.right_label(), "—", "{}", w.name);
            assert_eq!(w.state_detail().as_deref(), Some(crate::daemon_link::UNKNOWN_STATUS_TIP));
        }
        assert_eq!(unknown.workspaces[0].current_task.as_deref(), Some("T-1"));
        for row in unknown.rows() {
            if let SidebarRow::Workspace { badge, right_label, .. } = row {
                assert_eq!(badge, WorkspaceBadge::Unknown);
                assert_eq!(right_label, "—");
            }
        }
        assert_ne!(WorkspaceBadge::Unknown.label(), WorkspaceBadge::Idle.label());
        assert_eq!(WorkspaceBadge::Unknown.glyph().chars().count(), 1);
        // The model it came from is untouched.
        assert_eq!(model.workspaces[1].badge, WorkspaceBadge::Idle);
    }

    /// A workspace waiting on its own job says which one, as a sentence;
    /// any other state, or a wait the hub can't name, says nothing more.
    #[test]
    fn a_waiting_rows_detail_names_its_jobs() {
        assert_eq!(waiting_on_label([]), None);
        assert_eq!(
            waiting_on_label([("j372", Some("bravo desktop checks"))]).as_deref(),
            Some("job j372 · bravo desktop checks")
        );
        assert_eq!(waiting_on_label([("j372", Some("  "))]).as_deref(), Some("job j372"));
        assert_eq!(waiting_on_label([("j372", None)]).as_deref(), Some("job j372"));
        assert_eq!(
            waiting_on_label([("j372", Some("a")), ("j375", None)]).as_deref(),
            Some("2 jobs · j372, j375")
        );

        let mut row = ws_row("bravo", "hub", Some("T-1"), WorkspaceBadge::Waiting);
        assert_eq!(row.state_detail(), None);
        row.waiting_on = Some("job j372 · bravo desktop checks".into());
        assert_eq!(
            row.state_detail().as_deref(),
            Some("Waiting on job j372 · bravo desktop checks")
        );
        // The agent stays the right label: the wait isn't a reason to hide it.
        assert_eq!(row.right_label(), "Developer");
        row.badge = WorkspaceBadge::AwaitingInput;
        assert_eq!(row.state_detail(), None);
    }

    #[test]
    fn pause_reasons_read_as_short_phrases() {
        let label = |reason: Option<&str>, retrying| pause_reason_label(reason, retrying);
        assert_eq!(label(Some("provider.free-limit"), false).as_deref(), Some("Free limit"));
        assert_eq!(label(Some("provider.rate-limit"), true).as_deref(), Some("Rate limited"));
        assert_eq!(label(Some("provider.quota"), false).as_deref(), Some("Quota reached"));
        assert_eq!(label(Some("provider.chatgpt-workspace-limit"), false).as_deref(), Some("ChatGPT limit"));
        assert_eq!(label(Some("usage-limit"), false).as_deref(), Some("Usage limit"));
        // A retry after some other provider error is just a retry.
        assert_eq!(label(Some("provider.internal"), true).as_deref(), Some("Retrying"));
        assert_eq!(label(None, true).as_deref(), Some("Retrying"));
        // An unknown reason still reads as words rather than a wire token.
        assert_eq!(label(Some("provider.new-cap"), false).as_deref(), Some("New cap"));
        assert_eq!(label(None, false), None);
        assert_eq!(label(Some("--"), false), None);
    }

    #[test]
    fn issues_board_buckets_by_status_and_flags_blocked() {
        let board = vec![
            issue("T-1", "todo"),
            issue_full("T-2", "todo", &["T-3"], None), // dep not done -> blocked
            issue("T-3", "in-progress"),
            issue_full("T-4", "todo", &["T-5"], None), // dep done -> not blocked
            issue("T-5", "done"),
        ];
        let input = board_input(board);
        let model = IssuesModel::build(&input, &BoardFilters::default());
        // The canonical statuses.yaml columns, in declared order.
        let ids: Vec<&str> = model.columns.iter().map(|c| c.status_id.as_str()).collect();
        assert_eq!(ids, ["backlog", "todo", "in-progress", "review", "done", "canceled"]);
        let todo = &model.columns[1];
        assert_eq!(todo.label, "TO DO");
        assert_eq!(todo.cards.len(), 3);
        let t2 = todo.cards.iter().find(|c| c.id == "T-2").unwrap();
        assert!(t2.blocked, "T-2 depends on an unfinished task");
        assert_eq!(t2.depends_on[0].status.as_deref(), Some("in-progress"));
        assert!(!t2.depends_on[0].done);
        let t4 = todo.cards.iter().find(|c| c.id == "T-4").unwrap();
        assert!(!t4.blocked, "T-4's dependency is done");
        assert!(t4.depends_on[0].done);
        assert_eq!(model.columns[4].category, StatusCategory::Done);
        // Empty columns auto-collapse; non-empty ones expand.
        assert!(model.columns[0].collapsed, "empty backlog collapses");
        assert!(!todo.collapsed);
    }

    #[test]
    fn remote_board_cards_carry_ownership_and_only_the_users_start() {
        let mut board = vec![
            issue("mine", "todo"),
            issue("theirs", "todo"),
            issue("nobody", "todo"),
            issue("local", "todo"),
        ];
        for tf in &mut board[..3] {
            tf.home = shelbi_state::IssueHome::Tracker {
                backend: shelbi_core::IssueTrackerBackend::Github,
                identifier: None,
                url: None,
                rank: None,
            };
        }
        board[0].tracker_assignees = vec!["octocat".into()];
        board[1].tracker_assignees = vec!["alice".into()];
        let mut input = board_input(board);
        input.start_policy = shelbi_state::OwnershipGate::RequireAssignee("octocat".into()).into();
        let model = IssuesModel::build(&input, &BoardFilters::default());
        let card = |id| model.card(id).unwrap();
        assert_eq!(card("mine").tracker_owner, Some(TrackerOwner::Me));
        assert!(card("mine").startable());
        assert_eq!(
            card("theirs").tracker_owner,
            Some(TrackerOwner::Other(vec!["alice".into()]))
        );
        assert!(!card("theirs").startable());
        let why = card("theirs").start_refusal().unwrap();
        assert!(why.contains("assigned to @alice"), "{why}");
        assert!(why.contains("shelbi issue start theirs --take"), "{why}");
        assert_eq!(card("nobody").tracker_owner, Some(TrackerOwner::Unassigned));
        assert!(!card("nobody").startable());
        // An issue kept local has no tracker owner: it is the user's to start.
        assert_eq!(card("local").tracker_owner, None);
        assert!(card("local").startable());
        // The detail agrees with the card.
        let detail = TaskDetailModel::build(&input, "theirs").unwrap();
        assert_eq!(detail.tracker_owner, card("theirs").tracker_owner);
        assert!(!detail.startable());
    }

    #[test]
    fn filesystem_board_cards_have_no_ownership_and_all_start() {
        let mut board = vec![issue("a", "todo")];
        board[0].tracker_assignees = vec!["alice".into()];
        let model = IssuesModel::build(&board_input(board), &BoardFilters::default());
        let card = model.card("a").unwrap();
        assert_eq!(card.tracker_owner, None);
        assert!(card.startable());
    }

    fn board_input(open: Vec<IssueFile>) -> BoardInput {
        let mut input = BoardInput {
            open,
            loading: false,
            ..BoardInput::default()
        };
        input.apply_closed(Ok(board::ClosedPage {
            issues: Vec::new(),
            next_cursor: None,
            stale: None,
        }));
        input
    }

    #[test]
    fn issues_board_filters_by_workspace_and_carries_the_read_state() {
        let mut board = vec![
            issue_full("T-1", "todo", &[], Some("alpha")),
            issue("T-2", "todo"),
        ];
        board[0].task.branch = Some("jlong/t-1".into());
        let input = board_input(board);
        let filters = BoardFilters {
            workspace: Some(WorkspaceFilter::Workspace("alpha".into())),
            ..BoardFilters::default()
        };
        let model = IssuesModel::build(&input, &filters);
        let todo = &model.columns[1];
        assert_eq!(todo.cards.len(), 1);
        let card = &todo.cards[0];
        assert_eq!(card.assignee.as_deref(), Some("alpha"));
        assert_eq!(card.branch.as_deref(), Some("jlong/t-1"));
        assert_eq!(card.workflow_name, "default");
        assert_eq!(model.workspace_filter_label, "alpha");
        // The expected state is the stored status + revision the card was read at.
        let expected = card.expected();
        assert_eq!(expected.status, "todo");
        assert_eq!(expected.updated_at, input.open[0].task.updated_at.to_rfc3339());
        assert_eq!(model.position("T-1"), Some((1, 0)));
    }

    #[test]
    fn issues_board_search_narrows_cards_on_top_of_the_other_filters() {
        let mut board = vec![
            issue_full("T-1", "todo", &[], Some("alpha")),
            issue_full("T-2", "todo", &[], Some("beta")),
            issue_full("T-3", "todo", &[], Some("alpha")),
        ];
        board[0].task.title = "Restyle the command palette".into();
        board[1].task.title = "Palette keyboard shortcuts".into();
        board[2].task.branch = Some("jlong/palette-search".into());
        let input = board_input(board);
        let ids = |filters: &BoardFilters| -> Vec<String> {
            let model = IssuesModel::build(&input, filters);
            model.columns[1].cards.iter().map(|c| c.id.clone()).collect()
        };
        let mut filters = BoardFilters {
            search: "palette".into(),
            ..BoardFilters::default()
        };
        // Title (either case) and branch both match.
        assert_eq!(ids(&filters), ["T-1", "T-2", "T-3"]);
        filters.search = "t-2".into();
        assert_eq!(ids(&filters), ["T-2"]);
        // Combined with the workspace filter: only alpha's palette cards.
        filters.search = "PALETTE".into();
        filters.workspace = Some(WorkspaceFilter::Workspace("alpha".into()));
        assert_eq!(ids(&filters), ["T-1", "T-3"]);
        filters.search = "keyboard".into();
        assert!(ids(&filters).is_empty());
        filters.search.clear();
        assert_eq!(ids(&filters), ["T-1", "T-3"]);
    }

    #[test]
    fn issues_board_done_column_fills_from_the_closed_page_newest_first() {
        let mut input = BoardInput {
            open: vec![issue("T-1", "todo")],
            loading: false,
            ..BoardInput::default()
        };
        let model = IssuesModel::build(&input, &BoardFilters::default());
        assert!(model.done_loading, "done is still filling until a closed page lands");
        assert_eq!(model.columns[1].cards.len(), 1, "the open board never waits on history");

        let mut older = issue("D-1", "done");
        older.task.updated_at -= chrono::Duration::hours(2);
        let newer = issue("D-2", "done");
        input.apply_closed(Ok(board::ClosedPage {
            issues: vec![older, newer],
            next_cursor: Some("next".into()),
            stale: None,
        }));
        let model = IssuesModel::build(&input, &BoardFilters::default());
        assert!(!model.done_loading);
        assert!(model.has_more_done);
        let done: Vec<&str> = model.columns[4].cards.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(done, ["D-2", "D-1"]);
    }

    #[test]
    fn issues_board_done_column_says_when_its_history_failed_to_load() {
        let mut input = BoardInput {
            open: vec![issue("T-1", "todo")],
            loading: false,
            ..BoardInput::default()
        };
        input.apply_closed(Err("history read failed: no token".into()));
        let model = IssuesModel::build(&input, &BoardFilters::default());
        assert!(!model.done_loading, "a failed read isn't \"Loading history…\"");
        assert_eq!(model.done_error.as_deref(), Some("history read failed: no token"));

        // The next read that succeeds replaces the error with the cards.
        input.apply_closed(Ok(board::ClosedPage {
            issues: vec![issue("D-1", "done")],
            next_cursor: None,
            stale: None,
        }));
        let model = IssuesModel::build(&input, &BoardFilters::default());
        assert!(!model.done_loading);
        assert_eq!(model.done_error, None);
        assert_eq!(model.columns[4].cards.len(), 1);
    }

    #[test]
    fn issues_board_done_column_keeps_its_cards_when_its_history_is_old() {
        let stale = shelbi_state::StaleHistory {
            fetched_at: chrono::Utc::now() - chrono::Duration::minutes(27),
            error: "no token".into(),
            retrying: false,
        };
        let mut input = BoardInput {
            loading: false,
            ..BoardInput::default()
        };
        input.apply_closed(Ok(board::ClosedPage {
            issues: vec![issue("D-1", "done")],
            next_cursor: None,
            stale: Some(stale.clone()),
        }));
        let model = IssuesModel::build(&input, &BoardFilters::default());
        assert_eq!(model.columns[4].cards.len(), 1);
        assert_eq!(model.done_stale, Some(stale));
        assert_eq!((model.done_loading, model.done_error), (false, None));
    }

    #[test]
    fn issues_board_done_column_with_no_history_is_just_empty() {
        let mut input = BoardInput {
            loading: false,
            ..BoardInput::default()
        };
        input.apply_closed(Ok(board::ClosedPage::default()));
        let model = IssuesModel::build(&input, &BoardFilters::default());
        assert!(!model.done_loading);
        assert_eq!(model.done_error, None);
        assert!(!model.has_more_done);
        assert!(model.columns[4].cards.is_empty(), "the column shows its empty state");
    }

    #[test]
    fn task_detail_carries_frontmatter_fields_and_body() {
        let mut t = issue_full("T-1", "in-progress", &["T-2"], Some("alpha"));
        t.task.branch = Some("jlong/t-1".into());
        t.body = "## Goal\n\n- [ ] ship it\n".into();
        let input = board_input(vec![t, issue("T-2", "todo")]);
        let d = TaskDetailModel::build(&input, "T-1").unwrap();
        assert_eq!(d.status_id, "in-progress");
        assert_eq!(d.status_label, "IN PROGRESS");
        assert_eq!(d.assignee.as_deref(), Some("alpha"));
        assert_eq!(d.branch.as_deref(), Some("jlong/t-1"));
        assert_eq!(d.workflow_name, "default");
        assert!(d.blocked);
        assert_eq!(d.depends_on[0].status.as_deref(), Some("todo"));
        assert!(d.body.contains("- [ ] ship it"));
        assert!(TaskDetailModel::build(&input, "gone").is_none());
    }

    /// A GitHub issue (`#n`) on a board read under board rules.
    fn gh_issue(id: &str, column: &str, n: u32, assigned: Option<&str>) -> IssueFile {
        let mut tf = issue_full(id, column, &[], assigned);
        tf.home = shelbi_state::IssueHome::Tracker {
            backend: shelbi_core::IssueTrackerBackend::Github,
            identifier: Some(format!("#{n}")),
            url: None,
            rank: None,
        };
        tf
    }

    #[test]
    fn task_detail_says_why_the_issue_is_on_the_board() {
        use shelbi_core::matching::{FactRef, IssueFacts, Resolution};
        use shelbi_core::matching::{BoardRule, Condition, Field, FieldCondition, Value};
        let cond = |field, value| Condition::field(FieldCondition::any_of(field, [value]));
        let mut bugs = BoardRule::include("Bugs", cond(Field::Label, Value::name("bug")));
        bugs.workflow = Some("bugfix".into());
        let rules = vec![
            BoardRule::include("My work", cond(Field::Assignee, Value::Me)),
            bugs,
            BoardRule::exclude("Private", cond(Field::Label, Value::name("private"))),
        ];
        let mut res = Resolution { me: Some("ada".into()), ..Resolution::default() };
        res.insert(shelbi_core::matching::Field::Label, "bug", ["bug"]);
        res.insert(shelbi_core::matching::Field::Label, "private", ["private"]);
        let facts = |assignees: &[&str], labels: &[&str]| IssueFacts {
            assignees: assignees.iter().map(|a| FactRef::new(*a, *a)).collect(),
            labels: labels.iter().map(|l| FactRef::new(*l, *l)).collect(),
            // Made on GitHub, so a rule's workflow applies to it.
            native: true,
            ..IssueFacts::default()
        };
        let membership = shelbi_state::board_rules::BoardMembership {
            settings: Default::default(),
            rules,
            resolution: res,
            matched: Default::default(),
            held: ["held-c".to_string()].into_iter().collect(),
            facts: [
                ("mine-a".to_string(), facts(&["ada"], &["bug"])),
                ("held-c".to_string(), facts(&["bob"], &[])),
            ]
            .into_iter()
            .collect(),
        };
        let mut input = board_input(vec![
            gh_issue("mine-a", "todo", 1, None),
            gh_issue("held-c", "in-progress", 3, Some("alpha")),
            gh_issue("late-d", "todo", 4, None),
            issue("local-e", "backlog"),
        ]);
        input.membership = Some(membership);

        let mine = TaskDetailModel::build(&input, "mine-a").unwrap().board_reason.unwrap();
        assert_eq!(mine.line, "On the board through My work, Bugs");
        assert!(!mine.held);
        assert_eq!(mine.attrs.as_deref(), Some("Workflow: bugfix (from Bugs)"));
        let heads: Vec<(String, &str)> = mine
            .rows
            .iter()
            .filter_map(|r| r.rule.as_ref().map(|h| (h.label(), h.mark.glyph())))
            .collect();
        assert_eq!(
            heads,
            [("My work".to_string(), "✓"), ("Bugs".to_string(), "✓"), ("Private  exclude".to_string(), "·")]
        );
        assert_eq!(mine.rows[0].verdict(), "✓ (ada)");

        let held = TaskDetailModel::build(&input, "held-c").unwrap().board_reason.unwrap();
        assert_eq!(held.line, "Held: no longer matches, kept while alpha is working on it");
        assert!(held.held);

        // Joined since the publish: no facts, no line yet.
        assert_eq!(TaskDetailModel::build(&input, "late-d").unwrap().board_reason, None);
        let local = TaskDetailModel::build(&input, "local-e").unwrap().board_reason.unwrap();
        assert_eq!(local.line, "A local issue: board rules don't apply");
        assert!(local.rows.is_empty());

        // No rules: no line.
        input.membership = None;
        assert_eq!(TaskDetailModel::build(&input, "mine-a").unwrap().board_reason, None);
    }

    fn awareness_estimate(task_id: &str, mins: u64) -> shelbi_state::awareness::Estimate {
        let started_at: chrono::DateTime<chrono::Utc> = "2026-11-15T10:00:00Z".parse().unwrap();
        shelbi_state::awareness::Estimate {
            task_id: task_id.into(),
            estimate: std::time::Duration::from_secs(mins * 60),
            started_at,
            next_alert_at: started_at + chrono::Duration::minutes(mins as i64),
            workspace: None,
        }
    }

    #[test]
    fn an_issue_with_an_estimate_carries_it_on_its_card_and_detail() {
        let mut input = board_input(vec![issue("T-1", "in-progress"), issue("T-2", "in-progress")]);
        let mut read = board::BoardRead {
            project: None,
            state_snapshot: None,
            workflows: Ok(input.workflows.clone()),
            project_statuses: Ok(input.project_statuses.clone()),
            board: board::BoardOutcome::Warm {
                banner: None,
                base_tasks: input.open.clone(),
            },
            estimates: Some(vec![awareness_estimate("T-1", 120)]),
            sessions: None,
            membership: None,
        };
        input.apply_open(read.clone());
        let est = TaskDetailModel::build(&input, "T-1").unwrap().estimate.unwrap();
        assert_eq!(est.estimate, std::time::Duration::from_secs(7200));
        let now = est.started_at + chrono::Duration::minutes(72);
        assert_eq!(est.progress(now).label(), "2h · 1h 12m elapsed (60%)");
        assert_eq!(TaskDetailModel::build(&input, "T-2").unwrap().estimate, None);

        let model = IssuesModel::build(&input, &BoardFilters::default());
        let cards: Vec<(&str, bool)> = model
            .columns
            .iter()
            .flat_map(|c| &c.cards)
            .map(|c| (c.id.as_str(), c.estimate.is_some()))
            .collect();
        assert_eq!(cards, [("T-1", true), ("T-2", false)]);

        // An unreadable store keeps the last-known estimates; a read without
        // the issue's drops it (the issue left the active category).
        read.estimates = None;
        input.apply_open(read.clone());
        assert!(input.estimate("T-1").is_some());
        read.estimates = Some(Vec::new());
        input.apply_open(read);
        assert_eq!(input.estimate("T-1"), None);
    }

    fn machine(name: &str, kind: MachineKind, host: Option<&str>) -> Machine {
        Machine {
            name: name.into(),
            kind,
            work_dir: "/tmp".into(),
            host: host.map(str::to_string),
            tags: vec![],
            forward: None,
        }
    }

    fn ws_spec(name: &str, machine: &str) -> WorkspaceSpec {
        WorkspaceSpec {
            name: name.into(),
            machine: machine.into(),
            tags: vec![],
            slot: None,
        }
    }

    fn status(ws: &str, state: WorkspaceState, task: Option<&str>) -> WorkspaceStatus {
        WorkspaceStatus {
            workspace: ws.into(),
            current_task: task.map(str::to_string),
            state,
            last_transition: chrono::Utc::now(),
            last_seen: chrono::Utc::now(),
            agent_session: None,
            pause: None,
        }
    }

    /// A local machine with a dev slot (working a task whose `agent:` is set)
    /// and a review slot serving a review task; a remote with one idle slot.
    fn machines_input() -> MachinesInput {
        let mut working = issue_full("t1", "in-progress", &[], Some("alpha"));
        working
            .task
            .params
            .insert("agent".into(), "qa".into());
        let mut records = HashMap::new();
        records.insert(
            "gpu".to_string(),
            MachineRecord {
                path: "/usr/local/bin/shelbi".into(),
                version: "0.10.0".into(),
                compatible: true,
                source: "path".into(),
                checked_at: chrono::Utc::now(),
                host: None,
            },
        );
        let mut statuses = HashMap::new();
        statuses.insert(
            "alpha".to_string(),
            status("alpha", WorkspaceState::AwaitingInput, Some("t1")),
        );
        let mut review_slots = HashMap::new();
        review_slots.insert(
            "review".to_string(),
            ReviewSlot {
                task_id: "r9".into(),
                state: ReviewState::Serving,
                url: Some("http://localhost:3001".into()),
            },
        );
        let mut branches = HashMap::new();
        branches.insert("t1".to_string(), "jlong/t1".to_string());
        branches.insert("r9".to_string(), "jlong/r9".to_string());
        let mut titles = HashMap::new();
        titles.insert("r9".to_string(), "Review me".to_string());
        let mut runners = HashMap::new();
        runners.insert("t1".to_string(), "Codex".to_string());
        runners.insert("r9".to_string(), "Claude".to_string());
        MachinesInput {
            display_name: Some("Demo".into()),
            machines: vec![
                machine("local", MachineKind::Local, None),
                machine("gpu", MachineKind::Ssh, Some("gpu.lan")),
                machine("box", MachineKind::Ssh, None),
            ],
            workspaces: vec![
                (ws_spec("alpha", "local"), false),
                (ws_spec("review", "local"), true),
                (ws_spec("gpu-1", "gpu"), false),
            ],
            records,
            notices: HashMap::from([("gpu".to_string(), CUT_OFF_NOTICE.to_string())]),
            statuses,
            in_progress: vec![working],
            review_slots,
            branches,
            titles,
            runners,
        }
    }

    #[test]
    fn machines_group_every_workspace_under_its_machine() {
        let model = MachinesModel::build(&machines_input());
        let names: Vec<(&str, Vec<&str>)> = model
            .machines
            .iter()
            .map(|m| {
                (
                    m.name.as_str(),
                    m.workspaces.iter().map(|w| w.name.as_str()).collect(),
                )
            })
            .collect();
        // Declared order, review slots included, a machine with none kept.
        assert_eq!(
            names,
            vec![
                ("local", vec!["alpha", "review"]),
                ("gpu", vec!["gpu-1"]),
                ("box", vec![]),
            ]
        );
        assert_eq!(model.display_name.as_deref(), Some("Demo"));
        assert_eq!(model.workspace_count(), 3);
        assert_eq!(model.workspace_positions(), vec![(0, 0), (0, 1), (1, 0)]);
        let notices: Vec<_> = model.machines.iter().map(|m| m.notice.as_deref()).collect();
        assert_eq!(notices, [None, Some(CUT_OFF_NOTICE), None]);
        let local = &model.machines[0];
        assert!(local.is_local);
        assert_eq!(local.reachability, Reachability::Reachable, "the hub is never probed");
        assert!(local.remote.is_none());
        let gpu = &model.machines[1];
        assert_eq!(gpu.reachability, Reachability::Unknown, "checking until probed");
        assert_eq!(gpu.remote.as_ref().map(|r| r.version.as_str()), Some("0.10.0"));
        assert!(model.machines[2].remote.is_none(), "not set up yet");
    }

    #[test]
    fn an_idle_workspace_on_an_offline_machine_is_offline() {
        let mut gpu = MachinesModel::build(&machines_input()).machines.remove(1);
        let mut slot = MachineWorkspace { name: "gpu-1".into(), ..MachineWorkspace::default() };
        let says = |m: &MachineRow, w: &MachineWorkspace| (m.workspace_badge(w).0, m.task_cell(w));
        for reachability in [Reachability::Reachable, Reachability::Unknown, Reachability::unreachable("timed out")] {
            gpu.reachability = reachability;
            assert_eq!(says(&gpu, &slot), ("idle", "idle".into()), "{:?}", gpu.reachability);
        }
        let offline = Some(shelbi_core::MachineOffline::default());
        gpu.reachability = Reachability::Unreachable { error: "offline".into(), offline };
        assert_eq!(says(&gpu, &slot), ("offline", "offline".into()));
        // One with work on it keeps saying which.
        slot.state = Some(WorkspaceState::Working);
        slot.assignment = SlotAssignment::InProgress(vec!["t1".into()]);
        assert_eq!(says(&gpu, &slot), ("working", "in_progress: t1".into()));
    }

    #[test]
    fn machines_rows_carry_workspace_list_state_agent_task_branch_and_review() {
        let model = MachinesModel::build(&machines_input());
        let alpha = &model.machines[0].workspaces[0];
        assert_eq!(alpha.assignment.cell(), "in_progress: t1");
        assert_eq!(alpha.agent.as_deref(), Some("qa"), "the task's agent: wins");
        assert_eq!(alpha.task_title.as_deref(), Some("Task t1"));
        assert_eq!(alpha.branch.as_deref(), Some("jlong/t1"));
        assert_eq!(alpha.state, Some(WorkspaceState::AwaitingInput));
        assert!(alpha.review.is_none());
        assert_eq!(alpha.runner.as_deref(), Some("Codex"));
        assert_eq!(alpha.task_cell(), "in_progress: Task t1");

        let review = &model.machines[0].workspaces[1];
        assert!(review.is_review_slot);
        assert_eq!(review.assignment.cell(), "review: r9");
        assert_eq!(review.agent.as_deref(), Some(REVIEW_SLOT_AGENT));
        assert_eq!(review.task_title.as_deref(), Some("Review me"));
        assert_eq!(review.branch.as_deref(), Some("jlong/r9"));
        assert_eq!(review.runner.as_deref(), Some("Claude"));
        assert_eq!(review.task_cell(), "review: Review me");
        let slot = review.review.as_ref().expect("a review slot");
        assert_eq!(slot.label(), "serving");
        assert_eq!(slot.url.as_deref(), Some("http://localhost:3001"));

        let idle = &model.machines[1].workspaces[0];
        assert_eq!(idle.assignment, SlotAssignment::Idle);
        assert_eq!(idle.assignment.cell(), "idle");
        assert!(idle.agent.is_none() && idle.branch.is_none() && idle.state.is_none());
        assert!(idle.runner.is_none());
        assert_eq!(idle.task_cell(), "idle");
    }

    #[test]
    fn machines_default_agent_and_diverged_assignments_match_workspace_list() {
        let mut input = machines_input();
        input.in_progress[0].task.params.clear();
        input
            .in_progress
            .push(issue_full("t2", "in-progress", &[], Some("alpha")));
        let model = MachinesModel::build(&input);
        let alpha = &model.machines[0].workspaces[0];
        assert_eq!(alpha.agent.as_deref(), Some(DEFAULT_TASK_AGENT));
        assert_eq!(alpha.assignment.cell(), "in_progress: t1, t2");
        assert_eq!(alpha.task_cell(), "in_progress: t1, t2", "no one title for two tasks");
    }

    #[test]
    fn machines_probe_remotes_only_and_fold_their_results() {
        let mut model = MachinesModel::build(&machines_input());
        assert_eq!(
            model.probe_targets(),
            vec![
                ("gpu".to_string(), "gpu.lan".to_string()),
                // An ssh machine with no host is reached by its name.
                ("box".to_string(), "box".to_string()),
            ]
        );
        let mut results = HashMap::new();
        results.insert(
            "gpu".to_string(),
            Reachability::unreachable("ssh: connect to host gpu.lan port 22: Operation timed out"),
        );
        // A stray result for the local machine is ignored.
        results.insert(
            "local".to_string(),
            Reachability::unreachable("x"),
        );
        model.fold_reachability(&results);
        assert_eq!(model.machines[0].reachability, Reachability::Reachable);
        assert!(matches!(
            model.machines[1].reachability,
            Reachability::Unreachable { .. }
        ));
        assert_eq!(model.machines[2].reachability, Reachability::Unknown);
    }

    #[test]
    fn machines_labels_read_like_the_tui() {
        assert_eq!(
            reachability_label(&Reachability::Unknown, 40),
            ("○ checking…".to_string(), Tone::DarkGray)
        );
        assert_eq!(
            reachability_label(&Reachability::Reachable, 40),
            ("● reachable".to_string(), Tone::Green)
        );
        let (text, tone) = reachability_label(
            &Reachability::unreachable("a very long ssh failure reason"),
            10,
        );
        assert_eq!(text, "● unreachable: a very lo…");
        assert_eq!(tone, Tone::Red);
        let now = Utc::now();
        let offline = |last_seen, expired| Reachability::Unreachable {
            error: "offline".into(),
            offline: Some(shelbi_core::MachineOffline { last_seen, expired }),
        };
        let seen = offline(Some(now - chrono::TimeDelta::hours(2)), false);
        assert_eq!(reachability_label(&seen, 40), ("● offline".to_string(), Tone::Red));
        assert_eq!(offline_detail(&seen, now).as_deref(), Some("last seen 2h ago"));
        assert_eq!(offline_detail(&offline(None, false), now), None, "no usable time");
        assert_eq!(offline_detail(&offline(None, true), now).as_deref(), Some("its Tailscale key has expired"));
        assert_eq!(offline_detail(&Reachability::unreachable("x"), now), None);
        assert_eq!(
            remote_binary_label(None).0,
            "not set up — run `shelbi machine setup`"
        );
        assert_eq!(workspace_state_badge(None), ("idle", Tone::DarkGray));
        assert_eq!(
            workspace_state_badge(Some(WorkspaceState::Serving)),
            ("serving", Tone::Cyan)
        );
    }

    #[test]
    fn error_log_counts_unread() {
        let rows = vec![
            (
                ErrorLogEntry {
                    ts: "2026-10-03T10:00:00Z".into(),
                    message: "boom".into(),
                    source: Some("kanban".into()),
                },
                true,
            ),
            (
                ErrorLogEntry {
                    ts: "2026-10-03T09:00:00Z".into(),
                    message: "older".into(),
                    source: None,
                },
                false,
            ),
        ];
        let model = ErrorLogModel::from_entries(&rows);
        assert_eq!(model.entries.len(), 2);
        assert_eq!(model.unread, 1);
        assert_eq!(model.entries[0].source.as_deref(), Some("kanban"));
    }

    #[test]
    fn waiting_badge_is_a_blue_ellipsis_apart_from_the_yellow_question() {
        let waiting = WorkspaceBadge::Waiting.decoration();
        assert_eq!(waiting.glyph, "⋯");
        assert_eq!(waiting.color, DecorationColor::Blue);
        assert_eq!(WorkspaceBadge::Waiting.label(), "Waiting");
        let question = WorkspaceBadge::AwaitingInput.decoration();
        assert_eq!(question.glyph, "?");
        assert_eq!(question.color, DecorationColor::Yellow);
    }

    #[test]
    fn serving_review_badge_is_cyan_check() {
        // A live, URL-less review resolves to Serving (see
        // `shelbi_orchestrator::workspace::review_slot_serving`), and Serving
        // must read as a cyan ✓ — the "ready for review" mark.
        let dec = ReviewState::Serving.decoration();
        assert_eq!(dec.glyph, "✓");
        assert_eq!(dec.color, DecorationColor::Cyan);
    }

    #[test]
    fn loading_review_badge_is_muted_not_yellow() {
        // A review whose declared server isn't up yet stays Loading, and its ▶
        // must render in the design's muted tint (`#7a7a7a` via
        // `DecorationColor::Muted`), never the old alert-yellow.
        let dec = ReviewState::Loading.decoration();
        assert_eq!(dec.glyph, "▶");
        assert_eq!(dec.color, DecorationColor::Muted);
        assert_ne!(dec.color, DecorationColor::Yellow);
    }

    #[test]
    fn pending_review_badge_is_muted_dot() {
        let dec = ReviewState::Pending.decoration();
        assert_eq!(dec.glyph, "·");
        assert_eq!(dec.color, DecorationColor::DarkGray);
    }

    fn header_row(task: Option<&str>, badge: WorkspaceBadge, remote: bool) -> WorkspaceRow {
        WorkspaceRow {
            name: "alpha".into(),
            machine: if remote { "gpu-box" } else { "hub" }.into(),
            is_remote: remote,
            current_task: task.map(str::to_string),
            agent: task.map(|_| "developer".to_string()),
            badge,
            pause_reason: None,
            pause_detail: None,
            waiting_on: None,
        }
    }

    fn details(task: Option<(&str, &str)>, branch: Option<&str>) -> WorkspaceDetailsInfo {
        WorkspaceDetailsInfo {
            task: task.map(|(id, title)| (id.to_string(), title.to_string())),
            branch: branch.map(str::to_string),
            ..WorkspaceDetailsInfo::default()
        }
    }

    #[test]
    fn a_working_workspace_header_shows_task_branch_machine_and_state() {
        let row = header_row(Some("cold-start"), WorkspaceBadge::Working, false);
        let d = details(Some(("cold-start", "Cold-start cache")), Some("jlong/cold-start"));
        let h = WorkspaceHeader::build(&row, Some(&d));
        assert_eq!(h.task_line().as_deref(), Some("cold-start  Cold-start cache"));
        assert_eq!(h.location_line(), "hub · jlong/cold-start");
        assert_eq!(h.agent.as_deref(), Some("Developer"));
        assert_eq!(h.state, WorkspaceBadge::Working);
        assert_eq!(h.state.label(), "Working");
        assert_eq!(h.state_decoration().glyph, "⏵");
        assert!(!WorkspaceHeader::needs_details(&row, Some(&d)));
    }

    #[test]
    fn the_header_shows_the_id_alone_until_the_title_resolves() {
        let row = header_row(Some("cold-start"), WorkspaceBadge::AwaitingInput, false);
        let h = WorkspaceHeader::build(&row, None);
        assert_eq!(h.task_line().as_deref(), Some("cold-start"));
        assert_eq!(h.location_line(), "hub");
        assert_eq!(h.state.label(), "Awaiting input");
        assert!(WorkspaceHeader::needs_details(&row, None));
    }

    #[test]
    fn details_for_a_previous_task_never_label_a_new_one() {
        // The row moved on to a new task; the details still describe the old.
        let row = header_row(Some("next-task"), WorkspaceBadge::Working, false);
        let stale = details(Some(("cold-start", "Cold-start cache")), Some("jlong/cold-start"));
        let h = WorkspaceHeader::build(&row, Some(&stale));
        assert_eq!(h.task_line().as_deref(), Some("next-task"));
        assert_eq!(h.branch, None, "the old task's branch is not shown");
        assert!(WorkspaceHeader::needs_details(&row, Some(&stale)));

        // A handoff idled the row: the old task's title and branch go too.
        let idle = header_row(None, WorkspaceBadge::Idle, false);
        let h = WorkspaceHeader::build(&idle, Some(&stale));
        assert_eq!(h.task_line(), None);
        assert_eq!(h.branch, None);
        assert_eq!(h.state.label(), "Idle");
        assert!(WorkspaceHeader::needs_details(&idle, Some(&stale)));
    }

    #[test]
    fn an_idle_workspace_header_shows_its_worktree_branch() {
        let row = header_row(None, WorkspaceBadge::Idle, false);
        let d = details(None, Some("main"));
        let h = WorkspaceHeader::build(&row, Some(&d));
        assert_eq!(h.task_line(), None);
        assert_eq!(h.agent, None);
        assert_eq!(h.location_line(), "hub · main");
        assert!(!WorkspaceHeader::needs_details(&row, Some(&d)));
    }

    #[test]
    fn a_remote_workspace_header_names_its_machine() {
        let row = header_row(Some("t-9"), WorkspaceBadge::AwaitingPermission, true);
        let d = details(Some(("t-9", "Ship it")), Some("jlong/t-9"));
        let h = WorkspaceHeader::build(&row, Some(&d));
        assert_eq!(h.location_line(), "gpu-box (remote) · jlong/t-9");
        assert_eq!(h.state.label(), "Needs permission");
        assert_eq!(h.state_decoration().color, DecorationColor::Red);
    }
}
