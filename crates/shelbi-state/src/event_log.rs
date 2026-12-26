//! Durable hub event stream: the append-only `events.log` and everything
//! that reads, writes, rotates, and delivers it.
//!
//! This is the event-stream *core* extracted from [`crate::workspace_status`],
//! whose job is pane/status observation. Responsibilities here:
//!
//! - the append-only `~/.shelbi/events.log`, its size-based rotation with a
//!   monotonic logical byte index (`.log.index.json` / `.log.rotation.json` /
//!   `.log.migration.json`) and crash recovery for the rename/index window;
//! - monotonic logical cursors ([`read_event_log_from`], [`event_log_head`],
//!   [`event_log_current_base`]) and each project's applied cursor
//!   ([`read_or_initialize_event_cursor`] / [`write_event_cursor`]), guarded
//!   by a durable per-project acked high-water mark (`event-cursor.hwm`) so a
//!   cursor that a stale index or a botched reinit rewinds behind an already
//!   acked position is detected and resumed from the mark, never replayed;
//!
//! ## On-disk bookkeeping files
//!
//! Every generation of `~/.shelbi/events.log` shares one monotonic *logical*
//! byte space; three sidecar files map physical file offsets into it, and a
//! per-project pair tracks how far each consumer has drained:
//!
//! - `events.log.index.json` ([`EventLogIndex`]) — the persisted `current_base`
//!   / `previous_base` for the live file and the retained `.1` generation. This
//!   is the authority that keeps a logical cursor stable across rotation: an
//!   offset in `.1` still resolves, and a rotation only ever *raises* the bases,
//!   so an acked cursor is never remapped backwards. Absent only before the
//!   one-time legacy-offset migration establishes it.
//! - `events.log.rotation.json` ([`EventLogRotation`]) — the crash-recovery
//!   journal for the narrow rename/index window (see [`recover_event_log_rotation`]).
//! - `events.log.migration.json` ([`EventLogMigration`]) — the one-time marker
//!   pinning the legacy physical-offset cutoff while cursors are normalized.
//! - `<project>/event-cursor` — the consumer's *applied* logical position, and
//!   `<project>/event-cursor.hwm` — the monotonic high-water mark of everything
//!   it has ever acked. The mark only moves forward, so the reader treats a
//!   cursor found behind it as a rewind ([`reconcile_cursor_with_hwm`]).
//!
//! ## Retention
//!
//! A cursor holds rotation back only while its project is registered and it has
//! acked within [`EVENT_CURSOR_ACTIVE_WINDOW`], and only up to
//! [`events_log_ceiling`]; rotating past a cursor logs the consumer that lost
//! data ([`ConsumerLoss`]). `shelbi doctor` reports a deferral through
//! [`event_log_rotation_status`]. Readers that aren't consumers use the
//! generation-aware readers ([`read_event_log_tail`], [`read_event_log_since`]
//! and friends), which read under the lock.
//!
//! ## Also in this module
//!
//! - the normalized, harness-neutral [`EventEnvelope`] and its [`EventKind`]
//!   vocabulary, plus the [`HandoffCause`] reason classification shared with
//!   `shelbi orchestrator events drain`;
//! - the delivery-id derivation ([`delivery_id`]) the Codex native bridge's
//!   durable event queue keys its batches on;
//! - the write sinks — the direct `O_APPEND` `append_event_line` and the
//!   daemon-socket-preferring [`emit_event_body`] — and every typed
//!   `append_*_event` producer that feeds the stream;
//! - the dormant push callback socket ([`ORCH_EVENT_CALLBACK_SOCK_ENV`]).
//!
//! Both stream consumers reach it through the cursor/read primitives here: the
//! drain command (`shelbi orchestrator events drain`) and the Codex native
//! bridge (`shelbi_orchestrator::wake`), which also derives its queue batch
//! ids via [`delivery_id`].

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use chrono::{DateTime, SecondsFormat, Utc};
use serde::{Deserialize, Serialize};
use shelbi_core::platform::ipc::UnixStream;

use shelbi_core::{Column, IntegrationMode, Result, StatusCategory, DEFAULT_WORKFLOW_NAME};

use crate::workspace_status::WorkspaceState;
use crate::{
    acquire_file_lock, acquire_file_lock_deadline, atomic_write, ensure_dir, project_dir,
    projects_dir, shelbi_home,
};

/// Harness callback socket for push-capable orchestrator runners.
///
/// When set, every successfully appended `events.log` line is also delivered
/// as a newline-delimited [`EventEnvelope`] JSON object to this Unix socket.
/// Delivery is best-effort by design: Shelbi is the event transport, not the
/// scheduler. A missing or failing callback never replaces the durable log;
/// runners without push support keep draining or tailing `events.log`.
pub const ORCH_EVENT_CALLBACK_SOCK_ENV: &str = "SHELBI_ORCH_EVENT_CALLBACK_SOCK";

/// Normalized, harness-neutral event envelope.
///
/// The `line` field is exactly the event-stream record that polling runners
/// consume from `events.log`; push-capable runners receive this same envelope
/// over their callback transport so both paths share semantics.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventEnvelope {
    pub version: u8,
    pub transport: String,
    pub kind: EventKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timestamp: Option<String>,
    pub line: String,
}

impl EventEnvelope {
    pub fn from_log_line(line: &str) -> Self {
        let mut parts = line.split_whitespace();
        let timestamp = parts.next().map(str::to_string);
        let body = match timestamp.as_deref() {
            Some(ts) => line.strip_prefix(ts).map(str::trim_start).unwrap_or(line),
            None => line,
        };
        let project = event_field(body, "project").map(str::to_string);
        Self {
            version: 1,
            transport: "shelbi.events".to_string(),
            kind: EventKind::from_body(body),
            project,
            timestamp,
            line: line.to_string(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum EventKind {
    Heartbeat,
    /// `project=P reminder id=<id> text="..."`: an awareness reminder came due.
    Reminder,
    /// `project=P job id=<id> kind=<kind> ... status=<status>`: a watched job
    /// finished.
    JobDone,
    /// `project=P job id=<id> overdue estimate=<d> elapsed=<d> label="..."`: a
    /// running job ran past its estimate.
    JobOverdue,
    /// `project=P task=<id> overdue estimate=<d> elapsed=<d>`: an active task
    /// ran past its estimate.
    TaskOverdue,
    /// `project=P machine=<name> state=<offline|online> source=tailscale ...`:
    /// a machine the project uses dropped off the tailnet or came back.
    Machine,
    Task,
    Workspace,
    WorkspacePane,
    Message,
    Clarification,
    Dispatch,
    ReviewReady,
    Send,
    Rebase,
    Ci,
    Comment,
    Zen,
    ZenDryrun,
    Supervision,
    Integration,
    Project,
    External,
}

/// The kind of an event body (timestamp already stripped) that its first words
/// after the optional `project=` scope settle: `reminder`, `job` (or `job
/// id=<id> overdue`), `task=<id> overdue`, or `machine=<name> state=<state>`.
fn awareness_kind(body: &str) -> Option<EventKind> {
    let words = split_event_words(body);
    let mut words = words.iter().copied().skip_while(|w| w.starts_with("project="));
    match words.next()? {
        "reminder" => Some(EventKind::Reminder),
        // A job's free text is quoted, so a bare `overdue` is the verb.
        "job" if words.any(|w| w == "overdue") => Some(EventKind::JobOverdue),
        "job" => Some(EventKind::JobDone),
        w if w.starts_with("task=") && words.next() == Some("overdue") => {
            Some(EventKind::TaskOverdue)
        }
        w if w.starts_with("machine=") && words.next().is_some_and(|w| w.starts_with("state=")) => {
            Some(EventKind::Machine)
        }
        _ => None,
    }
}

/// Split an events line into words like `split_whitespace`, except that a
/// double-quoted value (`text="check the tap PR"`) stays one word, quotes
/// included. Awareness lines quote their free-text fields this way (see
/// [`quote_event_text`]); every reader that walks `key=value` words should
/// split with this so a reminder's text can't forge a field or a verb.
///
/// A quote opens only right after a word's first `=` (or at the start of a
/// word) and closes at the next `"`, so a stray quote inside an older line's
/// unquoted value doesn't swallow the words after it.
pub fn split_event_words(line: &str) -> Vec<&str> {
    let mut words = Vec::new();
    let mut start: Option<usize> = None;
    // Inside a quoted value.
    let mut quoted = false;
    // Byte index just past the current word's first `=`: the only place a
    // quoted value may open.
    let mut value_at: Option<usize> = None;
    for (i, c) in line.char_indices() {
        match start {
            None if c.is_whitespace() => {}
            None => {
                start = Some(i);
                quoted = c == '"';
                value_at = (c == '=').then_some(i + 1);
            }
            Some(_) if quoted => quoted = c != '"',
            Some(s) if c.is_whitespace() => {
                words.push(&line[s..i]);
                start = None;
            }
            Some(_) if c == '=' && value_at.is_none() => value_at = Some(i + 1),
            Some(_) if c == '"' && value_at == Some(i) => quoted = true,
            Some(_) => {}
        }
    }
    if let Some(s) = start {
        words.push(&line[s..]);
    }
    words
}

/// A word's value with one pair of surrounding double quotes removed
/// (`"a b"` -> `a b`); unquoted values pass through.
pub fn unquote_event_value(value: &str) -> &str {
    value
        .strip_prefix('"')
        .and_then(|v| v.strip_suffix('"'))
        .unwrap_or(value)
}

/// Quote free text for an events line: `"` becomes `'`, every control
/// character (newlines included) becomes a space, and the text is cut to
/// `max` chars with an ellipsis. The result is one [`split_event_words`]
/// word, readable by the activity feed's `parse_kv` as well.
pub fn quote_event_text(text: &str, max: usize) -> String {
    let cleaned: String = text
        .trim()
        .chars()
        .map(|c| match c {
            '"' => '\'',
            c if c.is_control() => ' ',
            c => c,
        })
        .collect();
    format!("\"{}\"", truncate_with_ellipsis(&cleaned, max))
}

/// How many chars of a reminder's text, a job's label, or its detail line an
/// event carries.
const AWARENESS_TEXT_BUDGET: usize = 200;

impl EventKind {
    fn from_body(body: &str) -> Self {
        // Awareness lines carry free text (`text="..."`, `label="..."`) that
        // may contain any of the substrings the broad branches below look
        // for (` heartbeat`, ` ci `, ` task=`), so classify them first, on
        // their leading verb.
        if let Some(kind) = awareness_kind(body) {
            return kind;
        }
        // Prefix events may also carry `task=` / `workspace=` metadata. Match
        // their discriminator before those broad field-based branches or a
        // send verdict is mislabeled as an ordinary workspace event.
        if body.starts_with("review-ready ") || body == "review-ready" {
            // A review-ready line carries `task=` / `workspace=` metadata, so
            // match its leading discriminator before the broad field branches
            // below or the "review is serving" signal would be mislabeled as an
            // ordinary task/workspace transition.
            EventKind::ReviewReady
        } else if body.starts_with("send ") || body == "send" {
            EventKind::Send
        } else if body.contains(" heartbeat") || body.ends_with(" heartbeat") {
            EventKind::Heartbeat
        } else if body.contains(" ci ") {
            // A `ci` state-change line carries `task=` metadata, so match its
            // ` ci ` discriminator before the broad `task=` branch below or a
            // CI verdict would be mislabeled as an ordinary task transition.
            EventKind::Ci
        } else if body.contains(" comment ") {
            // An issue-comment line carries `task=` metadata, so match its
            // ` comment ` discriminator before the broad `task=` branch below or
            // a new-comment notice would be mislabeled as an ordinary task
            // transition.
            EventKind::Comment
        } else if body.contains(" task=") || body.starts_with("task=") {
            EventKind::Task
        } else if body.contains(" workspace=") || body.starts_with("workspace=") {
            if body.contains(" pane_alive=") {
                EventKind::WorkspacePane
            } else if body.contains(" supervision=") {
                EventKind::Supervision
            } else {
                EventKind::Workspace
            }
        } else if body.contains(" message=") || body.starts_with("message=") {
            EventKind::Message
        } else if body.contains(" question=") || body.starts_with("question=") {
            EventKind::Clarification
        } else if body.contains(" dispatch ") || body.starts_with("dispatch ") {
            EventKind::Dispatch
        } else if body.contains(" rebase ") || body.starts_with("rebase ") {
            EventKind::Rebase
        } else if body.contains(" mode=zen ") {
            EventKind::Zen
        } else if body.contains(" zen-dryrun ") || body.starts_with("zen-dryrun ") {
            EventKind::ZenDryrun
        } else if body.contains(" supervision=") {
            EventKind::Supervision
        } else if body.contains(" integration ") {
            EventKind::Integration
        } else if body.contains(" project=") || body.starts_with("project=") {
            EventKind::Project
        } else {
            EventKind::External
        }
    }
}

/// The normalized, canonical cause token for the ready-marker handoff: a
/// worker wrote its ready marker and the hub poller promoted the task into the
/// handoff (review) category. This is the single source of truth for that wire
/// token — the emitter (the poller's ready-handoff path calls
/// [`append_task_event`] with this) and the orchestrator instruction template
/// both key off this exact string, so they can never drift apart silently
/// (`ready_marker_handoff_contract` pins them together).
pub const READY_MARKER_HANDOFF_CAUSE: &str = "workspace:ready-marker";

/// The `reason=` token stamped on the review→done move the hub poller makes
/// when it discovers a task's PR was already merged on GitHub out-of-band and
/// reconciles the board to match (skipping the local merge, since GitHub has
/// already integrated the branch). Distinct from every human/accept cause so
/// the activity feed and the orchestrator's event drain can tell an automated
/// GitHub-merge reconcile apart from a `user:review` accept. Emitted by
/// [`append_github_merge_reconcile_event`].
pub const GITHUB_MERGE_RECONCILE_CAUSE: &str = "poller:github-merge-reconcile";

/// The `reason=` token stamped on a status transition the hub poller emits when
/// [`crate::IssueStore::poll_changes`] reports that a human moved an issue on the
/// tracker itself — closing it on github.com (→ done), reopening or relabeling it
/// (→ the matching status). Distinct from every worker/human/merge cause so the
/// activity feed and the orchestrator's drain can tell an *external* reconcile
/// (someone edited the issue outside shelbi) apart from a shelbi-driven move.
/// Emitted via [`append_task_event`] from the poller's issue-reconcile pass.
pub const EXTERNAL_ISSUE_RECONCILE_CAUSE: &str = "poller:issue-reconcile";

/// The `reason=` token stamped on the notice the hub poller emits when
/// [`crate::IssueStore::poll_changes`] surfaces a new issue comment added on the
/// tracker (plan D4 — "poll_changes surfaces new comments into the event log so
/// the orchestrator is aware"). Emitted via [`append_issue_comment_event`].
pub const EXTERNAL_ISSUE_COMMENT_CAUSE: &str = "poller:issue-comment";

/// The `reason=` token stamped on the creation event the hub poller emits when
/// [`crate::IssueStore::poll_changes`] first surfaces a tracker issue Shelbi
/// didn't create (in any status, `backlog` included): a card adopted onto the
/// board past the reconcile baseline. Unlike an [`EXTERNAL_ISSUE_RECONCILE_CAUSE`]
/// move (a `from -> to` between two columns we've seen), an adoption has no prior
/// column, so the line reports the card came into existence in that status
/// (`from == to`), exactly as `issue add` does. Carrying its own cause keeps the activity feed and the
/// orchestrator's drain able to tell a first-sighting adoption apart from a real
/// external move. Emitted via [`append_task_event`] from the poller's
/// issue-reconcile pass.
pub const ISSUE_ADOPTION_CAUSE: &str = "poller:issue-adopt";

/// Every historical `reason=` token that has meant the ready-marker handoff.
/// The canonical spelling changed over time
/// (`worker:review-marker` → `workspace:review-marker` →
/// `workspace:ready-marker`), so all three must keep classifying as this cause
/// or old `events.log` lines — and any long-lived orchestrator rules keyed off
/// the older token — would stop parsing. The canonical
/// [`READY_MARKER_HANDOFF_CAUSE`] is listed first.
pub const READY_MARKER_HANDOFF_ALIASES: &[&str] = &[
    READY_MARKER_HANDOFF_CAUSE,
    "workspace:review-marker",
    "worker:review-marker",
];

/// A recognized, typed transition cause parsed from an `events.log` line's
/// `reason=` token. Lets callers match on the *meaning* of a handoff instead
/// of string-comparing against the drifting historical spellings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HandoffCause {
    /// A worker's ready marker promoted its task into the handoff category.
    /// See [`READY_MARKER_HANDOFF_CAUSE`] / [`READY_MARKER_HANDOFF_ALIASES`].
    ReadyMarker,
}

impl HandoffCause {
    /// Classify a raw `reason=` token, accepting every historical alias.
    /// Returns `None` for a reason that isn't a recognized handoff cause.
    pub fn from_reason(reason: &str) -> Option<Self> {
        if READY_MARKER_HANDOFF_ALIASES.contains(&reason) {
            Some(HandoffCause::ReadyMarker)
        } else {
            None
        }
    }

    /// The normalized token this cause serializes to (what fresh emitter
    /// output carries, regardless of which alias was parsed in).
    pub fn as_token(self) -> &'static str {
        match self {
            HandoffCause::ReadyMarker => READY_MARKER_HANDOFF_CAUSE,
        }
    }
}

/// `~/.shelbi/events.log`.
pub fn events_log_path() -> Result<PathBuf> {
    Ok(shelbi_home()?.join("events.log"))
}

const EVENT_LOG_INDEX_VERSION: u8 = 1;

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
struct EventLogIndex {
    version: u8,
    previous_base: Option<u64>,
    current_base: u64,
}

impl EventLogIndex {
    /// Logical offset of the oldest byte the index says is retained.
    fn earliest(&self) -> u64 {
        self.previous_base.unwrap_or(self.current_base)
    }
}

impl Default for EventLogIndex {
    fn default() -> Self {
        Self {
            version: EVENT_LOG_INDEX_VERSION,
            previous_base: None,
            current_base: 0,
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
struct EventLogRotation {
    version: u8,
    old_base: u64,
    old_len: u64,
    old_dev: u64,
    old_ino: u64,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
struct EventLogMigration {
    version: u8,
    current_len: u64,
}

/// Raw bytes read from the retained event-log generations using one monotonic
/// logical byte cursor. `start + bytes.len()` is the logical head captured by
/// this read; callers may hold back a final unterminated line and advance less.
#[derive(Debug)]
pub struct EventLogRead {
    pub start: u64,
    pub head: u64,
    pub bytes: Vec<u8>,
}

impl EventLogRead {
    /// The bytes as text, with anything that isn't UTF-8 replaced so one damaged
    /// line can't hide the rest of the log.
    pub fn text(&self) -> std::borrow::Cow<'_, str> {
        String::from_utf8_lossy(&self.bytes)
    }
}

fn event_log_index_path(path: &Path) -> PathBuf {
    path.with_extension("log.index.json")
}

fn event_log_rotation_path(path: &Path) -> PathBuf {
    path.with_extension("log.rotation.json")
}

fn event_log_migration_path(path: &Path) -> PathBuf {
    path.with_extension("log.migration.json")
}

fn event_log_lock_path(path: &Path) -> PathBuf {
    path.with_extension("log.lock")
}

fn save_event_log_index(path: &Path, index: &EventLogIndex) -> Result<()> {
    let bytes = serde_json::to_vec(index)
        .map_err(|e| shelbi_core::Error::Other(format!("serialize event-log index: {e}")))?;
    atomic_write(&event_log_index_path(path), &bytes)
}

fn event_cursor_paths() -> Result<Vec<PathBuf>> {
    let dir = projects_dir()?;
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(shelbi_core::Error::Io(e)),
    };
    let mut paths = Vec::new();
    for entry in entries {
        let entry = entry.map_err(shelbi_core::Error::Io)?;
        if entry.file_type().map_err(shelbi_core::Error::Io)?.is_dir() {
            paths.push(entry.path().join("event-cursor"));
        }
    }
    paths.sort();
    Ok(paths)
}

fn load_or_create_event_log_migration(path: &Path, current_len: u64) -> Result<EventLogMigration> {
    let migration_path = event_log_migration_path(path);
    match fs::read_to_string(&migration_path) {
        Ok(text) => {
            let migration: EventLogMigration = serde_json::from_str(&text).map_err(|e| {
                shelbi_core::Error::Other(format!("invalid event-log migration marker: {e}"))
            })?;
            if migration.version != EVENT_LOG_INDEX_VERSION {
                return Err(shelbi_core::Error::Other(format!(
                    "unsupported event-log migration version {}",
                    migration.version
                )));
            }
            Ok(migration)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let migration = EventLogMigration {
                version: EVENT_LOG_INDEX_VERSION,
                current_len,
            };
            let bytes = serde_json::to_vec(&migration).map_err(|e| {
                shelbi_core::Error::Other(format!("serialize event-log migration marker: {e}"))
            })?;
            atomic_write(&migration_path, &bytes)?;
            Ok(migration)
        }
        Err(e) => Err(shelbi_core::Error::Io(e)),
    }
}

fn cleanup_event_log_migration(path: &Path) {
    let migration_path = event_log_migration_path(path);
    if let Err(error) = fs::remove_file(&migration_path) {
        if error.kind() != std::io::ErrorKind::NotFound {
            tracing::warn!(
                %error,
                path = %migration_path.display(),
                "event-log migration committed but marker cleanup failed"
            );
        }
    }
}

/// Before the logical index existed, project cursors were physical offsets
/// into the current `events.log`. The legacy reader treated an offset beyond
/// the current file length as a rotation and restarted at zero. Preserve that
/// behavior exactly once, while establishing the first logical index; after
/// the index exists, a future cursor is corruption and must fail closed.
fn normalize_legacy_event_cursors(current_len: u64) -> Result<()> {
    for cursor_path in event_cursor_paths()? {
        let text = match fs::read_to_string(&cursor_path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(shelbi_core::Error::Io(e)),
        };
        if text
            .trim()
            .parse::<u64>()
            .map_or(true, |cursor| cursor > current_len)
        {
            atomic_write(&cursor_path, b"0")?;
            // The acked high-water mark is a *logical*-space value. When this
            // one-time physical→logical migration restarts a cursor at zero, any
            // pre-existing mark is a stale physical offset that would otherwise
            // resurrect the reset cursor on the next read, so drop it too. In a
            // real upgrade no mark exists yet (the old binary never wrote one),
            // making this a no-op; it only bites synthetic pre-seeded state.
            let hwm_path = cursor_path.with_file_name("event-cursor.hwm");
            if let Err(e) = fs::remove_file(&hwm_path) {
                if e.kind() != std::io::ErrorKind::NotFound {
                    return Err(shelbi_core::Error::Io(e));
                }
            }
        }
    }
    Ok(())
}

/// Finish or roll back the narrow rename/index crash window. Writers create
/// the journal before renaming current to `.1`, and do not recreate current
/// until the new index is durable. The journal's source identity and length
/// distinguish a genuine pre-rename current file from one recreated by a
/// degraded writer after rename.
fn optional_metadata(path: &Path) -> Result<Option<fs::Metadata>> {
    match fs::metadata(path) {
        Ok(metadata) => Ok(Some(metadata)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(shelbi_core::Error::Io(e)),
    }
}

fn metadata_matches_rotation_source(
    path: &Path,
    metadata: &fs::Metadata,
    rotation: &EventLogRotation,
) -> bool {
    metadata.len() == rotation.old_len
        && metadata_has_rotation_source_identity(path, metadata, rotation)
}

fn metadata_is_pre_rename_source(
    path: &Path,
    metadata: &fs::Metadata,
    rotation: &EventLogRotation,
) -> bool {
    metadata.len() >= rotation.old_len
        && metadata_has_rotation_source_identity(path, metadata, rotation)
}

/// An identity that can't be read never matches the journal's.
fn metadata_has_rotation_source_identity(
    path: &Path,
    metadata: &fs::Metadata,
    rotation: &EventLogRotation,
) -> bool {
    file_identity(path, metadata).is_ok_and(|id| id == (rotation.old_dev, rotation.old_ino))
}

/// The `(device, inode)` pair that names a file across a rename, read from
/// the metadata already in hand.
#[cfg(unix)]
fn file_identity(_path: &Path, metadata: &fs::Metadata) -> std::io::Result<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    Ok((metadata.dev(), metadata.ino()))
}

/// Windows: std's accessors for it are unstable, so open the file and ask
/// [`shelbi_core::platform::file_identity`] (volume serial, file index).
#[cfg(not(unix))]
fn file_identity(path: &Path, _metadata: &fs::Metadata) -> std::io::Result<(u64, u64)> {
    shelbi_core::platform::file_identity(&fs::File::open(path)?)
}

fn recover_event_log_rotation(path: &Path, index: &mut EventLogIndex) -> Result<()> {
    let journal_path = event_log_rotation_path(path);
    let text = match fs::read_to_string(&journal_path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(shelbi_core::Error::Io(e)),
    };
    let rotation: EventLogRotation = serde_json::from_str(&text).map_err(|e| {
        shelbi_core::Error::Other(format!("invalid event-log rotation journal: {e}"))
    })?;
    if rotation.version != EVENT_LOG_INDEX_VERSION {
        return Err(shelbi_core::Error::Other(format!(
            "unsupported event-log rotation journal version {}",
            rotation.version
        )));
    }

    let new_base = rotation.old_base.saturating_add(rotation.old_len);
    let rotated = path.with_extension("log.1");
    let current_metadata = optional_metadata(path)?;
    let rotated_metadata = optional_metadata(&rotated)?;
    let current_is_source = current_metadata
        .as_ref()
        .is_some_and(|metadata| metadata_is_pre_rename_source(path, metadata, &rotation));
    let rotated_is_source = rotated_metadata
        .as_ref()
        .is_some_and(|metadata| metadata_matches_rotation_source(&rotated, metadata, &rotation));

    if index.current_base == new_base && index.previous_base == Some(rotation.old_base) {
        if !rotated_is_source {
            return Err(shelbi_core::Error::Other(
                "committed event-log rotation does not match retained generation".into(),
            ));
        }
        if let Err(error) = fs::remove_file(&journal_path) {
            if error.kind() != std::io::ErrorKind::NotFound {
                tracing::warn!(
                    %error,
                    path = %journal_path.display(),
                    "committed event-log rotation journal cleanup failed"
                );
            }
        }
        return Ok(());
    }

    if index.current_base != rotation.old_base {
        return Err(shelbi_core::Error::Other(
            "event-log rotation journal does not match the persisted index".into(),
        ));
    }

    if current_is_source {
        // The process stopped after journaling but before rename. Leave
        // current untouched; the next append can retry rotation.
        if let Err(error) = fs::remove_file(&journal_path) {
            if error.kind() != std::io::ErrorKind::NotFound {
                tracing::warn!(
                    %error,
                    path = %journal_path.display(),
                    "pre-rename event-log rotation journal cleanup failed"
                );
            }
        }
        return Ok(());
    }

    if current_metadata.is_some() {
        return Err(shelbi_core::Error::Other(
            "event-log current file changed after rotation was journaled; refusing ambiguous recovery"
                .into(),
        ));
    }
    if !rotated_is_source {
        return Err(shelbi_core::Error::Other(
            "event-log rotated generation does not match its recovery journal".into(),
        ));
    }
    *index = EventLogIndex {
        version: EVENT_LOG_INDEX_VERSION,
        previous_base: Some(rotation.old_base),
        current_base: new_base,
    };
    save_event_log_index(path, index)?;
    if let Err(error) = fs::remove_file(&journal_path) {
        if error.kind() != std::io::ErrorKind::NotFound {
            tracing::warn!(
                %error,
                path = %journal_path.display(),
                "recovered event-log rotation journal cleanup failed"
            );
        }
    }
    Ok(())
}

fn load_event_log_index(path: &Path) -> Result<EventLogIndex> {
    let index_path = event_log_index_path(path);
    let (mut index, index_was_absent) = match fs::read_to_string(&index_path) {
        Ok(text) => (
            serde_json::from_str::<EventLogIndex>(&text)
                .map_err(|e| shelbi_core::Error::Other(format!("invalid event-log index: {e}")))?,
            false,
        ),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => (EventLogIndex::default(), true),
        Err(e) => return Err(shelbi_core::Error::Io(e)),
    };
    if index.version != EVENT_LOG_INDEX_VERSION {
        return Err(shelbi_core::Error::Other(format!(
            "unsupported event-log index version {}",
            index.version
        )));
    }
    recover_event_log_rotation(path, &mut index)?;
    let index_is_established = match fs::metadata(&index_path) {
        Ok(_) => true,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
        Err(e) => return Err(shelbi_core::Error::Io(e)),
    };
    if index_was_absent && !index_is_established {
        let current_len = match fs::metadata(path) {
            Ok(metadata) => metadata.len(),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => 0,
            Err(e) => return Err(shelbi_core::Error::Io(e)),
        };
        let migration = load_or_create_event_log_migration(path, current_len)?;
        normalize_legacy_event_cursors(migration.current_len)?;
        save_event_log_index(path, &index)?;
        cleanup_event_log_migration(path);
    } else if index_is_established {
        cleanup_event_log_migration(path);
    }
    Ok(index)
}

/// Logical start of the current `events.log` generation. Missing project
/// cursors initialize here, preserving the historical behavior of starting at
/// the current log rather than replaying an already-rotated legacy `.1`.
pub fn event_log_current_base() -> Result<u64> {
    let path = events_log_path()?;
    let _lock = acquire_file_lock(&event_log_lock_path(&path))?;
    Ok(load_event_log_index(&path)?.current_base)
}

pub fn event_log_head() -> Result<u64> {
    let path = events_log_path()?;
    let _lock = acquire_file_lock(&event_log_lock_path(&path))?;
    let index = load_event_log_index(&path)?;
    let len = match fs::metadata(path) {
        Ok(metadata) => metadata.len(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => 0,
        Err(e) => return Err(shelbi_core::Error::Io(e)),
    };
    Ok(index.current_base.saturating_add(len))
}

fn append_exact_log_range(
    path: &Path,
    offset: u64,
    len: u64,
    bytes: &mut Vec<u8>,
) -> Result<()> {
    if len == 0 {
        return Ok(());
    }
    let mut file = fs::File::open(path)
        .map_err(|e| shelbi_core::Error::Io(crate::annotate_io_error(path, e)))?;
    file.seek(SeekFrom::Start(offset))
        .map_err(shelbi_core::Error::Io)?;
    let before = bytes.len();
    file.take(len)
        .read_to_end(bytes)
        .map_err(shelbi_core::Error::Io)?;
    let read = (bytes.len() - before) as u64;
    if read != len {
        return Err(shelbi_core::Error::Other(format!(
            "event-log range in {} changed while reading: expected {len} bytes, read {read}",
            path.display()
        )));
    }
    Ok(())
}

/// Outcome of a deadline-bounded event-log read for the consuming feed
/// (`shelbi orchestrator events next --follow`). Unlike [`read_event_log_from`],
/// which blocks on the hub-global lock and fails closed on an expired cursor,
/// this reports both conditions as data so the follower can honor its deadline
/// and self-heal instead of hanging or dying silently.
pub enum FeedRead {
    /// Retained bytes from `cursor` forward.
    Read(EventLogRead),
    /// The hub-global `events.log.lock` could not be taken before the
    /// deadline / cancel fired. The caller should re-check its own deadline and
    /// termination signal, then retry.
    LockUnavailable,
    /// `cursor` predates the earliest retained generation: it fell more than one
    /// rotation behind and its bytes are gone. The follower must fast-forward to
    /// `earliest` (or beyond) and resynchronize rather than fail closed.
    CursorExpired {
        earliest: u64,
        current_base: u64,
        head: u64,
    },
}

/// Read retained event bytes from a monotonic logical cursor. A cursor in the
/// prior generation drains the remainder of `.1` and then current in one
/// contiguous result. Expired or future cursors fail closed instead of being
/// silently reset to a different generation.
pub fn read_event_log_from(cursor: u64) -> Result<EventLogRead> {
    let path = events_log_path()?;
    let _lock = acquire_file_lock(&event_log_lock_path(&path))?;
    match read_event_log_locked(cursor)? {
        FeedRead::Read(read) => Ok(read),
        FeedRead::CursorExpired { earliest, .. } => Err(shelbi_core::Error::Other(format!(
            "event cursor {cursor} predates earliest retained cursor {earliest}"
        ))),
        // The blocking acquire never returns without the lock held.
        FeedRead::LockUnavailable => unreachable!("blocking lock never reports unavailable"),
    }
}

/// For each task with a recorded status transition in the current `events.log`
/// generation, the status column its **most recent** transition landed it in,
/// scoped to `project`.
///
/// This is the hub-vs-external discriminator the poller's issue-reconcile pass
/// consults before reconciling a github board move: every shelbi-driven move (a
/// ready-marker handoff, an orchestrator `shelbi issue move`, a dispatch)
/// appends its own transition here, so a board move whose target this map
/// already records was made by the hub itself and must not be reconciled a
/// second time. A board move with no matching entry — a human changing the
/// status directly on github.com — is genuinely external and is reconciled.
///
/// Reads only the current generation: the reconcile window is seconds-to-minutes
/// and rotation is size-based and infrequent, so a hub move recent enough to
/// race a reconcile sweep is always still in the current generation. Task lines
/// that are not status transitions (a `task edit`; `ci`/`comment` lines already
/// classify as their own [`EventKind`]s) carry no ` -> ` segment and are
/// skipped. Best-effort and read-only; a missing/empty log yields an empty map.
pub fn latest_task_transition_targets(project: &str) -> Result<HashMap<String, Column>> {
    let read = read_event_log_from(event_log_current_base()?)?;
    let text = String::from_utf8_lossy(&read.bytes);
    let mut out = HashMap::new();
    for line in text.lines() {
        let env = EventEnvelope::from_log_line(line);
        if env.kind != EventKind::Task || env.project.as_deref() != Some(project) {
            continue;
        }
        let (Some(task), Some(to)) = (event_field(line, "task"), transition_target(line)) else {
            continue;
        };
        // Later lines overwrite earlier ones, so the final insert per task is its
        // most recent transition.
        out.insert(task.to_string(), Column::from_status_id(to));
    }
    Ok(out)
}

/// Whether `line` (a whole `events.log` line, timestamp included) is one the
/// awareness system (v2, `orchestrator.awareness: awareness`) answers with a
/// board digest for `project`: a task status transition (`<from> -> <to>`), a
/// reminder that came due, a finished or overdue job, or an overdue task. Any other line
/// (a heartbeat, a workspace state change, a `task edit`, another project's
/// line) is not. Nor is a machine going offline or coming back: a digest is a
/// notification of its own, and most of those lines wake nobody
/// ([`machine_event_wakes`]).
pub fn is_awareness_digest_trigger(line: &str, project: &str) -> bool {
    let env = EventEnvelope::from_log_line(line);
    if env.project.as_deref() != Some(project) {
        return false;
    }
    match env.kind {
        EventKind::Reminder | EventKind::JobDone | EventKind::JobOverdue | EventKind::TaskOverdue => {
            true
        }
        EventKind::Task => transition_target(line).is_some(),
        _ => false,
    }
}

/// Pull the `to` status id out of a task-transition line's `<from> -> <to>`
/// segment (the wire shape [`task_event_body`] emits). `None` for a task line
/// that carries no transition arrow (e.g. a `task edit`). The `to` token is the
/// column's wire spelling; the caller normalizes it via [`Column::from_status_id`].
fn transition_target(body: &str) -> Option<&str> {
    body.split(" -> ").nth(1)?.split_whitespace().next()
}

/// Deadline/cancel-aware sibling of [`read_event_log_from`] for the consuming
/// feed. Reports a lock timeout and an expired cursor as [`FeedRead`] variants
/// rather than blocking or failing closed, so the drain can meet its deadline,
/// react to SIGTERM, and self-heal a poison cursor. Acquires (and releases) the
/// hub-global lock itself; the caller must not already hold it.
pub fn read_event_log_from_deadline(
    cursor: u64,
    deadline: Option<Instant>,
    cancelled: &dyn Fn() -> bool,
) -> Result<FeedRead> {
    let path = events_log_path()?;
    let Some(_lock) = acquire_file_lock_deadline(&event_log_lock_path(&path), deadline, cancelled)?
    else {
        return Ok(FeedRead::LockUnavailable);
    };
    read_event_log_locked(cursor)
}

/// Shared read body for [`read_event_log_from`] and
/// [`read_event_log_from_deadline`]. The caller must already hold the
/// hub-global `events.log.lock`.
fn read_event_log_locked(cursor: u64) -> Result<FeedRead> {
    let path = events_log_path()?;
    let index = load_event_log_index(&path)?;
    let current_len = match fs::metadata(&path) {
        Ok(metadata) => metadata.len(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => 0,
        Err(e) => return Err(shelbi_core::Error::Io(e)),
    };
    let head = index.current_base.saturating_add(current_len);
    let earliest = index.earliest();
    if cursor < earliest {
        return Ok(FeedRead::CursorExpired {
            earliest,
            current_base: index.current_base,
            head,
        });
    }
    if cursor > head {
        return Err(shelbi_core::Error::Other(format!(
            "event cursor {cursor} is ahead of event-log head {head}"
        )));
    }

    let mut bytes = Vec::with_capacity((head - cursor) as usize);
    if cursor < index.current_base {
        let previous_base = index.previous_base.ok_or_else(|| {
            shelbi_core::Error::Other("event cursor requires an unavailable generation".into())
        })?;
        let rotated = path.with_extension("log.1");
        let expected_previous_len = index
            .current_base
            .checked_sub(previous_base)
            .ok_or_else(|| shelbi_core::Error::Other("invalid event-log generation bases".into()))?;
        let retained_len = fs::metadata(&rotated)
            .map_err(|e| shelbi_core::Error::Io(crate::annotate_io_error(&rotated, e)))?
            .len();
        if retained_len != expected_previous_len {
            return Err(shelbi_core::Error::Other(format!(
                "retained event-log generation length {retained_len} does not match indexed length {expected_previous_len}"
            )));
        }
        append_exact_log_range(
            &rotated,
            cursor - previous_base,
            index.current_base - cursor,
            &mut bytes,
        )?;
        let retained_len_after = fs::metadata(&rotated)
            .map_err(|e| shelbi_core::Error::Io(crate::annotate_io_error(&rotated, e)))?
            .len();
        if retained_len_after != expected_previous_len {
            return Err(shelbi_core::Error::Other(format!(
                "retained event-log generation changed while reading: expected {expected_previous_len} bytes, found {retained_len_after}"
            )));
        }
    }
    let current_offset = cursor.saturating_sub(index.current_base);
    let current_read_len = current_len.checked_sub(current_offset).ok_or_else(|| {
        shelbi_core::Error::Other("event cursor is outside the current generation".into())
    })?;
    append_exact_log_range(&path, current_offset, current_read_len, &mut bytes)?;
    Ok(FeedRead::Read(EventLogRead {
        start: cursor,
        head,
        bytes,
    }))
}

// ---------------------------------------------------------------------------
// Generation-aware readers
//
// Every reader that isn't a consumer cursor goes through these: they take the
// index snapshot and read under `events.log.lock`, so a rotation can't slip
// between the two and hide the generation that just moved to `.1`. They differ
// from `read_event_log_from` only in how they treat the edges of the retained
// range: a best-effort view degrades to what is readable instead of failing
// closed, because nothing is lost by showing a shorter history.

/// Bytes a "recent history" read spans: one full generation, so the view doesn't
/// fall off a cliff right after a rotation, without paying for all of `.1`.
const EVENT_LOG_RECENT_BYTES: u64 = EVENTS_LOG_MAX_BYTES;

/// First window [`read_event_log_last_lines`] tries before widening.
const EVENT_LOG_LINES_WINDOW: u64 = 64 * 1024;

/// Take `events.log.lock` for a read. `None` when this process may not touch the
/// lock file (a sandboxed worker, the same case [`write_task_event_line`] routes
/// through the hub socket): it may still read the log, as it always could, and a
/// rotation racing that read costs it a generation, not a torn line.
fn lock_event_log_for_read(path: &Path) -> Result<Option<crate::FileLockGuard>> {
    match acquire_file_lock(&event_log_lock_path(path)) {
        Ok(guard) => Ok(Some(guard)),
        Err(error) if is_permission_denied(&error) => Ok(None),
        Err(error) => Err(error),
    }
}

/// The logical range these readers can serve, `(earliest, head)`. A `.1` that is
/// missing or the wrong length (removed by hand, say) narrows the range to the
/// current file rather than failing every view of the log. The caller holds the
/// lock.
fn readable_event_log_range(path: &Path) -> Result<(u64, u64)> {
    let index = load_event_log_index(path)?;
    let current_len = match fs::metadata(path) {
        Ok(metadata) => metadata.len(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => 0,
        Err(e) => return Err(shelbi_core::Error::Io(e)),
    };
    let retained_ok = index.previous_base.is_some_and(|previous_base| {
        fs::metadata(path.with_extension("log.1"))
            .is_ok_and(|m| Some(m.len()) == index.current_base.checked_sub(previous_base))
    });
    let earliest = if retained_ok {
        index.earliest()
    } else {
        index.current_base
    };
    Ok((earliest, index.current_base.saturating_add(current_len)))
}

/// Read `start..head` under the lock the caller holds. `start` is already inside
/// the range [`readable_event_log_range`] returned.
fn read_event_log_range_locked(start: u64) -> Result<EventLogRead> {
    match read_event_log_locked(start)? {
        FeedRead::Read(read) => Ok(read),
        FeedRead::CursorExpired { earliest, .. } => Err(shelbi_core::Error::Other(format!(
            "event-log offset {start} predates earliest retained offset {earliest}"
        ))),
        FeedRead::LockUnavailable => unreachable!("the locked read never takes the lock"),
    }
}

/// The last `max_bytes` of the log, whole lines only, and whether that reached
/// the oldest readable byte.
fn read_event_log_tail_reached(max_bytes: u64) -> Result<(EventLogRead, bool)> {
    let path = events_log_path()?;
    let _lock = lock_event_log_for_read(&path)?;
    let (earliest, head) = readable_event_log_range(&path)?;
    let wanted = head.saturating_sub(max_bytes);
    if wanted <= earliest {
        return Ok((read_event_log_range_locked(earliest)?, true));
    }
    // Start one byte early: if that byte ends the previous line, the window
    // already starts on a line and dropping through it keeps the first line.
    let mut read = read_event_log_range_locked(wanted - 1)?;
    let skip = read
        .bytes
        .iter()
        .position(|byte| *byte == b'\n')
        .map_or(read.bytes.len(), |newline| newline + 1);
    read.bytes.drain(..skip);
    read.start += skip as u64;
    Ok((read, false))
}

/// The last `max_bytes` of the log across `.1` and the current file, starting on
/// a line boundary. A missing log reads as empty.
pub fn read_event_log_tail(max_bytes: u64) -> Result<EventLogRead> {
    Ok(read_event_log_tail_reached(max_bytes)?.0)
}

/// One generation's worth of recent history (see [`EVENT_LOG_RECENT_BYTES`]).
pub fn read_event_log_recent() -> Result<EventLogRead> {
    read_event_log_tail(EVENT_LOG_RECENT_BYTES)
}

/// Everything retained, `.1` then the current file.
pub fn read_event_log_retained() -> Result<EventLogRead> {
    read_event_log_tail(u64::MAX)
}

/// Bytes from logical `offset` to the head, for a reader tailing the log across
/// rotations. Never fails on the offset itself: one that has expired, or that is
/// past the head because the log was replaced, restarts at the oldest readable
/// byte. `start` says which happened: greater than `offset` means history was
/// skipped, less means the log was replaced underneath the reader.
pub fn read_event_log_since(offset: u64) -> Result<EventLogRead> {
    let path = events_log_path()?;
    let _lock = lock_event_log_for_read(&path)?;
    let (earliest, head) = readable_event_log_range(&path)?;
    let start = if (earliest..=head).contains(&offset) {
        offset
    } else {
        earliest
    };
    read_event_log_range_locked(start)
}

/// The newest `n` non-blank lines, joined with newlines, and whether older lines
/// exist. Widens its window until it holds more than `n` lines or reaches the
/// oldest readable byte, so a short read never crosses a generation by accident.
pub fn read_event_log_last_lines(n: usize) -> Result<(String, bool)> {
    let mut window = EVENT_LOG_LINES_WINDOW;
    loop {
        let (read, reached_start) = read_event_log_tail_reached(window)?;
        let text = read.text();
        let mut lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
        if lines.len() > n || reached_start {
            let has_older = lines.len() > n;
            lines.drain(..lines.len().saturating_sub(n));
            return Ok((lines.join("\n"), has_older));
        }
        window = window.saturating_mul(2);
    }
}

pub fn event_cursor_path(project: &str) -> Result<PathBuf> {
    Ok(project_dir(project)?.join("event-cursor"))
}

/// Per-project lock guarding just this project's `event-cursor` file. Distinct
/// from the hub-global `events.log.lock` so a consuming follower's cursor
/// read/write never contends with unrelated projects or event writers — the
/// contention that let a slow hub-global lock starve a follower past its
/// deadline. Cursor writes are atomic (rename), and rotation reads the cursor
/// files through the same atomic snapshots, so moving them off the shared lock
/// stays safe: rotation still sees a committed, monotonic cursor value.
fn event_cursor_lock_path(project: &str) -> Result<PathBuf> {
    Ok(project_dir(project)?.join("event-cursor.lock"))
}

/// Per-project durable high-water mark: the highest logical cursor this project
/// has ever acked. Sibling of `event-cursor` in the project config dir.
///
/// Where `event-cursor` is the *applied* position — which a consumer's ack
/// advances and which, in the incident this guards against, a stale index or a
/// botched missing-cursor reinit rewound to an old rotated offset — this mark
/// only ever moves forward. It is the durable record of "we have already
/// delivered and acked through here", so a cursor found behind it is proof of a
/// rewind and is corrected rather than trusted. See [`reconcile_cursor_with_hwm`].
fn event_cursor_hwm_path(project: &str) -> Result<PathBuf> {
    Ok(project_dir(project)?.join("event-cursor.hwm"))
}

/// Read a project's acked high-water mark, or `None` when absent or garbled.
/// A missing/garbled mark reads as "no mark on record" rather than an error:
/// the worst case is that a single rewind slips through to the ordinary
/// retained-window guards, never a wedged reader.
fn read_event_cursor_hwm(project: &str) -> Result<Option<u64>> {
    let path = event_cursor_hwm_path(project)?;
    match fs::read_to_string(&path) {
        Ok(text) => Ok(text.trim().parse().ok()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(shelbi_core::Error::Io(e)),
    }
}

/// Advance a project's acked high-water mark to `cursor` when it is higher.
/// Monotonic by construction: a lower value never rewrites a higher one, so the
/// mark stays the durable ceiling the applied cursor is reconciled against on
/// the next read. The caller holds the per-project cursor lock (so the mark and
/// the cursor advance together under one ack). The atomic rename keeps a reader
/// from ever observing a half-written mark.
fn bump_event_cursor_hwm(project: &str, cursor: u64) -> Result<()> {
    if read_event_cursor_hwm(project)?.unwrap_or(0) < cursor {
        atomic_write(
            &event_cursor_hwm_path(project)?,
            cursor.to_string().as_bytes(),
        )?;
    }
    Ok(())
}

/// Outcome of reconciling a project's stored `event-cursor` against its durable
/// acked high-water mark.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CursorResolution {
    /// The stored cursor is at or ahead of the mark (the healthy case): use it.
    Trusted(u64),
    /// The stored cursor is *behind* the mark — proof it was rewound (a stale
    /// index remap, a botched reinit, a clobbered cursor file). Resume from the
    /// mark instead, never from the rewound value.
    Rewound { stored: u64, hwm: u64 },
}

/// Reconcile a stored cursor against the acked high-water mark. Pure, so the
/// rewind policy is unit-testable without touching disk. A stored cursor equal
/// to or ahead of the mark is trusted; only a strictly lower one is a rewind.
fn reconcile_cursor_with_hwm(stored: u64, hwm: Option<u64>) -> CursorResolution {
    match hwm {
        Some(hwm) if stored < hwm => CursorResolution::Rewound { stored, hwm },
        _ => CursorResolution::Trusted(stored),
    }
}

/// Reconcile a just-read (or just-initialized) cursor against the durable acked
/// high-water mark, healing a detected rewind. On a rewind, log one line naming
/// both values and durably repair the cursor file forward to the mark, so the
/// reader resumes from the high-water mark and a later read finds the cursor
/// already healed — the discrepancy is logged once per rewind, not every tick.
/// The caller holds the per-project cursor lock; `path` is the project's
/// `event-cursor` path, threaded in to avoid re-deriving it.
fn resolve_and_repair_cursor(project: &str, path: &Path, stored: u64) -> Result<u64> {
    match reconcile_cursor_with_hwm(stored, read_event_cursor_hwm(project)?) {
        CursorResolution::Trusted(cursor) => Ok(cursor),
        CursorResolution::Rewound { stored, hwm } => {
            tracing::warn!(
                project,
                rewound_cursor = stored,
                acked_high_water_mark = hwm,
                "event cursor is behind the acked high-water mark; resuming from the high-water mark"
            );
            atomic_write(path, hwm.to_string().as_bytes())?;
            Ok(hwm)
        }
    }
}

/// True once the logical event-log index has been established on disk. While it
/// is absent a cursor read must still trigger the one-time legacy-cursor
/// migration (a side effect of loading the index); once it exists that load is a
/// no-op, so the cursor read can stay on its own uncontended lock.
fn event_log_index_established(log_path: &Path) -> Result<bool> {
    event_log_index_path(log_path)
        .try_exists()
        .map_err(shelbi_core::Error::Io)
}

/// Read a project's applied cursor, registering a missing cursor at the start
/// of the current generation before any later rotation can discard it.
///
/// The cursor file is guarded by the per-project [`event_cursor_lock_path`], not
/// the hub-global `events.log.lock`: the common path (an existing cursor, index
/// already established) reads under that low-contention lock alone. The shared
/// log lock is taken only in the two cases that need the index — establishing it
/// (which runs the one-time legacy-cursor migration that can rewrite this cursor
/// file) and initializing a missing cursor from the current generation base — as
/// an inner lock (cursor lock → log lock, a one-way order no other path inverts).
pub fn read_or_initialize_event_cursor(project: &str) -> Result<u64> {
    let path = event_cursor_path(project)?;
    let log_path = events_log_path()?;
    let _cursor_lock = acquire_file_lock(&event_cursor_lock_path(project)?)?;
    if !event_log_index_established(&log_path)? {
        // Pre-establishment: load the index under the shared lock so the legacy
        // migration runs (and may rewrite this cursor file) before we read it.
        let _log_lock = acquire_file_lock(&event_log_lock_path(&log_path))?;
        load_event_log_index(&log_path)?;
    }
    match fs::read_to_string(&path) {
        Ok(text) => {
            let stored = text.trim().parse().map_err(|_| {
                shelbi_core::Error::Other(format!("invalid event cursor in {}", path.display()))
            })?;
            let cursor = resolve_and_repair_cursor(project, &path, stored)?;
            fast_forward_expired_cursor(project, &path, &log_path, cursor)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let _log_lock = acquire_file_lock(&event_log_lock_path(&log_path))?;
            let index = load_event_log_index(&log_path)?;
            // A missing cursor initializes at the current generation base — but
            // if the acked high-water mark is ahead of it (the incident's
            // missing-cursor reinit against a stale index), resume from the mark.
            let cursor = resolve_and_repair_cursor(project, &path, index.current_base)?;
            atomic_write(&path, cursor.to_string().as_bytes())?;
            Ok(cursor)
        }
        Err(e) => Err(shelbi_core::Error::Io(e)),
    }
}

/// Move a cursor rotation has left behind up to the earliest retained byte. An
/// idle project's cursor is allowed to expire, so its next drain must resume
/// rather than fail closed forever; the rotation that lost the bytes already
/// logged it. The feed's own reader reports this as [`FeedRead::CursorExpired`]
/// and resynchronizes with a notice, so only this blocking path needs it.
///
/// The peek at the index needs no log lock (the file is replaced atomically and
/// the common answer is "still retained"), which keeps a cursor read on its own
/// uncontended lock. The caller holds the per-project cursor lock.
fn fast_forward_expired_cursor(
    project: &str,
    path: &Path,
    log_path: &Path,
    cursor: u64,
) -> Result<u64> {
    let peeked = fs::read_to_string(event_log_index_path(log_path))
        .ok()
        .and_then(|text| serde_json::from_str::<EventLogIndex>(&text).ok());
    if peeked.is_none_or(|index| cursor >= index.earliest()) {
        return Ok(cursor);
    }
    let _log_lock = acquire_file_lock(&event_log_lock_path(log_path))?;
    let earliest = load_event_log_index(log_path)?.earliest();
    if cursor >= earliest {
        return Ok(cursor);
    }
    tracing::warn!(
        project,
        expired_cursor = cursor,
        earliest,
        "event cursor predates the retained log; resuming from the earliest retained byte"
    );
    atomic_write(path, earliest.to_string().as_bytes())?;
    bump_event_cursor_hwm(project, earliest)?;
    Ok(earliest)
}

/// Deadline/cancel-aware sibling of [`read_or_initialize_event_cursor`] for the
/// consuming feed. Returns `Ok(None)` if a lock could not be taken before the
/// deadline / cancel fired, so a blocked feed still honors its `--max-lifetime`
/// and SIGTERM. In practice the cursor lock is uncontended and the fast path
/// returns immediately; the deadline only bites on the one-time init that
/// reaches for the shared log lock.
pub fn read_or_initialize_event_cursor_deadline(
    project: &str,
    deadline: Option<Instant>,
    cancelled: &dyn Fn() -> bool,
) -> Result<Option<u64>> {
    let path = event_cursor_path(project)?;
    let log_path = events_log_path()?;
    let Some(_cursor_lock) =
        acquire_file_lock_deadline(&event_cursor_lock_path(project)?, deadline, cancelled)?
    else {
        return Ok(None);
    };
    if !event_log_index_established(&log_path)? {
        let Some(_log_lock) =
            acquire_file_lock_deadline(&event_log_lock_path(&log_path), deadline, cancelled)?
        else {
            return Ok(None);
        };
        load_event_log_index(&log_path)?;
    }
    match fs::read_to_string(&path) {
        Ok(text) => {
            let stored = text.trim().parse().map_err(|_| {
                shelbi_core::Error::Other(format!("invalid event cursor in {}", path.display()))
            })?;
            resolve_and_repair_cursor(project, &path, stored).map(Some)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let Some(_log_lock) =
                acquire_file_lock_deadline(&event_log_lock_path(&log_path), deadline, cancelled)?
            else {
                return Ok(None);
            };
            let index = load_event_log_index(&log_path)?;
            // A missing cursor initializes at the current generation base — but
            // if the acked high-water mark is ahead of it (the incident's
            // missing-cursor reinit against a stale index), resume from the mark.
            let cursor = resolve_and_repair_cursor(project, &path, index.current_base)?;
            atomic_write(&path, cursor.to_string().as_bytes())?;
            Ok(Some(cursor))
        }
        Err(e) => Err(shelbi_core::Error::Io(e)),
    }
}

pub fn write_event_cursor(project: &str, cursor: u64) -> Result<()> {
    let path = event_cursor_path(project)?;
    // Guarded by the per-project cursor lock (not the hub-global lock) so a
    // consumer's ack never contends with unrelated projects or event writers.
    let _cursor_lock = acquire_file_lock(&event_cursor_lock_path(project)?)?;
    // Deliberately do not load or create the global index here. Upgrade
    // migration must be able to observe a legacy cursor while the index is
    // still absent; the next read initializes it.
    //
    // `atomic_write` writes to a per-process temp file (`create` truncates) and
    // `rename`s it over `path`, so a reader never observes a half-written or
    // *concatenated* cursor even under concurrent writers — the whole point of
    // the sibling `write_event_cursor_atomicity_never_concatenates` regression
    // test. The prior garbled `<old><new>` cursor value that motivated it could
    // only have come from a non-atomic writer that has since been retired.
    atomic_write(&path, cursor.to_string().as_bytes())?;
    // Advance the durable acked high-water mark alongside the applied cursor,
    // under the same lock. Every legitimate cursor write comes from an ack (or a
    // forward-only drain fast-forward), so the mark tracks the furthest position
    // ever delivered — the ceiling the next read reconciles a rewound cursor up
    // to. Monotonic: a lower `cursor` leaves a higher mark untouched.
    bump_event_cursor_hwm(project, cursor)
}

/// What [`advance_event_cursor`] did with the applied cursor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CursorAdvance {
    /// The cursor moved forward from `from` to `to`.
    Advanced { from: u64, to: u64 },
    /// The cursor was already at or past the target (a duplicate ack, or a
    /// drain that read further): nothing changed.
    AlreadyPast { cursor: u64 },
    /// The range starts beyond the cursor, so moving would skip events nobody
    /// has seen: nothing changed.
    Gap { cursor: u64 },
}

/// Move `project`'s applied cursor forward to `through`, but only when the
/// range `[from, through)` starts at or before it: a forward-only
/// compare-and-set under the cursor lock, so a concurrent drain that already
/// read further is never rewound and an ack never jumps over unseen events.
///
/// The Codex bridge uses it to acknowledge a batch once the turn that carried
/// it completed, the runner-switch handover to move past the batches it folded
/// into the handoff, and `events ack --through` for manual recovery.
pub fn advance_event_cursor(project: &str, from: u64, through: u64) -> Result<CursorAdvance> {
    // Initializes or repairs the cursor first (takes and drops the lock itself).
    let initial = read_or_initialize_event_cursor(project)?;
    let path = event_cursor_path(project)?;
    let _cursor_lock = acquire_file_lock(&event_cursor_lock_path(project)?)?;
    let current = fs::read_to_string(&path)
        .ok()
        .and_then(|text| text.trim().parse::<u64>().ok())
        .unwrap_or(initial);
    if current >= through {
        return Ok(CursorAdvance::AlreadyPast { cursor: current });
    }
    if from > current {
        return Ok(CursorAdvance::Gap { cursor: current });
    }
    atomic_write(&path, through.to_string().as_bytes())?;
    bump_event_cursor_hwm(project, through)?;
    Ok(CursorAdvance::Advanced {
        from: current,
        to: through,
    })
}

// ---------------------------------------------------------------------------
// Single-consumer event follower registry
//
// The durable claim/ack feed (`shelbi orchestrator events next --follow`) is a
// *consuming* reader of the delivery queue. Two of them running for one project
// race: each independently claims batches, so N live followers make any single
// one miss ~(N-1)/N of batches until the visibility timeout redelivers them —
// which is exactly how a follower leaked by a prior orchestrator restart
// silently starved the live self-drain and made it miss a Zen toggle. The
// passive `shelbi events tail --follow` accelerator does not consume and so is
// never registered here; only the consuming feed is.
//
// The registry enforces *one consuming follower per project* on a
// last-writer-wins basis: a starting follower records its PID and asks any
// prior live owner to stop, and every follower re-checks the recorded owner
// each tick so a superseded one exits itself. Between the two, a leaked or
// duplicate follower can neither linger nor starve the primary.

/// Path to a project's single-consumer follower registry: the PID of the
/// process currently running `shelbi orchestrator events next --follow`. A
/// sibling of `event-cursor` in the project config dir, runner-agnostic and
/// never under `.claude/`.
pub fn event_follower_path(project: &str) -> Result<PathBuf> {
    Ok(project_dir(project)?.join("event-follower"))
}

fn event_follower_lock_path(project: &str) -> Result<PathBuf> {
    Ok(project_dir(project)?.join("event-follower.lock"))
}

/// Is `pid` a live process we could signal? `kill(pid, 0)` on Unix: rc 0 or
/// `EPERM` (alive but not ours) both mean live; `ESRCH` means gone.
fn process_is_alive(pid: u32) -> bool {
    shelbi_core::platform::pid_alive(pid)
}

/// Ask a prior follower to stop. SIGTERM, not SIGKILL: the feed installs a
/// handler that turns it into a clean, message-bearing exit and releases its
/// claim. A missed signal is still covered — the prior follower self-exits when
/// its next [`event_follower_owner`] check no longer names it. (On Windows the
/// "signal" terminates it outright, which is why [`claim_event_follower`] only
/// sends it once [`is_recorded_follower`] has matched the start time.)
fn signal_terminate(pid: u32) {
    let _ = shelbi_core::platform::send_signal(pid, shelbi_core::platform::signal::SIGTERM);
}

fn read_follower_pid(path: &Path) -> Result<Option<u32>> {
    Ok(read_follower_record(path)?.map(|(pid, _)| pid))
}

/// The registry's pid (first line) and, when present, the follower's start
/// time (second line, written on Windows only; see [`follower_record`]).
fn read_follower_record(path: &Path) -> Result<Option<(u32, Option<u64>)>> {
    match fs::read_to_string(path) {
        // A garbled/empty registry reads as "no owner" rather than an error:
        // the worst case is one redundant claim, never a wedged follower.
        Ok(text) => {
            let mut lines = text.lines().map(str::trim);
            let pid = lines.next().and_then(|l| l.parse().ok());
            let start = lines.next().and_then(|l| l.parse().ok());
            Ok(pid.map(|p| (p, start)))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(shelbi_core::Error::Io(e)),
    }
}

/// The registry body naming this process. On Windows it carries the start time
/// too, because there the takeover "signal" is `TerminateProcess`: a recorded
/// pid that a dead follower left behind may since belong to anything, and
/// killing it on liveness alone could take out an unrelated process. Unix
/// writes the bare pid as before; SIGTERM to a recycled pid is the same risk
/// the rest of Unix Shelbi already accepts for its pid files.
fn follower_record(pid: u32) -> String {
    match shelbi_core::platform::process_start_time(pid) {
        Some(start) => format!("{pid}\n{start}"),
        None => pid.to_string(),
    }
}

/// Whether the live `pid` is the follower that wrote the registry. Unix keeps
/// its liveness-only check. Windows requires the recorded start time to match;
/// a record without one is unverifiable and is left to exit on its own, which
/// it does at its next [`event_follower_owner`] check.
#[cfg(unix)]
fn is_recorded_follower(_pid: u32, _start: Option<u64>) -> bool {
    true
}

#[cfg(not(unix))]
fn is_recorded_follower(pid: u32, start: Option<u64>) -> bool {
    start.is_some() && shelbi_core::platform::process_start_time(pid) == start
}

/// Claim single-consumer ownership of a project's event follower for the
/// current process, tearing down any prior live owner.
///
/// Serializes the read-signal-write under the follower lock so two
/// simultaneously-starting followers can't both believe they won. Returns the
/// claimed PID (this process's) to hand to [`release_event_follower`] at exit.
///
/// Last-writer-wins: whoever claims most recently owns the feed, and every
/// follower polls [`event_follower_owner`] so the losers exit themselves. That
/// is what makes an orchestrator restart leave zero prior consuming followers
/// and what stops a leaked follower from co-consuming with the live drain.
pub fn claim_event_follower(project: &str) -> Result<u32> {
    let self_pid = std::process::id();
    let path = event_follower_path(project)?;
    let _lock = acquire_file_lock(&event_follower_lock_path(project)?)?;
    if let Some((prior, start)) = read_follower_record(&path)? {
        if prior != self_pid && process_is_alive(prior) && is_recorded_follower(prior, start) {
            signal_terminate(prior);
        }
    }
    atomic_write(&path, follower_record(self_pid).as_bytes())?;
    Ok(self_pid)
}

/// The PID currently recorded as the project's event follower, or `None` when
/// none is registered (or the registry is absent/empty/garbled). Read without
/// the lock: a follower calls this every tick to notice it was superseded, and
/// a momentarily-stale read only costs one extra tick before it exits.
pub fn event_follower_owner(project: &str) -> Result<Option<u32>> {
    read_follower_pid(&event_follower_path(project)?)
}

/// [`event_follower_owner`], but only when that process is still alive. A
/// follower that yielded its claim to another consumer polls this to learn
/// when the slot is free again (a dead owner's stale PID counts as free).
pub fn live_event_follower(project: &str) -> Result<Option<u32>> {
    Ok(event_follower_owner(project)?.filter(|pid| process_is_alive(*pid)))
}

/// Release ownership iff the registry still names `pid`. A follower that was
/// superseded (the file now names a newer owner) leaves it untouched so it
/// never clobbers its successor's claim; a follower that still owns it clears
/// the file so no stale PID lingers to be needlessly signalled next time.
pub fn release_event_follower(project: &str, pid: u32) -> Result<()> {
    let path = event_follower_path(project)?;
    let _lock = acquire_file_lock(&event_follower_lock_path(project)?)?;
    if read_follower_pid(&path)? == Some(pid) {
        match fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(shelbi_core::Error::Io(e)),
        }
    } else {
        Ok(())
    }
}

/// Held while one awareness (v2) consumer delivers a batch: it reads the
/// cursor, renders the pending events, hands them to the runner, and acks them
/// before releasing. The plugin monitor's `events stream` and its prompt/stop
/// hooks all deliver from the same queue, so serializing the
/// read-deliver-ack sequence is what keeps an event from reaching the
/// orchestrator twice (once as a notification, once as hook context).
#[must_use = "the lock is released as soon as the guard is dropped"]
pub struct EventDeliveryLock {
    _guard: crate::FileLockGuard,
}

/// Take the project's delivery lock ([`EventDeliveryLock`]), giving up at
/// `deadline` or when `cancelled` fires (`Ok(None)`), so a hook that must
/// answer within its timeout never parks behind a slow stream write.
pub fn acquire_event_delivery_lock(
    project: &str,
    deadline: Option<Instant>,
    cancelled: &dyn Fn() -> bool,
) -> Result<Option<EventDeliveryLock>> {
    let path = project_dir(project)?.join("event-delivery.lock");
    Ok(crate::acquire_file_lock_deadline(&path, deadline, cancelled)?
        .map(|guard| EventDeliveryLock { _guard: guard }))
}

/// Stable delivery id for a drained event range: `shelbi-event/<project>/<from>-<through>`.
///
/// The Codex native bridge's durable event queue (`codex-event-queue.json`,
/// owned by `shelbi_orchestrator::wake`) keys each batch on this id so a
/// resumed turn de-duplicates a batch it already handed to the runner. It is a
/// pure function of the project scope and the logical cursor range, so the same
/// range always derives the same id across restarts. Lives here, with the
/// cursor primitives the range comes from, rather than in the bridge, so any
/// future consumer of the stream derives batch ids identically.
pub fn delivery_id(project: &str, from: u64, through: u64) -> String {
    format!("shelbi-event/{project}/{from}-{through}")
}

/// Append `<rfc3339> project=<project> workspace=<name> <prev> -> <new>` to
/// `~/.shelbi/events.log`. `prev` is `None` on the first observation.
///
/// The leading `project=<name>` scope is load-bearing: `events.log` is
/// hub-global (every project's orchestrator tails the same file), and
/// workspace names are only unique *within* a project — two projects can
/// each own an `alpha`. Without the scope a transition (or pane death) in one
/// project's `alpha` is indistinguishable from the other's, so every
/// orchestrator would react to it. With the scope each orchestrator filters
/// to `project=<its-own-name>` — matching the heartbeat / zen / crash-recovery
/// convention already on the wire.
pub fn append_workspace_event(
    project: &str,
    workspace: &str,
    prev: Option<WorkspaceState>,
    new: WorkspaceState,
) -> Result<()> {
    let ts = Utc::now().to_rfc3339();
    let project = sanitize_field(project);
    let workspace = sanitize_field(workspace);
    let prev_str = prev.map(|s| s.as_str()).unwrap_or("none");
    append_event_line(&format!(
        "{ts} project={project} workspace={workspace} {prev_str} -> {new}"
    ))?;
    // Push a change notification to any subscribed client so a UI can refresh
    // the affected workspace row without polling (Phase 3 pushed notifications,
    // `rt-daemon-poller`). A no-op when nobody is subscribed. `append_workspace_
    // event` is called exactly on a real pane-title state transition, so this
    // fires once per workspace change and no more.
    crate::publish_change(crate::ChangeNotification::Workspace { project, workspace });
    Ok(())
}

/// Append a blocking-dialog transition line to `~/.shelbi/events.log`:
///
/// - blocked: `<rfc3339> project=<project> workspace=<name> working -> blocked reason=dialog:<kind>`
/// - cleared: `<rfc3339> project=<project> workspace=<name> blocked -> working reason=dialog:<kind>:cleared`
///
/// Emitted by the hub poller when its `tmux capture-pane` sample starts (or
/// stops) matching a configured blocking-dialog signature — a workspace
/// frozen on a usage-limit/trust/permission modal whose pane title still
/// reads `shelbi:working`. Distinct from [`append_workspace_event`] (which
/// records pane-title state transitions and takes no reason) so the two
/// don't fight over `status.yaml`: a dialog line is an advisory heads-up,
/// deduped in the poller so it fires once per incident with a matching
/// recovery line when the modal clears.
///
/// Carries the same leading `project=<name>` scope as [`append_workspace_event`]
/// so a hub-global tail can tell two projects' same-named workspaces apart.
///
/// `kind` is the signature's short token (`usage-limit`, `trust`, …);
/// whitespace folds to underscores so the line stays a single parseable
/// record.
pub fn append_workspace_dialog_event(
    project: &str,
    workspace: &str,
    kind: &str,
    blocked: bool,
) -> Result<()> {
    let ts = Utc::now().to_rfc3339();
    let project = sanitize_field(project);
    let workspace = sanitize_field(workspace);
    let kind = sanitize_reason(kind);
    let line = if blocked {
        format!(
            "{ts} project={project} workspace={workspace} working -> blocked reason=dialog:{kind}"
        )
    } else {
        format!(
            "{ts} project={project} workspace={workspace} blocked -> working reason=dialog:{kind}:cleared"
        )
    };
    append_event_line(&line)
}

/// Append a usage-limit *pause* transition line to `~/.shelbi/events.log`:
///
/// ```text
/// <rfc3339> project=<project> workspace=<name> <prev> -> paused reason=usage-limit[ reset=<hint>]
/// ```
///
/// Emitted by the hub poller when its `tmux capture-pane` sample first matches
/// the runner's usage-limit signature — a worker whose runner stopped
/// mid-task on a usage/session limit while its pane title still reads
/// `shelbi:working`. Distinct from [`append_workspace_dialog_event`]: a
/// usage-limited slot isn't waiting on a human, so it becomes a first-class
/// [`WorkspaceState::Paused`] (⏸ badge) rather than a `blocked` advisory. The
/// *resume* edge rides the ordinary [`append_workspace_event`] transition
/// (`paused -> working`) once the pane's live marker reappears, so this helper
/// only carries the into-the-stall edge and its reason/reset detail.
///
/// `reset` is the optional reset-time hint scraped from the pane (folded to a
/// single token; omitted entirely when claude didn't show one). Carries the
/// same leading `project=<name>` scope as every other workspace event so a
/// hub-global tail can tell two projects' same-named workspaces apart.
pub fn append_workspace_pause_event(
    project: &str,
    workspace: &str,
    prev: Option<WorkspaceState>,
    reset: Option<&str>,
) -> Result<()> {
    let ts = Utc::now().to_rfc3339();
    let project = sanitize_field(project);
    let workspace = sanitize_field(workspace);
    // A usage-limited pane was, by definition, working — use that as the
    // sensible default when we've no prior observation on record yet.
    let prev_str = prev.map(|s| s.as_str()).unwrap_or("working");
    let mut line = format!(
        "{ts} project={project} workspace={workspace} {prev_str} -> paused reason=usage-limit"
    );
    if let Some(reset) = reset {
        let reset = sanitize_reason(reset);
        if !reset.is_empty() {
            line.push_str(&format!(" reset={reset}"));
        }
    }
    append_event_line(&line)?;
    // Entering Paused is a workspace transition like any other: a subscribed
    // client repaints the row now rather than on its next unrelated refresh.
    crate::publish_change(crate::ChangeNotification::Workspace { project, workspace });
    Ok(())
}

/// Append a runner-reported *pause* transition line to `~/.shelbi/events.log`:
///
/// ```text
/// <rfc3339> project=<project> workspace=<name> <prev> -> paused reason=<reason>[ until=<rfc3339>]
/// ```
///
/// The counterpart of [`append_workspace_pause_event`] for a runner that
/// reports its own state over the hub's `runner-state` verb (OpenCode's
/// plugin): the reason is the runner's (`provider.free-limit`,
/// `provider.rate-limit`, ...) rather than Claude's on-screen usage limit,
/// and `until` is a scheduled retry when the runner has one. Emitted only on
/// the edge into Paused; the way out is an ordinary transition line.
pub fn append_runner_pause_event(
    project: &str,
    workspace: &str,
    prev: Option<WorkspaceState>,
    reason: Option<&str>,
    until: Option<DateTime<Utc>>,
) -> Result<()> {
    let ts = Utc::now().to_rfc3339();
    let project = sanitize_field(project);
    let workspace = sanitize_field(workspace);
    let prev_str = prev.map(|s| s.as_str()).unwrap_or("working");
    let reason = reason.map(sanitize_reason).filter(|r| !r.is_empty());
    let mut line = format!(
        "{ts} project={project} workspace={workspace} {prev_str} -> paused reason={}",
        reason.as_deref().unwrap_or("runner")
    );
    if let Some(until) = until {
        line.push_str(&format!(" until={}", until.to_rfc3339()));
    }
    append_event_line(&line)?;
    crate::publish_change(crate::ChangeNotification::Workspace { project, workspace });
    Ok(())
}

/// Append `<rfc3339> message=<msg_id> task=<task-id> push=ok` to
/// `~/.shelbi/events.log`. Records a hub → workspace push on the file-based
/// message channel (see `shelbi message`) so the channel is auditable from
/// the same stream as workspace/task transitions. The leading timestamp
/// keeps every events.log line uniform and parseable by the activity feed
/// and `shelbi events tail`.
pub fn append_message_event(msg_id: &str, task_id: &str) -> Result<()> {
    let ts = Utc::now().to_rfc3339();
    let msg_id = sanitize_field(msg_id);
    let task_id = sanitize_field(task_id);
    append_event_line(&format!("{ts} message={msg_id} task={task_id} push=ok"))
}

/// Append `<rfc3339> message=<msg_id> task=<task-id> ack=<kind>` to
/// `~/.shelbi/events.log`. `kind` is the literal worker/timeout token that
/// the worker emitted (`worker`) or the daemon synthesized
/// (`timeout`) — see Phase 9 of `Plans/worker-orchestrator-communication.md`
/// §9 / §13. The shared `message=` prefix lets the activity feed correlate
/// pushes (`push=ok`) with their delivery state without re-reading the
/// pending map.
pub fn append_message_ack_event(msg_id: &str, task_id: &str, kind: &str) -> Result<()> {
    let ts = Utc::now().to_rfc3339();
    let msg_id = sanitize_field(msg_id);
    let task_id = sanitize_field(task_id);
    let kind = sanitize_reason(kind);
    append_event_line(&format!("{ts} message={msg_id} task={task_id} ack={kind}"))
}

/// Why a message was refused instead of queued. Written as the `reason=` token
/// of an `ack=undeliverable` line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UndeliverableReason {
    /// The task is `done`, so no session will ever read its log again.
    TaskDone,
    /// No worker session was alive for the task when the message was sent.
    NoSession,
}

impl UndeliverableReason {
    pub fn as_str(self) -> &'static str {
        match self {
            UndeliverableReason::TaskDone => "done",
            UndeliverableReason::NoSession => "no_session",
        }
    }
}

/// Append `<rfc3339> message=<msg_id> task=<task-id> ack=undeliverable
/// reason=<reason>` to `~/.shelbi/events.log`: `shelbi message` refused this
/// message and never wrote it to the task's log. There is no `push=ok` for it
/// and no ack timer, so this line is the message's whole record and
/// `shelbi message status` can report the refusal later.
pub fn append_message_undeliverable_event(
    msg_id: &str,
    task_id: &str,
    reason: UndeliverableReason,
) -> Result<()> {
    let ts = Utc::now().to_rfc3339();
    let msg_id = sanitize_field(msg_id);
    let task_id = sanitize_field(task_id);
    let reason = reason.as_str();
    append_event_line(&format!(
        "{ts} message={msg_id} task={task_id} ack=undeliverable reason={reason}"
    ))
}

/// Delivery state of a pushed message, reconstructed from the `message=`
/// lines in `events.log`. This is the durable, after-the-fact view the CLI
/// exposes to a caller (`shelbi message status`, `shelbi message --wait`) so
/// "the file was written" is never conflated with "the worker read it".
///
/// The states are derived, not stored: the events stream is the single source
/// of truth. `push=ok` (from [`append_message_event`]) means queued; the daemon
/// or the worker later append an `ack=<kind>` line (see
/// [`append_message_ack_event`]). Because the worker's ack is written
/// unconditionally when it finally arrives — even after the daemon already
/// synthesized an `ack=timeout` — a real `ack=worker` always wins over a
/// prior timeout, which is why [`MessageDelivery::Delivered`] takes precedence.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MessageDelivery {
    /// An `ack=worker` line exists: the worker drained the message into its
    /// context and confirmed it. The only state that means "actually read".
    Delivered,
    /// An `ack=timeout` line exists with no `ack=worker`: the daemon's ack
    /// window elapsed without a worker confirmation. Delivery is *unconfirmed*,
    /// not definitively failed — a late ack can still upgrade this to
    /// `Delivered` when the worker's turn ends.
    TimedOut,
    /// An `ack=undeliverable` line exists: the message was refused when it was
    /// sent and never reached the task's log, so no ack can follow.
    Undeliverable(UndeliverableReason),
    /// A `push=ok` line exists with no `ack=` line yet: durable on disk, no
    /// confirmation one way or the other.
    Queued,
    /// No `message=<msg_id>` line at all — the id was never pushed (or its
    /// record has aged out of the recent history this scan covers).
    Unknown,
}

/// Reconstruct a message's [`MessageDelivery`] by scanning recent `events.log`
/// history for its `message=<msg_id>` lines. Message delivery is checked
/// seconds-to-minutes after the push, so [`read_event_log_recent`] covers any
/// realistic wait window, including one a rotation lands in. A missing log is
/// [`MessageDelivery::Unknown`], never an error, so a status query on a fresh
/// install doesn't blow up.
pub fn message_delivery_status(msg_id: &str) -> Result<MessageDelivery> {
    let read = read_event_log_recent()?;
    let content = read.text();
    let mut queued = false;
    let mut worker = false;
    let mut timed_out = false;
    let mut undeliverable = None;
    for line in content.lines() {
        // Every message line is a flat space-separated `key=value` record; find
        // the one whose `message=` token matches this exact id, then read its
        // `push=`/`ack=` verdict off the same line.
        let mut is_this = false;
        let mut has_push = false;
        let mut ack: Option<&str> = None;
        let mut reason = UndeliverableReason::NoSession;
        for tok in line.split_whitespace() {
            if let Some(v) = tok.strip_prefix("message=") {
                is_this = v == msg_id;
            } else if tok == "push=ok" {
                has_push = true;
            } else if let Some(v) = tok.strip_prefix("ack=") {
                ack = Some(v);
            } else if tok == "reason=done" {
                reason = UndeliverableReason::TaskDone;
            }
        }
        if !is_this {
            continue;
        }
        if has_push {
            queued = true;
        }
        match ack {
            Some("worker") => worker = true,
            Some("timeout") => timed_out = true,
            Some("undeliverable") => undeliverable = Some(reason),
            _ => {}
        }
    }
    Ok(if worker {
        MessageDelivery::Delivered
    } else if let Some(reason) = undeliverable {
        MessageDelivery::Undeliverable(reason)
    } else if timed_out {
        MessageDelivery::TimedOut
    } else if queued {
        MessageDelivery::Queued
    } else {
        MessageDelivery::Unknown
    })
}

/// Append
/// `<rfc3339> question=<question-id> task=<task-id> [project=<p>] kind=clarification [file=<path>] text=<preview>`
/// to `~/.shelbi/events.log`. Emitted by the hub daemon when a worker sends
/// `{"verb":"request-clarification", ...}` over the hub socket — surfaces
/// the question to the orchestrator via the same events stream every other
/// transition rides on. The question text is folded (whitespace →
/// underscores) and truncated so the line stays single-record and bounded;
/// the full text is stored first by [`crate::questions::record_question`] and
/// `file=` names that file (omitted when the path holds whitespace, which
/// would tear the token; `shelbi question show <id>` finds it either way).
pub fn append_clarification_event(
    project: Option<&str>,
    question_id: &str,
    task_id: &str,
    text: &str,
    file: Option<&Path>,
) -> Result<()> {
    let ts = Utc::now().to_rfc3339();
    let question_id = sanitize_field(question_id);
    let task_id = sanitize_field(task_id);
    let project = project
        .map(|p| format!(" project={}", sanitize_field(p)))
        .unwrap_or_default();
    let file = file
        .map(|f| f.to_string_lossy().into_owned())
        .filter(|f| !f.chars().any(char::is_whitespace))
        .map(|f| format!(" file={f}"))
        .unwrap_or_default();
    let truncated = sanitize_reason(&truncate_with_ellipsis(text, CLARIFICATION_TEXT_BUDGET));
    append_event_line(&format!(
        "{ts} question={question_id} task={task_id}{project} kind=clarification{file} text={truncated}"
    ))
}

/// Maximum chars of the clarification question we copy into the event line.
/// Bounded so a verbose question doesn't blow the line past readable
/// terminals; the full text lives in the question file the line's `file=`
/// names. Picked at 120 — long enough to be informative in `events tail`,
/// short enough to stay on one screen-line in a typical 200-col terminal
/// after the timestamp + key/value prefixes.
const CLARIFICATION_TEXT_BUDGET: usize = 120;

/// Truncate `s` to at most `max` *chars* (not bytes — we never want to
/// split a UTF-8 codepoint), appending a single `…` marker when content
/// was elided so downstream readers see the truncation explicitly.
fn truncate_with_ellipsis(s: &str, max: usize) -> String {
    let mut out = String::with_capacity(s.len().min(max * 4) + 1);
    for (count, ch) in s.chars().enumerate() {
        if count >= max {
            out.push('…');
            return out;
        }
        out.push(ch);
    }
    out
}

/// Append a task transition line to `~/.shelbi/events.log` using the
/// workflow-aware line shape from `Plans/workflows.md` §10:
///
/// ```text
/// <rfc3339> project=<project> task=<id> workflow=<name> <from> -> <to> reason=<short> from_category=<cat> to_category=<cat>
/// ```
///
/// Shares the file with workspace events; the orchestrator distinguishes the
/// two by the `task=` vs `workspace=` prefix.
///
/// `workflow` is the name from the task's frontmatter (typically
/// `task.workflow_or_default()`); passing `""` is treated as the default
/// workflow so callers that haven't yet plumbed through the lookup don't
/// emit a malformed line. `<from>` / `<to>` are the column-status ids
/// (lowercase) and the `from_category` / `to_category` annotations are
/// derived from [`Column::category`] so reaction rules can match
/// semantically without re-reading the workflow YAML.
///
/// `reason` should be a single short token (whitespace/newlines are folded
/// to underscores so the line stays parseable).
pub fn append_task_event(
    project: &str,
    task_id: &str,
    workflow: &str,
    from: Column,
    to: Column,
    reason: &str,
) -> Result<()> {
    let (from_category, to_category) = resolve_move_categories(project, &from, &to);
    let body = task_event_body(
        project,
        task_id,
        workflow,
        from,
        to,
        reason,
        from_category,
        to_category,
    );
    write_task_event_line(&with_owner_token(body, project, task_id))
}

/// Append the issue's tracker ownership to a task event body as a trailing
/// `owner=me|other:<login>[,<login>]|unassigned|unknown` token
/// ([`crate::ownership::TrackerOwner::token`]), so the orchestrator's reaction
/// rules can skip a teammate's work on a shared remote tracker without another
/// call. Read from the board index with no API call; omitted on a filesystem
/// board (no ownership) and for an issue the open index doesn't carry.
///
/// An unassigned issue that starting would claim (`assigned_only` off) is
/// followed by [`crate::ownership::CLAIM_ON_START`] (`owner=unassigned
/// claim=on_start`).
fn with_owner_token(body: String, project: &str, task_id: &str) -> String {
    match crate::ownership::event_owner_token(project, task_id) {
        // Each login is sanitized on its own so the `,` between co-assignees
        // survives (`sanitize_field` would fold it to `_`).
        Some(token) => {
            let (owner, claim) = match token.split_once(' ') {
                Some((owner, claim)) => (owner, Some(claim)),
                None => (token.as_str(), None),
            };
            let mut line = format!(
                "{body} owner={}",
                owner.split(',').map(sanitize_field).collect::<Vec<_>>().join(",")
            );
            if claim == Some(crate::ownership::CLAIM_ON_START) {
                line.push(' ');
                line.push_str(crate::ownership::CLAIM_ON_START);
            }
            line
        }
        None => body,
    }
}

/// The marker token appended to a task-move event line when the move
/// deliberately advanced the card WITHOUT running the transition's action
/// list — the `shelbi task move --skip-transition-actions` recovery escape
/// hatch. Kept as its own token, separate from `reason=`, so the board
/// history stays honest that side effects (`merge` / `delete_branch` /
/// `push_branch` / `open_pr` / `close_pr` / …) were bypassed independent of
/// the user-supplied `--reason`.
pub const ACTIONS_SKIPPED_MARKER: &str = "actions=skipped";

/// Like [`append_task_event`] but stamps [`ACTIONS_SKIPPED_MARKER`] onto the
/// line: the move crossed the edge but ran NONE of its transition actions.
/// The marker is appended after the standard body so it never collides with
/// the `reason=` token.
pub fn append_task_event_actions_skipped(
    project: &str,
    task_id: &str,
    workflow: &str,
    from: Column,
    to: Column,
    reason: &str,
) -> Result<()> {
    let (from_category, to_category) = resolve_move_categories(project, &from, &to);
    let body = format!(
        "{} {ACTIONS_SKIPPED_MARKER}",
        with_owner_token(task_event_body(
            project,
            task_id,
            workflow,
            from,
            to,
            reason,
            from_category,
            to_category,
        ), project, task_id)
    );
    write_task_event_line(&body)
}

/// Timestamp `body`, append it to `~/.shelbi/events.log`, and fall back to the
/// socket emitter when the log isn't writable — the shared tail of the
/// `append_task_event*` family.
fn write_task_event_line(body: &str) -> Result<()> {
    let ts = Utc::now().to_rfc3339();
    let line = format!("{ts} {body}");
    match append_event_line(&line) {
        Ok(()) => Ok(()),
        Err(e) if is_permission_denied(&e) => emit_event_body(body),
        Err(e) => Err(e),
    }
}

/// Append the review→done transition the hub poller makes when a task's PR was
/// merged on GitHub out-of-band. The line is a normal task transition — same
/// `project=/task=/workflow=/from -> to/from_category=/to_category=` shape
/// [`append_task_event`] emits, so the orchestrator's event drain and the
/// activity feed classify and follow it like any other move — carrying the
/// distinct [`GITHUB_MERGE_RECONCILE_CAUSE`] reason plus two provenance tokens:
///
/// ```text
/// <rfc3339> project=<p> task=<id> workflow=<w> review -> done \
///   reason=poller:github-merge-reconcile from_category=handoff to_category=done pr=<n> sha=<oid>
/// ```
///
/// `pr` and `sha` ride as trailing `key=value` tokens (not folded into the
/// space-collapsed `reason`) so a reader can pull the merged PR number and merge
/// commit back out by key. `sha` is `-` when GitHub reported no merge-commit oid.
pub fn append_github_merge_reconcile_event(
    project: &str,
    task_id: &str,
    workflow: &str,
    from: Column,
    to: Column,
    pr: u64,
    merge_sha: Option<&str>,
) -> Result<()> {
    let ts = Utc::now().to_rfc3339();
    let (from_category, to_category) = resolve_move_categories(project, &from, &to);
    let base = task_event_body(
        project,
        task_id,
        workflow,
        from,
        to,
        GITHUB_MERGE_RECONCILE_CAUSE,
        from_category,
        to_category,
    );
    let sha = sanitize_field(merge_sha.unwrap_or("-"));
    let body = with_owner_token(format!("{base} pr={pr} sha={sha}"), project, task_id);
    let line = format!("{ts} {body}");
    match append_event_line(&line) {
        Ok(()) => Ok(()),
        Err(e) if is_permission_denied(&e) => emit_event_body(&body),
        Err(e) => Err(e),
    }
}

/// Append a CI state-change line to `~/.shelbi/events.log`:
///
/// ```text
/// <rfc3339> project=<p> task=<id> ci pr=<pr> check=<check> conclusion=<conclusion> head_sha=<sha>
/// ```
///
/// Emitted by the hub poller's scoped CI poll when an in-review PR's checks
/// reach a terminal pass/fail — the transition that used to be invisible to
/// the orchestrator outside a blocking `shelbi zen ci-watch` window. Routing
/// CI into the same stream as every other state change lets the orchestrator
/// react through its normal follower/reaction path: `conclusion=success` on an
/// in-review PR runs the merge, `conclusion=failure` bounces the task back to
/// the workspace with the failing check.
///
/// The leading `project=<name>` scope is load-bearing for the same reason
/// every other event carries it — `events.log` is hub-global, so each
/// orchestrator filters to `project=<its-own-name>`. The ` ci ` keyword sits
/// between the `task=` scope and the CI detail so [`EventKind::from_body`]
/// classifies the line as [`EventKind::Ci`] rather than a plain task
/// transition. `check` and `conclusion` fold whitespace to underscores so the
/// line stays a single parseable record; `head_sha` is the commit CI graded
/// (the PR's reviewed head).
pub fn append_ci_event(
    project: &str,
    task_id: &str,
    pr: u64,
    check: &str,
    conclusion: &str,
    head_sha: &str,
) -> Result<()> {
    let ts = Utc::now().to_rfc3339();
    let project = sanitize_field(project);
    let task_id = sanitize_field(task_id);
    let check = sanitize_reason(check);
    let conclusion = sanitize_reason(conclusion);
    let head_sha = sanitize_field(head_sha);
    let body = format!(
        "project={project} task={task_id} ci pr={pr} check={check} conclusion={conclusion} head_sha={head_sha}"
    );
    let line = format!("{ts} {body}");
    match append_event_line(&line) {
        Ok(()) => Ok(()),
        Err(e) if is_permission_denied(&e) => emit_event_body(&body),
        Err(e) => Err(e),
    }
}

/// Write an awareness event body, falling back to the hub socket when the log
/// isn't writable from this process (the same fallback `ci` lines use).
fn append_awareness_body(body: String) -> Result<()> {
    let line = format!("{} {body}", Utc::now().to_rfc3339());
    match append_event_line(&line) {
        Ok(()) => Ok(()),
        Err(e) if is_permission_denied(&e) => emit_event_body(&body),
        Err(e) => Err(e),
    }
}

/// Append an awareness reminder that came due:
///
/// ```text
/// <rfc3339> project=<p> reminder id=<id> text="check the tap PR merged"
/// ```
pub fn append_reminder_event(project: &str, id: &str, text: &str) -> Result<()> {
    append_awareness_body(format!(
        "project={} reminder id={} text={}",
        sanitize_field(project),
        sanitize_field(id),
        quote_event_text(text, AWARENESS_TEXT_BUDGET),
    ))
}

/// What a finished awareness job reports. `exit` is set for a command job;
/// `log` names its full output file.
#[derive(Debug, Clone, Default)]
pub struct JobEvent<'a> {
    pub id: &'a str,
    pub kind: &'a str,
    pub label: &'a str,
    /// `ok` / `failed` for a command or CI; `exited` for a pid; `merged` /
    /// `closed` / `ok` / `failed` for a PR; `lost` when a runner vanished.
    pub status: &'a str,
    pub exit: Option<i32>,
    pub detail: Option<&'a str>,
    pub log: Option<&'a Path>,
}

/// Append a finished awareness job:
///
/// ```text
/// <rfc3339> project=<p> job id=<id> kind=command label="desktop tests" status=failed exit=3 detail="<last line>" log=<path>
/// ```
///
/// `log=` is omitted when the path holds whitespace (it would tear the word).
pub fn append_job_event(project: &str, job: &JobEvent<'_>) -> Result<()> {
    let mut body = format!(
        "project={} job id={} kind={} label={} status={}",
        sanitize_field(project),
        sanitize_field(job.id),
        sanitize_field(job.kind),
        quote_event_text(job.label, AWARENESS_TEXT_BUDGET),
        sanitize_field(job.status),
    );
    if let Some(exit) = job.exit {
        body.push_str(&format!(" exit={exit}"));
    }
    if let Some(detail) = job.detail.filter(|d| !d.trim().is_empty()) {
        body.push_str(&format!(" detail={}", quote_event_text(detail, AWARENESS_TEXT_BUDGET)));
    }
    if let Some(log) = job
        .log
        .map(|p| p.to_string_lossy().into_owned())
        .filter(|p| !p.chars().any(|c| c.is_whitespace() || c == '"'))
    {
        body.push_str(&format!(" log={log}"));
    }
    append_awareness_body(body)
}

/// Append an overdue alert for an active task:
///
/// ```text
/// <rfc3339> project=<p> task=<id> overdue estimate=45m elapsed=1h10m workspace=<ws>
/// ```
///
/// `elapsed` is rounded down to the minute once it is at least a minute.
pub fn append_task_overdue_event(
    project: &str,
    task_id: &str,
    estimate: std::time::Duration,
    elapsed: std::time::Duration,
    workspace: Option<&str>,
) -> Result<()> {
    let elapsed = overdue_elapsed(elapsed);
    let workspace = workspace
        .map(|w| format!(" workspace={}", sanitize_field(w)))
        .unwrap_or_default();
    append_awareness_body(format!(
        "project={} task={} overdue estimate={} elapsed={}{workspace}",
        sanitize_field(project),
        sanitize_field(task_id),
        shelbi_core::format_duration(estimate),
        shelbi_core::format_duration(elapsed),
    ))
}

/// Append an overdue alert for a running job:
///
/// ```text
/// <rfc3339> project=<p> job id=<id> overdue estimate=30m elapsed=45m label="desktop tests"
/// ```
///
/// `elapsed` is rounded down to the minute once it is at least a minute, as
/// the task overdue line's is.
pub fn append_job_overdue_event(
    project: &str,
    id: &str,
    estimate: std::time::Duration,
    elapsed: std::time::Duration,
    label: &str,
) -> Result<()> {
    append_awareness_body(format!(
        "project={} job id={} overdue estimate={} elapsed={} label={}",
        sanitize_field(project),
        sanitize_field(id),
        shelbi_core::format_duration(estimate),
        shelbi_core::format_duration(overdue_elapsed(elapsed)),
        quote_event_text(label, AWARENESS_TEXT_BUDGET),
    ))
}

/// What happened to a machine, as [`append_machine_event`] records it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MachineEvent {
    Offline { last_seen: Option<DateTime<Utc>>, work: MachineWork },
    Online,
    /// Tailscale wants someone to open `link` and approve the sign-in before
    /// Shelbi can connect to it again.
    NeedsApproval { link: String, work: MachineWork },
    /// Its connection was replaced under running workers, which can't report
    /// back until they are restarted.
    CutOff { work: MachineWork },
    /// Shelbi hasn't been able to check on some of its workspaces since then:
    /// the machine doesn't answer, or the hub is stuck asking it. `work` counts
    /// only those.
    NotPolled { since: DateTime<Utc>, names: Vec<String>, work: MachineWork },
    /// It can again.
    Polled { names: Vec<String> },
}

/// What a project has on a machine that something happened to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MachineWork {
    /// How many of the project's workspaces are on it.
    pub workspaces: usize,
    /// How many of those have an issue in progress. `None` when the board
    /// couldn't be read.
    pub active: Option<usize>,
}

/// Append what happened to a machine, for one project that uses it:
///
/// ```text
/// <rfc3339> project=<p> machine=devbox state=offline source=tailscale last_seen=2026-12-15T14:50:00Z workspaces=3 active=1
/// <rfc3339> project=<p> machine=devbox state=online source=tailscale
/// <rfc3339> project=<p> machine=devbox state=needs-approval source=tailscale workspaces=3 active=1 link="https://login.tailscale.com/a/…"
/// <rfc3339> project=<p> machine=devbox state=cut-off source=tailscale workspaces=3 active=1 note="Workers there can't report back. …"
/// <rfc3339> project=<p> machine=devbox state=not-polled source=poller since=2026-12-15T14:50:00Z workspaces=2 active=1 names=alpha,bravo note="…"
/// <rfc3339> project=<p> machine=devbox state=polled source=poller names=alpha,bravo
/// ```
pub fn append_machine_event(project: &str, machine: &str, event: MachineEvent) -> Result<()> {
    let (state, work) = match &event {
        MachineEvent::Offline { work, .. } => ("offline", Some(work)),
        MachineEvent::Online => ("online", None),
        MachineEvent::NeedsApproval { work, .. } => ("needs-approval", Some(work)),
        MachineEvent::CutOff { work } => ("cut-off", Some(work)),
        MachineEvent::NotPolled { work, .. } => ("not-polled", Some(work)),
        MachineEvent::Polled { .. } => ("polled", None),
    };
    // The name as the user wrote it, since readers show it and look it up.
    let machine = match sanitize_field(machine) {
        bare if bare == machine && !bare.is_empty() => bare,
        _ => quote_event_text(machine, machine.len()),
    };
    let source = match &event {
        MachineEvent::NotPolled { .. } | MachineEvent::Polled { .. } => "poller",
        _ => "tailscale",
    };
    let mut line = format!(
        "{} project={} machine={machine} state={state} source={source}",
        Utc::now().to_rfc3339(),
        sanitize_field(project),
    );
    if let MachineEvent::Offline { last_seen: Some(seen), .. } = &event {
        line.push_str(&format!(" last_seen={}", seen.to_rfc3339_opts(SecondsFormat::Secs, true)));
    }
    if let MachineEvent::NotPolled { since, .. } = &event {
        line.push_str(&format!(" since={}", since.to_rfc3339_opts(SecondsFormat::Secs, true)));
    }
    if let Some(work) = work {
        line.push_str(&format!(" workspaces={}", work.workspaces));
        if let Some(active) = work.active {
            line.push_str(&format!(" active={active}"));
        }
    }
    match &event {
        MachineEvent::NeedsApproval { link, .. } => line.push_str(&format!(" link={}", quote_event_text(link, link.len()))),
        MachineEvent::CutOff { .. } => {
            let note = "Workers there can't report back. Restart them when you can.";
            line.push_str(&format!(" note={}", quote_event_text(note, AWARENESS_TEXT_BUDGET)));
        }
        MachineEvent::NotPolled { names, .. } => {
            let note = "What they are doing isn't known, and an issue finished there isn't picked up, until they are polled again.";
            line.push_str(&format!(" names={} note={}", names_field(names), quote_event_text(note, AWARENESS_TEXT_BUDGET)));
        }
        MachineEvent::Polled { names } => line.push_str(&format!(" names={}", names_field(names))),
        MachineEvent::Offline { .. } | MachineEvent::Online => {}
    }
    append_event_line(&line)
}

/// Workspace names as one field: `alpha,bravo`.
fn names_field(names: &[String]) -> String {
    names.iter().map(|name| sanitize_field(name)).collect::<Vec<_>>().join(",")
}

/// Whether a machine line wakes the orchestrator, from the line's `key=value`
/// fields, or `None` when they aren't a machine line's. Only one that can't be
/// reached, or can't report back, with an issue in progress on it does.
/// Everything else about a machine is for the activity feed.
///
/// Every consumer that decides what reaches an orchestrator asks this one.
pub fn machine_event_wakes(fields: &BTreeMap<String, String>) -> Option<bool> {
    let field = |key: &str| fields.get(key).map(String::as_str);
    field("machine")?;
    field("source")?;
    match field("state")? {
        "offline" | "needs-approval" | "cut-off" | "not-polled" => Some(field("active").and_then(|n| n.parse::<usize>().ok()).is_some_and(|n| n > 0)),
        "online" | "polled" => Some(false),
        _ => None,
    }
}

/// An overdue line's `elapsed=`: whole minutes once there is one.
fn overdue_elapsed(elapsed: std::time::Duration) -> std::time::Duration {
    if elapsed.as_secs() >= 60 {
        std::time::Duration::from_secs(elapsed.as_secs() / 60 * 60)
    } else {
        elapsed
    }
}

/// Append a new-issue-comment notice to `~/.shelbi/events.log`:
///
/// ```text
/// <rfc3339> project=<p> task=<id> comment id=<comment-id> author=<login> reason=poller:issue-comment
/// ```
///
/// Emitted by the hub poller's issue-reconcile pass when
/// [`crate::IssueStore::poll_changes`] surfaces a comment added on the tracker
/// itself (plan D4 — comments are first-class, and a new one must reach the
/// orchestrator). The leading `project=<name>` scope is load-bearing for the
/// same reason every other line carries it — `events.log` is hub-global, so each
/// orchestrator filters to its own project. The ` comment ` keyword sits between
/// the `task=` scope and the comment detail so [`EventKind::from_body`]
/// classifies the line as [`EventKind::Comment`] rather than a plain task
/// transition. `author` folds to `-` when GitHub reported none.
pub fn append_issue_comment_event(
    project: &str,
    task_id: &str,
    comment_id: &str,
    author: Option<&str>,
) -> Result<()> {
    let ts = Utc::now().to_rfc3339();
    let project = sanitize_field(project);
    let task_id = sanitize_field(task_id);
    let comment_id = sanitize_field(comment_id);
    let author = sanitize_field(author.unwrap_or("-"));
    let body = format!(
        "project={project} task={task_id} comment id={comment_id} author={author} reason={EXTERNAL_ISSUE_COMMENT_CAUSE}"
    );
    let line = format!("{ts} {body}");
    match append_event_line(&line) {
        Ok(()) => Ok(()),
        Err(e) if is_permission_denied(&e) => emit_event_body(&body),
        Err(e) => Err(e),
    }
}

/// Append a kept-branch notice to `~/.shelbi/events.log`:
///
/// ```text
/// <rfc3339> project=<p> branch-kept task=<id> branch=<branch> commits=<n> reason=only-copy
/// ```
///
/// Emitted when an edge into a done or archived status that doesn't merge
/// (canceling a card) would have deleted a branch holding the only copy of
/// `commits` commits, and kept it instead. The verb leads, after the project
/// scope, so the activity feed doesn't read it as a status transition.
pub fn append_branch_kept_event(
    project: &str,
    task_id: &str,
    branch: &str,
    commits: usize,
) -> Result<()> {
    let ts = Utc::now().to_rfc3339();
    let body = format!(
        "project={} branch-kept task={} branch={} commits={commits} reason=only-copy",
        sanitize_field(project),
        sanitize_field(task_id),
        sanitize_reason(branch),
    );
    let line = format!("{ts} {body}");
    match append_event_line(&line) {
        Ok(()) => Ok(()),
        Err(e) if is_permission_denied(&e) => emit_event_body(&body),
        Err(e) => Err(e),
    }
}

/// Append the built-in actions an edge skipped to `~/.shelbi/events.log`, one
/// line per edge:
///
/// ```text
/// <rfc3339> project=<p> actions-skipped task=<id> from=<status> to=<status> skipped=<action>:<reason>[,…]
/// ```
///
/// Emitted when an issue crosses an edge whose actions the project can't run
/// (a PR off GitHub, a push with no remote, anything in a No Git project); see
/// [`crate::git_host::Capabilities::skips`]. The activity feed reads it as
/// [`crate::git_host::skipped_sentence`]. The verb leads, after the project
/// scope, so the feed doesn't read it as a status transition.
pub fn append_actions_skipped_event(
    project: &str,
    task_id: &str,
    from: &str,
    to: &str,
    skips: &[(shelbi_core::TransitionAction, crate::git_host::SkipReason)],
) -> Result<()> {
    let ts = Utc::now().to_rfc3339();
    let body = format!(
        "project={} actions-skipped task={} from={} to={} skipped={}",
        sanitize_field(project),
        sanitize_field(task_id),
        sanitize_field(from),
        sanitize_field(to),
        crate::git_host::skips_token(skips),
    );
    let line = format!("{ts} {body}");
    match append_event_line(&line) {
        Ok(()) => Ok(()),
        Err(e) if is_permission_denied(&e) => emit_event_body(&body),
        Err(e) => Err(e),
    }
}

/// Append a non-interactive `task edit` event to `~/.shelbi/events.log`:
///
/// ```text
/// <rfc3339> project=<p> task=<id> edited fields=<comma-list> reason=<reason>
/// ```
///
/// Emitted by `shelbi task edit` when it revises a task's content (title,
/// body, or a frontmatter field) rather than moving it between statuses — so a
/// content revision is observable to the activity feed and any poller, the same
/// way a status transition is via [`append_task_event`]. `fields` is a
/// comma-separated list of the frontmatter/body fields that changed (e.g.
/// `title,body`); `reason` is the caller's optional annotation, defaulting to
/// `user:cli` when none is supplied. The line carries `task=<id>` so
/// [`EventKind::from_body`] classifies it as a [`EventKind::Task`] event.
/// Shares [`append_task_event`]'s permission-denied socket fallback.
pub fn append_task_edit_event(
    project: &str,
    task_id: &str,
    fields: &str,
    reason: &str,
) -> Result<()> {
    let ts = Utc::now().to_rfc3339();
    let project = sanitize_field(project);
    let task_id = sanitize_field(task_id);
    // `fields` is already a comma-joined token list with no whitespace, but run
    // it through the reason sanitizer so a stray space can never split the
    // record into two fields on the wire.
    let fields = sanitize_reason(fields);
    let reason = sanitize_reason(reason);
    let body =
        format!("project={project} task={task_id} edited fields={fields} reason={reason}");
    let line = format!("{ts} {body}");
    match append_event_line(&line) {
        Ok(()) => Ok(()),
        Err(e) if is_permission_denied(&e) => emit_event_body(&body),
        Err(e) => Err(e),
    }
}

/// Format the body of a task-transition event line — everything after the
/// leading `<rfc3339>` timestamp. Single source of truth for the wire shape,
/// shared by [`append_task_event`] (both its direct-append and socket-fallback
/// paths) and the contract tests, so a test can feed genuine emitter output
/// through [`EventEnvelope::from_log_line`] rather than a hand-typed
/// approximation. Every interpolated field is sanitized the same way the
/// append path always has.
///
/// The `from_category` / `to_category` annotations are supplied by the caller
/// rather than derived from the columns here: the authoritative category for a
/// *custom* status lives in `workflows/statuses.yaml`, not in the stock-id
/// fallback [`Column::category`] knows about. Keeping this function free of the
/// catalog lookup keeps it a pure formatter (no filesystem I/O), so the append
/// path resolves the pair via [`resolve_move_categories`] and the contract
/// tests can pass the categories they intend to pin.
// Eight flat fields, one per token of the wire line — grouping them into a
// struct would only obscure the one-to-one mapping this formatter exists to
// make obvious.
#[allow(clippy::too_many_arguments)]
pub fn task_event_body(
    project: &str,
    task_id: &str,
    workflow: &str,
    from: Column,
    to: Column,
    reason: &str,
    from_category: StatusCategory,
    to_category: StatusCategory,
) -> String {
    let project = sanitize_field(project);
    let task_id = sanitize_field(task_id);
    let reason = sanitize_reason(reason);
    let workflow_name = if workflow.trim().is_empty() {
        DEFAULT_WORKFLOW_NAME.to_string()
    } else {
        sanitize_field(workflow)
    };
    format!(
        "project={project} task={task_id} workflow={workflow_name} {from} -> {to} \
         reason={reason} from_category={from_category} to_category={to_category}"
    )
}

/// Resolve the semantic [`StatusCategory`] pair for a `from -> to` task move,
/// consulting the project's `workflows/statuses.yaml` catalog — the single
/// source of truth for a custom status's category.
///
/// A task's board position is its exact status id, and a custom id (e.g. an
/// agent-owned `review-app` gate declared with `category: active`) is known
/// only to `statuses.yaml`; the stock-id fallback in [`Column::category`]
/// deliberately maps every unrecognized id to `backlog`. Categorizing the
/// event with that fallback loses the custom status's real category — the
/// symptom this resolver exists to fix (`to_category=backlog` for a move into
/// an `active` gate).
///
/// Best-effort: any id the catalog doesn't declare, and the case where the
/// catalog can't be loaded at all, fall back to [`Column::category`] so a
/// well-known stock move is still categorized correctly even before a project
/// materializes its statuses file.
pub(crate) fn resolve_move_categories(
    project: &str,
    from: &Column,
    to: &Column,
) -> (StatusCategory, StatusCategory) {
    let catalog = crate::load_project_statuses(project).ok();
    let resolve = |col: &Column| {
        catalog
            .as_ref()
            .and_then(|ps| ps.get(col.as_str()))
            .map(|s| s.category)
            .unwrap_or_else(|| col.category())
    };
    (resolve(from), resolve(to))
}

/// Append `<rfc3339> project=<name> <action> reason=<reason>` to
/// `~/.shelbi/events.log`. Use for project-scoped lifecycle events
/// (currently just `closed` from the palette's quit-project action) that
/// aren't task or workspace transitions but should still surface in the
/// activity feed.
pub fn append_project_event(project: &str, action: &str, reason: &str) -> Result<()> {
    let ts = Utc::now().to_rfc3339();
    let project = sanitize_field(project);
    let action = sanitize_reason(action);
    let reason = sanitize_reason(reason);
    append_event_line(&format!("{ts} project={project} {action} reason={reason}"))
}

/// Append `<rfc3339> daemon <action> reason=<reason>` to `~/.shelbi/events.log`.
///
/// A hub-global disclosure line (no `project=` — it describes the daemon
/// process itself, not one project's board). Used by the macOS login-session
/// health monitor: `session-lost`, `session-outside`, `session-recovered`,
/// `session-recovery-attempting`, `session-recovery-failed`,
/// `session-recovery-gave-up`, `session-lost-marker-retired`. Both fields fold
/// to single tokens so the line stays parseable. Written directly (not via the
/// socket) because the caller is the daemon itself.
pub fn append_daemon_event(action: &str, reason: &str) -> Result<()> {
    let ts = Utc::now().to_rfc3339();
    let action = sanitize_reason(action);
    let reason = sanitize_reason(reason);
    append_event_line(&format!("{ts} daemon {action} reason={reason}"))
}

/// Append `<rfc3339> project=<project> migration workspace=<ws> outcome=<outcome> detail=<detail>`
/// to `~/.shelbi/events.log`. Emitted for every step of the Phase 6 tmux →
/// session-backend migration (`rt-cutover-migration`): a workspace marked
/// `migrated` (local session gone / tmux absent, remote `shelbi-w-<ws>`
/// confirmed absent), left `pending` (remote unreachable, or a kill that could
/// not be verified), and a consented remote kill (`killed`). `outcome` is a
/// short stable token; `detail` carries the session name or the reason
/// (`-` when there's nothing extra to say). Both fold to single tokens so the
/// line stays parseable.
pub fn append_migration_event(
    project: &str,
    workspace: &str,
    outcome: &str,
    detail: &str,
) -> Result<()> {
    let ts = Utc::now().to_rfc3339();
    let project = sanitize_field(project);
    let workspace = sanitize_field(workspace);
    let outcome = sanitize_reason(outcome);
    let detail = sanitize_reason(detail);
    append_event_line(&format!(
        "{ts} project={project} migration workspace={workspace} outcome={outcome} detail={detail}"
    ))
}

/// Append `<rfc3339> project=<project> handoff outcome=<outcome> detail=<detail>`
/// to `~/.shelbi/events.log`. Emitted once per orchestrator handoff attempt on
/// every stop path (Quit Shelbi, Quit Project, `shelbi quit`, `shelbi reload`,
/// Restart orchestrator), so a failed or
/// unconfirmed handoff is diagnosable post-hoc — the whole flow was previously
/// invisible in the log.
///
/// `outcome` is a short stable token describing the handoff verdict
/// (`written`, `native-thread`, `pane-not-alive`, `timeout`, `send-failed`,
/// `unconfirmed`); `detail` carries the written path, the send-error reason, or
/// the submission-verification detail (`-` when there's nothing extra to say).
/// Both are folded to single tokens so the line stays parseable. The leading
/// `project=<name>` scope matches every other event so a hub-global tail can
/// tell two projects' handoffs apart.
pub fn append_handoff_event(project: &str, outcome: &str, detail: &str) -> Result<()> {
    let ts = Utc::now().to_rfc3339();
    let project = sanitize_field(project);
    let outcome = sanitize_reason(outcome);
    let detail = sanitize_reason(detail);
    append_event_line(&format!(
        "{ts} project={project} handoff outcome={outcome} detail={detail}"
    ))
}

/// Append `<rfc3339> project=<project> orchestrator-switch result=<result>
/// from=<runner>[/<model>] to=<runner>[/<model>] detail=<detail>
/// scope=<scope>` to `~/.shelbi/events.log`: a switch of the orchestrator's
/// provider or model from the app (`begin`, then `ok`, `handoff-refused` or
/// `rolled-back`), so a switch is diagnosable post hoc beside the handoff
/// lines it causes. `scope` is `session` (this session only) or `default`
/// (saved as the orchestrator's default).
pub fn append_orchestrator_switch_event(
    project: &str,
    result: &str,
    from: &str,
    to: &str,
    detail: &str,
    scope: &str,
) -> Result<()> {
    let ts = Utc::now().to_rfc3339();
    append_event_line(&format!(
        "{ts} project={} orchestrator-switch result={} from={} to={} detail={} scope={}",
        sanitize_field(project),
        sanitize_field(result),
        sanitize_reason(from),
        sanitize_reason(to),
        sanitize_reason(detail),
        sanitize_field(scope),
    ))
}

/// Append `<rfc3339> project=<project> workspace=<ws> agent-switch
/// agent=<agent> result=<result> from=<runner>[/<model>]
/// to=<runner>[/<model>] detail=<detail> scope=<scope>` to
/// `~/.shelbi/events.log`: a worker session (a workspace's Developer, a
/// review slot's Review agent, a gate agent) switched onto another provider
/// or model from its view (`agent-provider-switcher`). `result` is `begin`,
/// `waiting` (for its turn to end), then `ok`, `handoff-refused`,
/// `still-busy` or `rolled-back`; `scope` as in
/// [`append_orchestrator_switch_event`].
#[allow(clippy::too_many_arguments)]
pub fn append_agent_switch_event(
    project: &str,
    workspace: &str,
    agent: &str,
    result: &str,
    from: &str,
    to: &str,
    detail: &str,
    scope: &str,
) -> Result<()> {
    let ts = Utc::now().to_rfc3339();
    append_event_line(&format!(
        "{ts} project={} workspace={} agent-switch agent={} result={} from={} to={} detail={} scope={}",
        sanitize_field(project),
        sanitize_field(workspace),
        sanitize_field(agent),
        sanitize_field(result),
        sanitize_reason(from),
        sanitize_reason(to),
        sanitize_reason(detail),
        sanitize_field(scope),
    ))
}

/// Append `<rfc3339> project=<project> handoff outcome=<outcome> stage=launch detail=<detail>`
/// to `~/.shelbi/events.log`: what an orchestrator *launch* did with the handoff,
/// the reading half of [`append_handoff_event`]. Emitted once per launch (an
/// attach to a live orchestrator launches nothing and logs nothing).
///
/// `outcome` is `injected` (a handoff was spliced into the new prompt and
/// deleted once the session came up), `none` (nothing on disk to inject), or
/// `restored` (a handoff was claimed but the launch failed, so it went back on
/// disk for the next one; `detail` says where it failed). Same `handoff
/// outcome=` shape as the request line, so the activity feed reads both.
pub fn append_handoff_launch_event(project: &str, outcome: &str, detail: &str) -> Result<()> {
    let ts = Utc::now().to_rfc3339();
    let project = sanitize_field(project);
    let outcome = sanitize_reason(outcome);
    let detail = sanitize_reason(detail);
    append_event_line(&format!(
        "{ts} project={project} handoff outcome={outcome} stage=launch detail={detail}"
    ))
}

/// Append an orchestrator event-queue line to `~/.shelbi/events.log`:
///
/// ```text
/// <rfc3339> project=<p> event-queue action=<action> [<key>=<value> ...]
/// ```
///
/// Emitted when the delivery queue needs a person's eye: a batch the Codex
/// bridge released after its redelivery ran out (`released`), the pending
/// batches a runner switch folded into the handoff (`handed-over`), a cursor
/// that stopped moving while actionable batches wait (`stalled`, then
/// `recovered`), and a manual `events ack --through` (`acked-through`).
///
/// Observability only: the line carries no field a wake rule keys on, so it
/// never wakes a turn of its own (a stalled queue couldn't deliver it anyway).
pub fn append_event_queue_event(project: &str, action: &str, fields: &[(&str, String)]) -> Result<()> {
    let ts = Utc::now().to_rfc3339();
    let project = sanitize_field(project);
    let action = sanitize_reason(action);
    let mut line = format!("{ts} project={project} event-queue action={action}");
    for (key, value) in fields {
        line.push_str(&format!(" {}={}", sanitize_field(key), sanitize_reason(value)));
    }
    append_event_line(&line)
}

/// Append a per-agent integration-mode transition to `~/.shelbi/events.log`:
///
/// ```text
/// <rfc3339> project=<p> agent=<name> integration wake=<mode> messages=<mode> reason=<short>
/// ```
///
/// Emitted when an agent's transport tier changes — currently the orchestrator's
/// Codex native bridge engaging (`wake=structured messages=structured`) or
/// falling back to standalone turn-boundary polling
/// (`wake=degraded messages=degraded`). The `wake` and `messages` axes are
/// carried separately (event delivery *into* the agent vs. state readback
/// *from* it) so they can diverge later; today both reflect the same underlying
/// transport for a given agent.
///
/// Observability only: no reaction rule schedules off this line. `reason` is a
/// short machine token (`protocol-incompatible`, `version-gate`,
/// `native-bridge-reengaged`, …) folded to a single record; the leading
/// `project=<name>` scope matches every other event so a hub-global tail can
/// tell two projects' same-named agents apart.
pub fn append_integration_event(
    project: &str,
    agent: &str,
    wake: IntegrationMode,
    messages: IntegrationMode,
    reason: &str,
) -> Result<()> {
    let ts = Utc::now().to_rfc3339();
    let project = sanitize_field(project);
    let agent = sanitize_field(agent);
    let reason = sanitize_reason(reason);
    append_event_line(&format!(
        "{ts} project={project} agent={agent} integration wake={wake} messages={messages} reason={reason}"
    ))
}

/// Append a supervision line recording an automatic pane relaunch or a
/// crash-loop give-up to `~/.shelbi/events.log`.
///
/// - workspace pane (`Some(name)`):
///   `<rfc3339> project=<p> workspace=<name> supervision=<action> reason=<reason>`
/// - orchestrator pane (`None`):
///   `<rfc3339> project=<p> supervision=<action> target=orchestrator reason=<reason>`
///
/// Emitted by the sidebar supervisor when it relaunches a shelbi-managed
/// pane that died unexpectedly (`action=restart`), when a relaunch attempt
/// itself failed (`action=restart-failed`), when it stops trying after
/// the crash-loop cap (`action=gave-up reason=crash-loop`), or when it leaves
/// down a pane that went down on purpose with a task still on the slot
/// (`action=stand-down reason=clean-exit|stop|handoff|…`). Every line
/// carries the leading `project=<name>` scope — same rationale as
/// [`append_workspace_pane_event`] — so a hub-global tail can tell two
/// projects' same-named workspaces apart. `action`/`reason` fold whitespace
/// to underscores so the line stays a single parseable record.
pub fn append_supervision_event(
    project: &str,
    workspace: Option<&str>,
    action: &str,
    reason: &str,
) -> Result<()> {
    let ts = Utc::now().to_rfc3339();
    let project = sanitize_field(project);
    let action = sanitize_reason(action);
    let reason = sanitize_reason(reason);
    let line = match workspace {
        Some(w) => {
            let w = sanitize_field(w);
            format!("{ts} project={project} workspace={w} supervision={action} reason={reason}")
        }
        None => {
            format!(
                "{ts} project={project} supervision={action} target=orchestrator reason={reason}"
            )
        }
    };
    append_event_line(&line)
}

/// Append a usage-limit auto-resume line to `~/.shelbi/events.log`:
///
/// ```text
/// <rfc3339> project=<p> workspace=<name> supervision=limit-resume status=<status>[ k=v]…
/// ```
///
/// Emitted by the hub poller's limit-resume scheduler — the action half of
/// the usage-limit pause detection (see [`append_workspace_pause_event`]).
/// `status` is a short token for where the cycle is (`scheduled`, `sent`,
/// `skipped`, `failed`, `needs-human`) and `details` carries the
/// status-specific context (`scheduled_for=<ts>`, `reason=<short>`,
/// `reset=<hint>`). Keys and values fold whitespace to underscores so the
/// line stays a single parseable record; the leading `project=` scope
/// matches every other supervision line.
pub fn append_limit_resume_event(
    project: &str,
    workspace: &str,
    status: &str,
    details: &[(&str, &str)],
) -> Result<()> {
    let ts = Utc::now().to_rfc3339();
    let project = sanitize_field(project);
    let workspace = sanitize_field(workspace);
    let status = sanitize_reason(status);
    let mut line = format!(
        "{ts} project={project} workspace={workspace} supervision=limit-resume status={status}"
    );
    for (key, value) in details {
        line.push_str(&format!(
            " {}={}",
            sanitize_reason(key),
            sanitize_reason(value)
        ));
    }
    append_event_line(&line)
}

/// Append `<rfc3339> project=<name> mode=zen <prev> -> <new> reason=<source>`
/// to `~/.shelbi/events.log`. The orchestrator's tail watches this line shape
/// to react to Zen Mode toggles without re-reading `state.json`. Sources
/// are short tokens identifying the toggle path (`user:cli`, `user:hotkey`,
/// `user:palette`, `system:crash-recovery`); whitespace folds to underscores
/// so the line stays parseable.
///
/// The leading `project=<name>` scope is load-bearing: `events.log` is
/// hub-global (every project's orchestrator tails the same file), so without
/// the scope a toggle in one project would be indistinguishable from a toggle
/// in another and every orchestrator would react to it. With the scope each
/// orchestrator filters to `project=<its-own-name>` — matching the same
/// convention the heartbeat (`append_heartbeat_event`) and crash-recovery
/// lines already use.
pub fn append_zen_mode_event(project: &str, prev: &str, new: &str, source: &str) -> Result<()> {
    let ts = Utc::now().to_rfc3339();
    let project = sanitize_field(project);
    let prev = sanitize_reason(prev);
    let new = sanitize_reason(new);
    let source = sanitize_reason(source);
    append_event_line(&format!(
        "{ts} project={project} mode=zen {prev} -> {new} reason={source}"
    ))
}

/// Append `<rfc3339> zen-dryrun task=<id> action=<action> detail=<detail>`
/// to `~/.shelbi/events.log`. Emitted by `shelbi zen dry-run` for every
/// would-have decision it makes — distinct prefix so the activity feed
/// can render dry-run rows with their own visual tag and so `grep
/// zen-dryrun` over the log isolates a preview run from real activity.
///
/// `action` and `detail` collapse whitespace to underscores so the line
/// stays a single parseable record (same convention as `append_task_event`).
pub fn append_zen_dryrun_event(task_id: &str, action: &str, detail: &str) -> Result<()> {
    let ts = Utc::now().to_rfc3339();
    let task_id = sanitize_field(task_id);
    let action = sanitize_reason(action);
    let detail = sanitize_reason(detail);
    append_event_line(&format!(
        "{ts} zen-dryrun task={task_id} action={action} detail={detail}"
    ))
}

/// Append `<rfc3339> project=<name> heartbeat zen_eligible=<N>
/// idle_workspaces=<M>` to `~/.shelbi/events.log`. The hub-side poller emits
/// this on its configured `heartbeat` cadence (see
/// `shelbi_core::HeartbeatConfig`) so the orchestrator's `events tail --follow`
/// watch has a guaranteed recurring trigger even when the board is otherwise
/// silent. Heartbeats are filtered out of the human-facing activity feed by
/// default — they're a wake-up signal, not user-facing news.
///
/// The two trailing counts are computed fresh at emit time:
/// - `zen_eligible` — how many `backlog`-category tasks `shelbi zen scan`
///   would return right now (mechanical eligibility only).
/// - `idle_workspaces` — declared workspaces that can absorb a fresh dispatch:
///   those *not* holding a task whose workflow-resolved status category is
///   active or handoff. It is `N - K` (total workspaces minus occupied ones)
///   and agrees with `shelbi workspace list`; a `review`-tagged slot counts
///   like any other slot (busy while it serves a review task, idle when free).
///   Computed only off a *warm* board — a stale/cold read reuses the last warm
///   count rather than reporting a fresh, misleading full pool.
///
/// Together they're the safety net for a skipped post-merge scan: a heartbeat
/// with `zen_eligible > 0` and `idle_workspaces > 0` forces the orchestrator
/// back into the scan loop. The tokens are appended after the `heartbeat`
/// keyword so existing parsers that key off the leading `project=<name>
/// heartbeat` prefix keep working.
///
/// `zen` is `Some(..)` only while Zen Mode is On, in which case a `zen=on`
/// token is inserted right after `heartbeat` and a trailing reminder may be
/// appended per the [`ZenHeartbeatCue`] variant (the poller drives the two
/// re-injection cadences). When Zen is Off the caller passes `None` and the
/// line is byte-identical to the pre-Zen-pairing shape.
///
/// `disk_low_free_bytes` is `Some(free)` only when free space on the volume
/// holding the project's `work_dir` has dropped below the configured
/// threshold; it adds `disk_free_gib=<n> disk_low=true` to the structured
/// tokens. When disk is healthy or unknown the caller passes `None` and no
/// disk token is emitted — a heartbeat stays quiet above the threshold, so its
/// line shape is byte-identical to the pre-disk-warning form.
pub fn append_heartbeat_event(
    project: &str,
    zen_eligible: usize,
    idle_workspaces: usize,
    zen: Option<ZenHeartbeatCue>,
    disk_low_free_bytes: Option<u64>,
) -> Result<()> {
    let ts = Utc::now().to_rfc3339();
    let project = sanitize_field(project);
    // `zen=on` is emitted only when Zen Mode is On (the poller passes
    // `Some(..)` in that case). A Zen-off heartbeat carries no zen token at
    // all, so its line shape is byte-identical to the pre-Zen-pairing form.
    let zen_marker = if zen.is_some() { " zen=on" } else { "" };
    let mut line = format!(
        "{ts} project={project} heartbeat{zen_marker} zen_eligible={zen_eligible} idle_workspaces={idle_workspaces}"
    );
    // Low-disk warning: structured tokens, so the orchestrator's reaction rules
    // (and the activity feed) can key on `disk_low=true`. Appended before the
    // trailing ` — ` zen free text below. Omitted entirely when disk is healthy
    // or unprobeable, keeping the quiet-above-threshold line shape unchanged.
    if let Some(free) = disk_low_free_bytes {
        line.push_str(&format!(
            " disk_free_gib={} disk_low=true",
            format_gib(free)
        ));
    }
    // The reminder is trailing free text (introduced by ` — `) so it stays
    // human-readable for the orchestrator rather than underscore-folded; the
    // structured `key=value` tokens above are unaffected. `Plain` adds
    // nothing beyond `zen=on`.
    match zen {
        Some(ZenHeartbeatCue::Summary(summary)) => {
            // The summary is the first line of `zenmode.md` (already a single
            // line); collapse any stray whitespace so the record can't be
            // torn across lines.
            let summary = summary.split_whitespace().collect::<Vec<_>>().join(" ");
            if !summary.is_empty() {
                line.push_str(" — ");
                line.push_str(&summary);
            }
        }
        Some(ZenHeartbeatCue::Reread) => {
            line.push_str(" — re-read zenmode.md now to refresh Zen policy");
        }
        Some(ZenHeartbeatCue::Plain) | None => {}
    }
    append_event_line(&line)
}

/// Render a byte count as a one-decimal GiB string (e.g. `7.1`) for the
/// `disk_free_gib=` heartbeat token and `shelbi status`. One decimal is enough
/// precision to see a volume approaching full without a noisy long fraction.
pub fn format_gib(bytes: u64) -> String {
    let gib = bytes as f64 / (1024.0 * 1024.0 * 1024.0);
    format!("{gib:.1}")
}

/// Append `<rfc3339> project=<name> board rate-limited until=<rfc3339>
/// limit=<primary|secondary> remaining=<n|unknown> park=<reset|retry-after|backoff>`
/// to `~/.shelbi/events.log`. Emitted **once** per park — when a read 403/429
/// rate-limit response parks all board reads for a token — so the orchestrator
/// (and `shelbi events tail`) sees a single line explaining why the board
/// stopped advancing, instead of the thousand-per-hour 403 spam the un-parked
/// retry loop produced. `until` is when the park expires and board reads resume
/// serving live; `limit` is which GitHub limit tripped, `remaining` the quota
/// the refusing response reported, and `park` how `until` was chosen (the
/// window's reset, the server's `Retry-After`, or a short backoff).
pub fn append_board_rate_limited_event(
    project: &str,
    until_rfc3339: &str,
    limit: &str,
    remaining: Option<i64>,
    park: &str,
) -> Result<()> {
    let ts = Utc::now().to_rfc3339();
    let project = sanitize_field(project);
    let until = sanitize_field(until_rfc3339);
    let limit = sanitize_field(limit);
    let remaining = remaining.map_or_else(|| "unknown".to_string(), |r| r.to_string());
    let park = sanitize_field(park);
    append_event_line(&format!(
        "{ts} project={project} board rate-limited until={until} limit={limit} \
         remaining={remaining} park={park}"
    ))
}

/// Append `<rfc3339> project=<name> board unreachable until=<rfc3339>` to
/// `~/.shelbi/events.log`. Emitted **once** per park window — when a
/// connection-level `gh` failure (DNS/TCP/TLS the request never got past) trips
/// the read-path circuit breaker and parks all board reads for a token until the
/// (escalating) window expires — so the orchestrator (and `shelbi events tail`)
/// sees one line explaining why the board stopped advancing, instead of the
/// ~900/min `error connecting to` storm the un-parked retry loop produced. This
/// is the network-down sibling of [`append_board_rate_limited_event`]: that one
/// means the budget is exhausted (GitHub answered 403); this one means GitHub was
/// never reached at all.
pub fn append_board_unreachable_event(project: &str, until_rfc3339: &str) -> Result<()> {
    let ts = Utc::now().to_rfc3339();
    let project = sanitize_field(project);
    let until = sanitize_field(until_rfc3339);
    append_event_line(&format!(
        "{ts} project={project} board unreachable until={until}"
    ))
}

/// Reminder appended to a heartbeat line while Zen Mode is On. Off-mode
/// heartbeats pass `None` to [`append_heartbeat_event`] and carry no zen
/// tokens at all. The poller decides which variant to emit on two cadences
/// (see its `maybe_emit_heartbeat`): the one-line [`Summary`] roughly every
/// few heartbeats, the full [`Reread`] instruction roughly hourly, and
/// [`Plain`] (bare `zen=on`) on the ticks in between.
///
/// [`Summary`]: ZenHeartbeatCue::Summary
/// [`Reread`]: ZenHeartbeatCue::Reread
/// [`Plain`]: ZenHeartbeatCue::Plain
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ZenHeartbeatCue {
    /// Zen on, no extra reminder this tick — the line carries only `zen=on`.
    Plain,
    /// Append the one-line Zen summary (the first line of `zenmode.md`, read
    /// fresh) as a live reminder of what Zen means for this project.
    Summary(String),
    /// Append the instruction to re-read `zenmode.md` in full now — the
    /// deeper periodic refresh of Zen policy.
    Reread,
}

/// Append `<rfc3339> dispatch project=<project> task=<id> workspace=<name> status=<status> detail=<detail>`
/// to `~/.shelbi/events.log`. Use this to surface dispatch-time anomalies
/// (e.g. the initial prompt was pasted but Enter never landed) that aren't
/// state transitions but still need to show up in `shelbi events tail` so the
/// orchestrator (and the user) sees them at the moment they happen.
///
/// `project` scopes the line: `events.log` is hub-global and workspace names
/// (`alpha`, `bravo`, `review`, …) are unique only within a project, so every
/// reader that keys off a `dispatch` line — [`recent_dispatch_active`] — needs
/// the project to avoid colliding with a same-named workspace in another
/// project. (Lines written by older binaries carry no `project=`; the readers
/// fall back to workspace-only matching for those — see
/// [`recent_dispatch_active`].)
///
/// Detail is a single short token; whitespace folds to underscores so the
/// line stays parseable.
pub fn append_dispatch_event(
    project: &str,
    task_id: &str,
    workspace: &str,
    status: &str,
    detail: &str,
) -> Result<()> {
    let ts = Utc::now().to_rfc3339();
    let project = sanitize_field(project);
    let task_id = sanitize_field(task_id);
    let workspace = sanitize_field(workspace);
    let status = sanitize_reason(status);
    let detail = sanitize_reason(detail);
    append_event_line(&format!(
        "{ts} dispatch project={project} task={task_id} workspace={workspace} status={status} detail={detail}"
    ))
}

/// Bytes of the `events.log` tail scanned by [`recent_dispatch_active`].
/// Mirrors the window `zen_lifecycle::recent_config_self_heal` uses — enough
/// to span the last few seconds of dispatch chatter without slurping the
/// unbounded log.
const DISPATCH_ACTIVE_TAIL_BYTES: u64 = 64 * 1024;

/// The dispatch `status=` values that mean "a launch is in flight on this slot,
/// or just finished bringing it up" — as opposed to a failure status
/// (`stalled` / `stuck` / `sync-failed` / `branch-mismatch` / …) that left the
/// task put for a retry, or a bookkeeping status (`dev-resume` / `review-load`
/// / `active-gate` / …). [`recent_dispatch_active`] treats any of these as
/// authoritative over a momentary dead probe.
///
/// `message-channel` is the one that closes the spurious-resume race. The
/// dispatch path (`shelbi_orchestrator::workspace::deploy_and_spawn`) writes it
/// at the very start of a launch — *before* it kills the old pane and spawns the
/// new one — so it is already in the log by the time the stranded-slot sweep can
/// ever read the freshly launched window dead. `confirmed` / `unverified` come
/// later, once the pane is up, and are kept so a slot that confirmed a few beats
/// ago still reads active even after its `message-channel` scrolls past the
/// tail.
const DISPATCH_ACTIVE_STATUSES: [&str; 3] = ["message-channel", "confirmed", "unverified"];

/// Did a launch to `project`'s `workspace` reach the hub→pane message channel,
/// confirm its pane busy, or land unverified within the last `within` — any
/// `dispatch project=<project> workspace=<workspace> status=<s>` line whose
/// `<s>` is in [`DISPATCH_ACTIVE_STATUSES`]?
///
/// `events.log` is hub-global and workspace names are unique only within a
/// project (several projects share `alpha` / `bravo` / `review` / …), so the
/// match is on `(project, workspace)`: a launch to project B's `alpha` must not
/// read as "in flight" for project A's genuinely stranded `alpha`. A legacy
/// line from a pre-upgrade binary carries no `project=`; it is treated as a
/// match on the workspace alone (today's behavior), so an in-flight launch such
/// a binary logged still suppresses a spurious resume during the upgrade window.
///
/// The stranded-slot resume passes (`maybe_resume_stranded_dev_slots` and its
/// review cousin `maybe_resume_stranded_review_slots`) and the active-gate
/// dispatch guard (`gate_task_is_served`) use this as the authoritative "a
/// launch owns this slot right now" signal. Their own tmux liveness probe can
/// read a freshly launched window as dead for a beat, and on a `quit`+reopen the
/// slot has never been seen alive, so without this a pass would relaunch a pane
/// a dispatch is actively bringing up — a spurious `--continue` (dev) or a
/// second "you're being resumed" load (review) on top of a live session.
///
/// Matching `status=confirmed` alone was not enough: a launch takes several
/// seconds between seeding its prompt and confirming the pane busy, and the
/// misfiring sweep probes the window *during* that gap — it reads the pane dead
/// before the confirmation is ever written, so the confirmation it is looking
/// for does not exist yet (observed: a `status=confirmed` and the spurious
/// `dev-resume`/`review-resume` landing within the same millisecond, the
/// confirmation losing the race to the sweep's decision). `message-channel` is
/// written *first*, before the pane is even torn down, so it is reliably present
/// throughout that gap. Treating it as authoritative is what makes the guard
/// deterministic rather than a race it keeps losing.
///
/// Bounded by `within` so a stale signal from *before* a `quit`+reopen — whose
/// slot really is stranded and must still be resumed — is ignored. Best-effort:
/// `false` on any I/O error, a missing log, or an unrepresentable `within`.
pub fn recent_dispatch_active(project: &str, workspace: &str, within: Duration) -> bool {
    let Ok(within) = chrono::Duration::from_std(within) else {
        return false;
    };
    let Ok(read) = read_event_log_tail(DISPATCH_ACTIVE_TAIL_BYTES) else {
        return false;
    };
    let text = read.text();
    let proj = sanitize_field(project);
    let ws = sanitize_field(workspace);
    let cutoff = Utc::now() - within;
    for line in text.lines().rev() {
        let Some((ts_tok, body)) = line.split_once(' ') else {
            continue;
        };
        if !body.starts_with("dispatch ") {
            continue;
        }
        if event_field(body, "workspace") != Some(ws.as_str()) {
            continue;
        }
        // Scope to this project. A line that carries `project=` must match;
        // a legacy line without one (pre-upgrade binary) falls back to the
        // workspace-only match above, as today.
        if let Some(line_proj) = event_field(body, "project") {
            if line_proj != proj.as_str() {
                continue;
            }
        }
        let Some(status) = event_field(body, "status") else {
            continue;
        };
        if !DISPATCH_ACTIVE_STATUSES.contains(&status) {
            continue;
        }
        if let Ok(ts) = chrono::DateTime::parse_from_rfc3339(ts_tok) {
            if ts.with_timezone(&Utc) >= cutoff {
                return true;
            }
        }
    }
    false
}

/// Append `<rfc3339> review-slot-override task=<id> workspace=<ws> reason=<reason>`
/// to `~/.shelbi/events.log`. Emitted when a human overrides the review-slot
/// dispatch guard with `--force` on `shelbi task start` / `task assign`,
/// deliberately routing a normal dev task onto a `review`-tagged workspace.
///
/// Review slots exist only to load a handed-off branch and serve it for a human
/// (they're filled by the poller's review autoloader, never by direct
/// dispatch), so `task start`/`task assign` refuse them by default. The
/// `--force` escape hatch is legitimate but rare, and it puts a dev agent on a
/// slot the review path assumes is free — this line is the audit trail so
/// `/activity` and the orchestrator can see the deliberate override rather than
/// silently discovering a review slot occupied by dev work.
///
/// Task-scoped shape (no `project=`), unlike [`append_dispatch_event`] which
/// carries one; identifier fields (`task`, `workspace`) are pinned to the
/// strict [`sanitize_field`] allowlist and `reason` folds whitespace to
/// underscores so the record stays a single parseable line.
pub fn append_review_slot_override_event(
    task_id: &str,
    workspace: &str,
    reason: &str,
) -> Result<()> {
    let ts = Utc::now().to_rfc3339();
    let task_id = sanitize_field(task_id);
    let workspace = sanitize_field(workspace);
    let reason = sanitize_reason(reason);
    append_event_line(&format!(
        "{ts} review-slot-override task={task_id} workspace={workspace} reason={reason}"
    ))
}

/// The structured fields of a `review-ready` signal — the one event that tells
/// the orchestrator WHAT is in review and WHERE, emitted once a review
/// workspace's server is confirmed up for a loaded task. See
/// [`append_review_ready_event`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReviewReadyEvent<'a> {
    /// Project scope (`events.log` is hub-global — see [`append_workspace_event`]).
    pub project: &'a str,
    /// The task id now serving on the review slot.
    pub task_id: &'a str,
    /// The task's human title (from frontmatter).
    pub title: &'a str,
    /// The review workspace's name.
    pub workspace: &'a str,
    /// The review slot's agent session name (`<project>/ws/<slot>`), so the
    /// orchestrator jumps straight to it (`shelbi session snapshot <slot>` /
    /// `shelbi attach <slot>`) rather than rediscovering the slot. The
    /// session-backend name of the review workspace's agent, which the review
    /// interface's editor/diff helpers sit beside as `<project>/review/<slot>/<role>`.
    pub session: &'a str,
    /// The checked-out review worktree path, so the reviewer opens the exact
    /// tree rather than reverse-engineering it from `git worktree list`.
    pub worktree: &'a str,
    /// The review slot's served port, when the workspace boots a server.
    pub port: Option<u16>,
    /// The resolved reviewable URL, when the serve recipe declared one.
    pub url: Option<&'a str>,
    /// The review notes the reviewer should check (acceptance criteria /
    /// summary distilled from the task body). Free text — whitespace folds to
    /// underscores so the record stays a single parseable line.
    pub notes: &'a str,
}

/// Append the `review-ready` signal to `~/.shelbi/events.log`:
///
/// ```text
/// <rfc3339> review-ready project=<p> task=<id> workspace=<ws> state=serving session=<name> worktree=<path>[ port=<port>][ url=<url>] title=<title…> notes=<notes…>
/// ```
///
/// Emitted by the hub poller on the *edge* into the review slot's `serving`
/// sub-state — the moment its `ready:` probe first confirms the branch is up
/// for a loaded task. Distinct from the load-*start* `dispatch … status=review-load`
/// line: that fires when the branch is first claimed onto an idle slot (nothing
/// serving yet), whereas this fires only once the review is actually ready to
/// inspect. The poller's `serving` transition dedupe gates it to once per load,
/// so a slot that stays serving across ticks does not re-emit.
///
/// The leading `review-ready` keyword is the discriminator [`EventKind::from_body`]
/// keys on ([`EventKind::ReviewReady`]) so the line classifies as its own kind
/// rather than an ordinary task/workspace transition, even though it carries
/// `task=` / `workspace=` metadata. Identifier fields (`project`, `task`,
/// `workspace`) are pinned to the strict [`sanitize_field`] allowlist; the
/// location and free-text fields (`session`, `worktree`, `url`, `title`, `notes`)
/// fold whitespace to underscores via [`sanitize_reason`] so their `:` / `/`
/// separators survive while the line stays a single parseable record. `title`
/// and `notes` are length-bounded so one over-long task can't blow up the line.
pub fn append_review_ready_event(ev: &ReviewReadyEvent) -> Result<()> {
    let ts = Utc::now().to_rfc3339();
    let project = sanitize_field(ev.project);
    let task_id = sanitize_field(ev.task_id);
    let workspace = sanitize_field(ev.workspace);
    let session = sanitize_reason(ev.session);
    let worktree = sanitize_reason(ev.worktree);
    let title = sanitize_reason(&truncate_with_ellipsis(ev.title, REVIEW_READY_TITLE_BUDGET));
    let notes = sanitize_reason(&truncate_with_ellipsis(ev.notes, REVIEW_READY_NOTES_BUDGET));
    let mut line = format!(
        "{ts} review-ready project={project} task={task_id} workspace={workspace} \
         state=serving session={session} worktree={worktree}"
    );
    if let Some(port) = ev.port {
        line.push_str(&format!(" port={port}"));
    }
    if let Some(url) = ev.url {
        let url = sanitize_reason(url);
        if !url.is_empty() {
            line.push_str(&format!(" url={url}"));
        }
    }
    // `title` / `notes` trail the structured tokens so a consumer can key on the
    // fixed-position fields above without their free text shifting positions.
    line.push_str(&format!(" title={title} notes={notes}"));
    append_event_line(&line)
}

/// Char budget for the `title=` field of a `review-ready` line.
const REVIEW_READY_TITLE_BUDGET: usize = 120;
/// Char budget for the `notes=` field of a `review-ready` line — larger than
/// the title so a distilled acceptance-criteria summary survives, but still
/// bounded so one verbose task can't dominate the event stream.
const REVIEW_READY_NOTES_BUDGET: usize = 400;

/// Append `<rfc3339> send project=<project> workspace=<name> status=<status> detail=<detail>`
/// to `~/.shelbi/events.log`. Records the delivery verdict of a
/// `shelbi send` (verified pane-injection): `status=submitted` when the
/// worker's input consumed the text, `status=queued` when the pane was
/// mid-turn and the text is parked as claude's queued input, and
/// `status=unverified` when a custom runner received the split text/Enter
/// delivery but exposes no supported pane-verification capability. Finally,
/// `status=stuck` when no submission signal appeared even after the retry
/// Enter — the failure that used to be silent, leaving text sitting in the
/// input box until a human pressed Enter. The orchestrator reads this off
/// the events tail to react instead of assuming a send landed.
pub fn append_send_event(project: &str, workspace: &str, status: &str, detail: &str) -> Result<()> {
    let ts = Utc::now().to_rfc3339();
    let project = sanitize_field(project);
    let workspace = sanitize_field(workspace);
    let status = sanitize_reason(status);
    let detail = sanitize_reason(detail);
    append_event_line(&format!(
        "{ts} send project={project} workspace={workspace} status={status} detail={detail}"
    ))
}

/// Append `<rfc3339> send project=<project> workspace=<name> status=degraded
/// detail=<reason> integration=degraded fallback=paste delivery=<id>` to
/// `~/.shelbi/events.log`. Recorded when a send to an OpenCode pane couldn't
/// go through Shelbi's plugin (no ack, a rejected admission, an unwritable
/// inbox, or a plugin known to be silent) and was pasted into the pane
/// instead. The delivery's own verdict follows as a separate `send` line;
/// this one says the structured channel is down, so the fallback isn't
/// silent.
pub fn append_send_degraded_event(project: &str, workspace: &str, reason: &str, delivery: &str) -> Result<()> {
    let ts = Utc::now().to_rfc3339();
    let project = sanitize_field(project);
    let workspace = sanitize_field(workspace);
    let reason = sanitize_reason(reason);
    let delivery = sanitize_field(delivery);
    append_event_line(&format!(
        "{ts} send project={project} workspace={workspace} status=degraded detail={reason} \
         integration=degraded fallback=paste delivery={delivery}"
    ))
}

/// Append `<rfc3339> settings-selfheal workspace=<name> path=<path> detail=<detail>`
/// to `~/.shelbi/events.log`. Emitted when the launch/add path self-heals a
/// parseable but hook-less `settings.local.json` by additively merging Shelbi's
/// hook block in (case 4 of `wire_settings_local`), preserving every user key.
///
/// Only the self-heal WRITE records a line — the no-op wiring cases (writing an
/// absent file, refreshing a Shelbi-only file, or an already-merged file) stay
/// silent. Because the self-heal modifies a user-facing config file, the
/// presence of this line is the disclosure that such a write happened, matching
/// the project principle of never silently touching user config.
///
/// `path` is folded like a free-text reason (whitespace → `_`) so its `/`
/// separators survive; `workspace` is pinned to the strict identifier allowlist.
pub fn append_settings_selfheal_event(workspace: &str, path: &str, detail: &str) -> Result<()> {
    let ts = Utc::now().to_rfc3339();
    let workspace = sanitize_field(workspace);
    let path = sanitize_reason(path);
    let detail = sanitize_reason(detail);
    append_event_line(&format!(
        "{ts} settings-selfheal workspace={workspace} path={path} detail={detail}"
    ))
}

/// Append `<rfc3339> project=<project> workspace=<name> pane_alive=<bool> reason=<short>`
/// to `~/.shelbi/events.log`. Emitted by the `shelbi open --as-pane`
/// wrapper when its agent subprocess exits (any reason — clean exit,
/// signal, tmux teardown) so the orchestrator's reaction rules can fire
/// on a pane death.
///
/// The leading `project=<name>` scope is load-bearing: workspace names are
/// only unique within a project, and `events.log` is hub-global. Without the
/// scope, project B's `alpha` pane dying would emit `workspace=alpha
/// pane_alive=false` — which project A (whose own `alpha` is alive and
/// mid-task) would read off the shared tail as *its* alpha dying, spuriously
/// tripping the "pane died, surface to user" reaction rule. With the scope,
/// each orchestrator filters to `project=<its-own-name>` and ignores the
/// other project's death. This is the cross-project false-death bug.
///
/// `reason` is folded to a single short token (whitespace → underscores) so
/// the line stays parseable.
///
/// Phase 3 of the Worker → Orchestrator Communication feature: hub workers
/// emit pane_alive lines through the daemon socket so a single writer
/// (the daemon) owns the events.log file. The socket write is tried first
/// with one 500ms retry; on persistent failure (daemon down, socket gone)
/// the call falls back to a direct `O_APPEND` write to events.log —
/// POSIX guarantees atomicity for writes ≤ PIPE_BUF and the line is well
/// under that, so the degraded path is correct even with concurrent
/// appenders. The loss of single-writer property is the documented
/// degraded-mode tradeoff (see `Plans/worker-orchestrator-communication.md`
/// §3).
pub fn append_workspace_pane_event(
    project: &str,
    workspace: &str,
    alive: bool,
    reason: &str,
) -> Result<()> {
    let project = sanitize_field(project);
    let workspace = sanitize_field(workspace);
    let reason = sanitize_reason(reason);
    let body =
        format!("project={project} workspace={workspace} pane_alive={alive} reason={reason}");
    emit_event_body(&body)
}

/// The direct issue read the orphaned-slot reaper closed a session on, for
/// [`append_orphan_reaped_event`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrphanReapRead {
    /// The issue the session was launched on.
    pub issue: String,
    /// Where the issue was read from: `file_system`, `github`, `linear`.
    pub source: String,
    /// The status the read found, or `None` when the issue no longer exists.
    pub status: Option<String>,
    /// The workspace the issue is assigned to now.
    pub owner: Option<String>,
    /// How old that read was when the session was closed.
    pub read_age: std::time::Duration,
    /// How old the published board was, on a tracker that publishes one.
    pub index_age: Option<std::time::Duration>,
}

/// Append `<rfc3339> project=<project> workspace=<name> pane_alive=false reason=orphaned-slot-reaped
/// issue=<id> issue_status=<status|missing> issue_owner=<workspace|none> board_read=<source>
/// read_age_ms=<n> [index_age=<secs>s]` to `~/.shelbi/events.log`: the
/// [`append_workspace_pane_event`] line for a session the poller closed as
/// orphaned, with the read it relied on and how old that was. `index_age` is
/// the age of the published board that first suggested it.
pub fn append_orphan_reaped_event(project: &str, workspace: &str, read: &OrphanReapRead) -> Result<()> {
    let mut body = format!(
        "project={} workspace={} pane_alive=false reason=orphaned-slot-reaped issue={} issue_status={} \
         issue_owner={} board_read={} read_age_ms={}",
        sanitize_field(project),
        sanitize_field(workspace),
        sanitize_field(&read.issue),
        sanitize_field(read.status.as_deref().unwrap_or("missing")),
        sanitize_field(read.owner.as_deref().unwrap_or("none")),
        sanitize_field(&read.source),
        read.read_age.as_millis(),
    );
    if let Some(age) = read.index_age {
        body.push_str(&format!(" index_age={}s", age.as_secs()));
    }
    emit_event_body(&body)
}

/// Append `<rfc3339> project=<project> workspace=<name> orphan_reap=failed attempt=<n> retry_in=<secs>s reason=<short>`
/// to `~/.shelbi/events.log`. Emitted by the poller's orphaned-slot reaper when
/// its kill did not take (a remote session that survived the kill, or a machine
/// that could not confirm it) — the failure counterpart of
/// `pane_alive=false reason=orphaned-slot-reaped`. Deliberately NOT a
/// `pane_alive=` line: the slot is still live (or unknown), and a false death
/// would trip the orchestrator's pane-death rules and crash supervision. The
/// reaper backs off between attempts, so this fires once per attempt rather
/// than every poll.
///
/// `reason` is folded to a single token (whitespace → `_`) like every other
/// free-text field so the record stays parseable.
pub fn append_orphan_reap_failed_event(
    project: &str,
    workspace: &str,
    attempt: u32,
    retry_in_secs: u64,
    reason: &str,
) -> Result<()> {
    let project = sanitize_field(project);
    let workspace = sanitize_field(workspace);
    let reason = sanitize_reason(reason);
    let body = format!(
        "project={project} workspace={workspace} orphan_reap=failed attempt={attempt} retry_in={retry_in_secs}s reason={reason}"
    );
    emit_event_body(&body)
}

/// Append `<rfc3339> rebase task=<id> workspace=<name> branch=<branch> base=<base> status=<status> detail=<detail>`
/// to `~/.shelbi/events.log`. Emitted by the poller's ready-marker handoff
/// when it auto-rebases a workspace's branch onto the branch the work merges
/// into — so the user (and `shelbi events tail`) can see whether the rebase
/// succeeded, was a no-op (`up-to-date`), conflicted (`conflict`, worktree
/// returned to a clean pre-rebase state), or was skipped (`skipped`, e.g.
/// missing base branch ref or dirty worktree).
///
/// `base` names the *actual* base branch the rebase/ancestry check compared
/// against — the workflow's resolved `git.base_branch`, not always the repo
/// default — so a subtask flow's `feature/x` base is legible in the log
/// rather than being silently attributed to the default branch.
///
/// Detail is a single short token (short shas, conflict excerpt, or reason
/// snippet); whitespace folds to underscores so the line stays parseable.
pub fn append_rebase_event(
    task_id: &str,
    workspace: &str,
    branch: &str,
    base: &str,
    status: &str,
    detail: &str,
) -> Result<()> {
    let ts = Utc::now().to_rfc3339();
    let task_id = sanitize_field(task_id);
    let workspace = sanitize_field(workspace);
    let branch = sanitize_reason(branch);
    let base = sanitize_reason(base);
    let status = sanitize_reason(status);
    let detail = sanitize_reason(detail);
    append_event_line(&format!(
        "{ts} rebase task={task_id} workspace={workspace} branch={branch} base={base} status={status} detail={detail}"
    ))
}

/// Append `<rfc3339> push task=<id> workspace=<name> branch=<branch> status=<status> detail=<detail>`
/// to `~/.shelbi/events.log`. Emitted by the poller's ready-marker handoff
/// after it rebases a workspace's branch: the (possibly rewritten) local tip is
/// pushed to `origin` so the review / PR see the reconciled commit rather than
/// a stale pre-rework remote tip. `status` is `up-to-date`, `pushed`,
/// `force-pushed`, `failed`, or `blocked`; a `failed` (transient, retried) or
/// `blocked` (terminal — origin carries foreign commits a force would clobber,
/// or the retry cap was hit) push does not advance the handoff, so this line is
/// the trail explaining why a task didn't advance to review.
///
/// Same task-scoped shape (no leading `project=`) as [`append_rebase_event`];
/// whitespace in every field folds to underscores so the record stays a single
/// parseable line.
pub fn append_push_event(
    task_id: &str,
    workspace: &str,
    branch: &str,
    status: &str,
    detail: &str,
) -> Result<()> {
    let ts = Utc::now().to_rfc3339();
    let task_id = sanitize_field(task_id);
    let workspace = sanitize_field(workspace);
    let branch = sanitize_reason(branch);
    let status = sanitize_reason(status);
    let detail = sanitize_reason(detail);
    append_event_line(&format!(
        "{ts} push task={task_id} workspace={workspace} branch={branch} status={status} detail={detail}"
    ))
}

/// The tip Shelbi most recently put on `origin/<branch>`, reconstructed from the
/// [`append_push_event`] lines in `events.log` (the retained `.1` generation,
/// then the live file). Returns the abbreviated sha those lines carry, or
/// `None` when no handed-off push for `branch` is on record.
///
/// This is the handoff push's fallback provenance. The per-workspace
/// `shelbi-pushed-tip` sidecar is the primary record, but it lives in one
/// worktree, so a task bounced to a different workspace (or a sidecar written
/// before it kept one line per branch) has no entry; the hub-global log still
/// shows what Shelbi pushed. Only a successful push line counts
/// (`pushed` / `force-pushed` / `up-to-date`); a `failed` or `blocked` line left
/// origin unchanged.
pub fn last_pushed_tip_from_events(branch: &str) -> Result<Option<String>> {
    let read = read_event_log_retained()?;
    Ok(read
        .text()
        .lines()
        .rev()
        .find_map(|line| pushed_tip_from_push_line(line, branch)))
}

/// The abbreviated sha a handed-off `push` line for `branch` left on origin, or
/// `None` for any other line. `pushed` / `force-pushed` details read
/// `<ff|forced>_<from>..<sha>`; `up-to-date` reads `local=<sha>`.
fn pushed_tip_from_push_line(line: &str, branch: &str) -> Option<String> {
    let body = line.split_once(' ')?.1;
    if !body.starts_with("push ") || event_field(body, "branch")? != sanitize_reason(branch) {
        return None;
    }
    let detail = event_field(body, "detail")?;
    let sha = match event_field(body, "status")? {
        "pushed" | "force-pushed" => detail.rsplit_once("..")?.1,
        "up-to-date" => detail.strip_prefix("local=")?,
        _ => return None,
    };
    (sha.len() >= 7 && sha.chars().all(|c| c.is_ascii_hexdigit())).then(|| sha.to_string())
}

/// Append `<rfc3339> merge task=<id> workspace=<name> base=<base> status=<status> detail=<detail>`
/// to `~/.shelbi/events.log`. Emitted by the poller's ready-marker handoff for
/// a **handoff-less** workflow that auto-advances straight to a terminal status
/// along a `merge`-firing edge: the merge runs *before* the task is marked
/// done, and this line records whether it landed (`status=ok`) or failed
/// (`status=failed`, task left un-done for a retry / human).
///
/// `base` names the branch the merge integrated into (the workflow's resolved
/// `git.base_branch`), so a `status=failed` line points at exactly which
/// integration didn't happen instead of the merge silently no-oping while the
/// task shows done. Same task-scoped shape as [`append_push_event`] /
/// [`append_rebase_event`]; whitespace folds to underscores.
pub fn append_merge_event(
    task_id: &str,
    workspace: &str,
    base: &str,
    status: &str,
    detail: &str,
) -> Result<()> {
    let ts = Utc::now().to_rfc3339();
    let task_id = sanitize_field(task_id);
    let workspace = sanitize_field(workspace);
    let base = sanitize_reason(base);
    let status = sanitize_reason(status);
    let detail = sanitize_reason(detail);
    append_event_line(&format!(
        "{ts} merge task={task_id} workspace={workspace} base={base} status={status} detail={detail}"
    ))
}

/// The `reason=` token on a merge that failed because the branch could not be
/// rebased onto its merge target (see [`append_merge_conflict_event`]).
pub const MERGE_REBASE_CONFLICT_REASON: &str = "rebase_conflict";

/// Append `<rfc3339> merge task=<id> workspace=<name> base=<base> status=failed reason=rebase_conflict tip=<sha> detail=<detail>`
/// to `~/.shelbi/events.log`: the [`append_merge_event`] failure line for the
/// one failure a worker has to fix by hand. The branch no longer descends from
/// `base` (a sibling merged into the parent since the worker last rebased) and
/// rebasing it onto `base` conflicted. The explicit `reason=` lets the
/// orchestrator tell this apart from any other failed merge and from an
/// ordinary idle worker; `tip=` is the `origin/<base>` commit the branch has to
/// be rebased onto (`-` when it couldn't be read).
pub fn append_merge_conflict_event(
    task_id: &str,
    workspace: &str,
    base: &str,
    tip: Option<&str>,
    detail: &str,
) -> Result<()> {
    let ts = Utc::now().to_rfc3339();
    let task_id = sanitize_field(task_id);
    let workspace = sanitize_field(workspace);
    let base = sanitize_reason(base);
    let tip = sanitize_reason(tip.unwrap_or("-"));
    let detail = sanitize_reason(detail);
    append_event_line(&format!(
        "{ts} merge task={task_id} workspace={workspace} base={base} status=failed \
         reason={MERGE_REBASE_CONFLICT_REASON} tip={tip} detail={detail}"
    ))
}

/// Append a worktree-detach line to `~/.shelbi/events.log`. Emitted by the
/// poller's ready-marker handoff after it promotes a task: the finishing
/// worker's worktree is detached from the task branch so nothing holds it,
/// freeing the branch for the review checkout and the later merge /
/// `delete_branch`.
///
/// - success: `<rfc3339> worktree-detach task=<id> workspace=<name> detached-from=<branch> status=ok`
/// - failure: `<rfc3339> worktree-detach task=<id> workspace=<name> branch=<branch> status=failed reason=worktree-detach-failed detail=<detail>`
///
/// The failure line carries an explicit `reason=worktree-detach-failed` token so
/// a subsequent `already checked out` merge failure is traceable back to a
/// still-held branch rather than looking silent. Carries the same leading
/// `project=`-less shape as [`append_rebase_event`] (both are task-scoped, not
/// workspace-state lines); whitespace in every field folds to underscores so
/// the record stays a single parseable line.
pub fn append_worktree_detach_event(
    task_id: &str,
    workspace: &str,
    branch: &str,
    detached: bool,
    detail: &str,
) -> Result<()> {
    let ts = Utc::now().to_rfc3339();
    let task_id = sanitize_field(task_id);
    let workspace = sanitize_field(workspace);
    let branch = sanitize_reason(branch);
    let detail = sanitize_reason(detail);
    let line = if detached {
        format!(
            "{ts} worktree-detach task={task_id} workspace={workspace} detached-from={branch} status=ok"
        )
    } else {
        format!(
            "{ts} worktree-detach task={task_id} workspace={workspace} branch={branch} status=failed reason=worktree-detach-failed detail={detail}"
        )
    };
    append_event_line(&line)
}

/// Append a worktree-detach **skipped** line to `~/.shelbi/events.log`. Emitted
/// by the non-marker active→handoff detach
/// (`detach_workspace_worktree_if_handoff_safe`) when it deliberately leaves the
/// worktree attached because it still holds work that isn't safe to free: the
/// worktree has uncommitted user changes, or its branch is ahead of
/// `origin/<branch>`.
///
/// `<rfc3339> worktree-detach task=<id> workspace=<name> branch=<branch> status=skipped detail=<detail>`
///
/// Distinct from the `status=failed` line [`append_worktree_detach_event`]
/// emits: a skip is a safe, intentional no-op (the branch stays held on
/// purpose), not an error — but it is still recorded so a later `shelbi zen
/// probe` refusal over the still-held branch traces back here rather than
/// looking silent. Shares the task-scoped, `project=`-less shape of its sibling;
/// whitespace in every field folds to underscores so the record stays a single
/// parseable line.
pub fn append_worktree_detach_skipped_event(
    task_id: &str,
    workspace: &str,
    branch: &str,
    detail: &str,
) -> Result<()> {
    let ts = Utc::now().to_rfc3339();
    let task_id = sanitize_field(task_id);
    let workspace = sanitize_field(workspace);
    let branch = sanitize_reason(branch);
    let detail = sanitize_reason(detail);
    append_event_line(&format!(
        "{ts} worktree-detach task={task_id} workspace={workspace} branch={branch} status=skipped detail={detail}"
    ))
}

/// Append a ready-marker **deferral** line to `~/.shelbi/events.log`. Emitted by
/// the poller's ready-marker handoff when the task load fails with a *transient*
/// backend error (network blip, GitHub 403/rate-limit, timeout, malformed
/// response): rather than clearing the marker (which would strand a finished
/// task in-progress — the worker wrote its marker exactly once), the poller
/// leaves the marker in place to retry next tick and records the deferral here
/// so the signal isn't silently dropped. Written once per outage (deduped on the
/// `class` token via a sidecar in the worktree), not every tick.
///
/// `<rfc3339> marker-deferred task=<id> workspace=<name> reason=marker-deferred:<class>`
///
/// Carries the same task-scoped, `project=`-less shape as
/// [`append_worktree_detach_event`]; the `class` is a short internal token
/// (`http-403` / `timeout` / `malformed` / `network` / …) so a reader sees *why*
/// the promotion was deferred without the full error string. Both id fields are
/// pinned to the identifier allowlist so the line stays a single parseable
/// record.
pub fn append_marker_deferred_event(
    task_id: &str,
    workspace: &str,
    class: &str,
) -> Result<()> {
    let ts = Utc::now().to_rfc3339();
    let task_id = sanitize_field(task_id);
    let workspace = sanitize_field(workspace);
    let class = sanitize_field(class);
    append_event_line(&format!(
        "{ts} marker-deferred task={task_id} workspace={workspace} reason=marker-deferred:{class}"
    ))
}

/// Append a **ready-marker skipped** line to `~/.shelbi/events.log`. Emitted by
/// the poller's ready-marker handoff when it reads a `.shelbi/shelbi-ready`
/// marker it will NOT advance and instead clears — the task loaded fine but is
/// no longer `in_progress`-and-assigned-to-this-workspace (an out-of-band board
/// move / relabel / reassignment raced the worker's marker write), the task is
/// genuinely gone, or the workflow declares no handoff status and no merge edge.
///
/// This is the counterpart to [`append_marker_deferred_event`]: a deferral leaves
/// the marker in place to retry (a transient load error), whereas a skip clears
/// the marker (the signal is stale or unactionable). Both exist so a written
/// marker that doesn't move its task is never *silently* dropped — the reason a
/// handoff didn't happen is always on the event stream.
///
/// `<rfc3339> marker-skipped task=<id> workspace=<name> reason=marker-skipped:<reason>`
///
/// `reason` is a short internal token (`not-in-progress` / `task-gone` /
/// `no-forward-target`); same task-scoped, `project=`-less shape as
/// [`append_marker_deferred_event`], with both id fields pinned to the identifier
/// allowlist so the line stays a single parseable record.
pub fn append_marker_skipped_event(task_id: &str, workspace: &str, reason: &str) -> Result<()> {
    let ts = Utc::now().to_rfc3339();
    let task_id = sanitize_field(task_id);
    let workspace = sanitize_field(workspace);
    let reason = sanitize_field(reason);
    append_event_line(&format!(
        "{ts} marker-skipped task={task_id} workspace={workspace} reason=marker-skipped:{reason}"
    ))
}

/// Append a **transition-marker outcome** line to `~/.shelbi/events.log`. Emitted
/// by the poller when it reads an agent's `.shelbi/shelbi-transition` marker (a
/// gate's pass / reject / bounce verdict) and does not apply it. The agent wrote
/// the verdict exactly once and is finished, so this line is how the orchestrator
/// learns why a card is still sitting in a gate.
///
/// `<rfc3339> transition-marker project=<p> task=<id> workspace=<name> target=<raw> status=<status> reason=<reason>`
///
/// `status` says what happened to the marker: `refused` and `dropped` cleared it
/// (the workflow forbids the request, or it is stale or foreign), `deferred` kept
/// it to retry after a failed read or move. `reason` is a short internal token
/// (`edge-not-in-workflow` / `not-owned` / `task-gone` / `load-failed:http-403` /
/// ...).
///
/// Unlike the `marker-*` lines this carries `project=`: `shelbi events tail
/// --project <you>`, the orchestrator's follower, excludes any line without it.
/// `target` is whatever the agent wrote, so every field is pinned to the
/// identifier allowlist to keep the line a single parseable record.
pub fn append_transition_marker_event(
    project: &str,
    task_id: &str,
    workspace: &str,
    target: &str,
    status: &str,
    reason: &str,
) -> Result<()> {
    let ts = Utc::now().to_rfc3339();
    let project = sanitize_field(project);
    let task_id = sanitize_field(task_id);
    let workspace = sanitize_field(workspace);
    let target = sanitize_field(target);
    let status = sanitize_field(status);
    let reason = sanitize_field(reason);
    append_event_line(&format!(
        "{ts} transition-marker project={project} task={task_id} workspace={workspace} target={target} status={status} reason={reason}"
    ))
}

/// Append a **result** line to `~/.shelbi/events.log`: what the hub did with
/// the written result an issue on a result workflow handed off
/// (`Plans/standalone-project-workflows.md` §2).
///
/// `<rfc3339> result project=<p> task=<id> workspace=<name> status=<status>[ round=<n>][ outcome=<o>][ reason=<reason>]`
///
/// `status` is one of:
/// - `saved`: round `round` was saved (and the card moves on);
/// - `refused`: the handoff was refused (`reason=no-result`,
///   `unexpected-changes` or `invalid-result`), the card stays and the worker
///   was told;
/// - `needs-attention`: a result that didn't succeed on a workflow with no
///   review status, so the card stays in progress for the orchestrator;
/// - `comment-posted` / `comment-failed`: posting round `round` to the
///   issue's tracker (a failure is retried later and never blocks anything);
/// - `comment-abandoned`: posting it failed too many times and won't be tried
///   again. `reason` has the last error; the saved result is untouched.
///
/// Carries `project=` so the orchestrator's follower sees it.
#[allow(clippy::too_many_arguments)]
pub fn append_result_event(
    project: &str,
    task_id: &str,
    workspace: &str,
    status: &str,
    round: Option<u32>,
    outcome: Option<&str>,
    reason: Option<&str>,
) -> Result<()> {
    let ts = Utc::now().to_rfc3339();
    let project = sanitize_field(project);
    let task_id = sanitize_field(task_id);
    let workspace = sanitize_field(workspace);
    let status = sanitize_field(status);
    let round = round.map(|n| format!(" round={n}")).unwrap_or_default();
    let outcome = outcome
        .map(|o| format!(" outcome={}", sanitize_field(o)))
        .unwrap_or_default();
    let reason = reason
        .map(|r| format!(" reason={}", sanitize_reason(r)))
        .unwrap_or_default();
    append_event_line(&format!(
        "{ts} result project={project} task={task_id} workspace={workspace} status={status}{round}{outcome}{reason}"
    ))
}

/// Append which conversation a worker's launch runs in to
/// `~/.shelbi/events.log`:
///
/// ```text
/// <rfc3339> session project=<p> task=<id> workspace=<name> runner=<kind> status=<status> reason=<why>
/// ```
///
/// `status` is `fresh` (a new conversation), `resumed` (the task's own one, by
/// id) or `unresumable` (it should have come back and couldn't by id).
pub fn append_session_event(
    project: &str,
    task_id: &str,
    workspace: &str,
    runner: shelbi_core::RunnerKind,
    status: &str,
    reason: &str,
) -> Result<()> {
    append_event_line(&format!(
        "{} session project={} task={} workspace={} runner={} status={} reason={}",
        Utc::now().to_rfc3339(),
        sanitize_field(project),
        sanitize_field(task_id),
        sanitize_field(workspace),
        runner.as_str(),
        sanitize_field(status),
        sanitize_reason(reason),
    ))
}

/// [`append_session_event`] for a launch of the project's orchestrator, which has
/// no task:
///
/// ```text
/// <rfc3339> session project=<p> workspace=orchestrator runner=<kind> status=<status> reason=<why>
/// ```
pub fn append_orchestrator_session_event(
    project: &str,
    runner: shelbi_core::RunnerKind,
    status: &str,
    reason: &str,
) -> Result<()> {
    append_event_line(&format!(
        "{} session project={} workspace=orchestrator runner={} status={} reason={}",
        Utc::now().to_rfc3339(),
        sanitize_field(project),
        runner.as_str(),
        sanitize_field(status),
        sanitize_reason(reason),
    ))
}

/// Append a **ready-handoff transition-action failure** line to
/// `~/.shelbi/events.log`. Emitted by the poller's ready-marker handoff when a
/// review edge's action (`push_branch` / `open_pr`) errors: the card is left in
/// `in_progress` with the marker in place to retry next tick, and this line is
/// the visible trail explaining why it didn't advance — so a flaky push that
/// short-circuits `open_pr` can never silently strand a review card with no PR.
///
/// `<rfc3339> handoff-action-failed task=<id> workspace=<name> action=<action> status=failed detail=<detail>`
///
/// `action` is the failing action's wire name (`push_branch`, `open_pr`, …) or
/// `unknown` when the failure wasn't a named git action. Same task-scoped,
/// `project=`-less shape as [`append_push_event`] / [`append_marker_deferred_event`];
/// whitespace in every field folds to underscores so the record stays a single
/// parseable line.
pub fn append_handoff_action_failed_event(
    task_id: &str,
    workspace: &str,
    action: &str,
    detail: &str,
) -> Result<()> {
    let ts = Utc::now().to_rfc3339();
    let task_id = sanitize_field(task_id);
    let workspace = sanitize_field(workspace);
    let action = sanitize_field(action);
    let detail = sanitize_reason(detail);
    append_event_line(&format!(
        "{ts} handoff-action-failed task={task_id} workspace={workspace} action={action} status=failed detail={detail}"
    ))
}

/// Append a **ready-handoff refusal** line to `~/.shelbi/events.log`. Emitted by
/// the poller's ready-marker handoff when the pre-push worktree check refuses to
/// turn a ready marker into a handoff — the worker wrote the marker with
/// uncommitted work (`reason=uncommitted-changes`, with `files=<n>` naming how
/// many user-authored changes remain) or on a branch with no commits ahead of
/// its base (`reason=no-commits-ahead`, an empty branch that would open a no-op
/// PR / loop on `open_pr`). The card is left in its active status with the marker
/// in place so the handoff auto-proceeds once the worker commits; this line is
/// the visible trail (for the orchestrator and a human) explaining the refusal.
///
/// `<rfc3339> handoff task=<id> workspace=<name> branch=<branch> status=refused reason=<reason>[ files=<n>]`
///
/// `files` is included only for `uncommitted-changes`. Same task-scoped,
/// `project=`-less shape as [`append_push_event`] / [`append_handoff_action_failed_event`];
/// whitespace in every field folds to underscores so the record stays a single
/// parseable line.
pub fn append_handoff_refused_event(
    task_id: &str,
    workspace: &str,
    branch: &str,
    reason: &str,
    files: Option<usize>,
) -> Result<()> {
    let ts = Utc::now().to_rfc3339();
    let task_id = sanitize_field(task_id);
    let workspace = sanitize_field(workspace);
    let branch = sanitize_reason(branch);
    let reason = sanitize_field(reason);
    let files = files
        .map(|n| format!(" files={n}"))
        .unwrap_or_default();
    append_event_line(&format!(
        "{ts} handoff task={task_id} workspace={workspace} branch={branch} status=refused reason={reason}{files}"
    ))
}

/// Append `<rfc3339> <body>` to `~/.shelbi/events.log`. Used by the hub
/// daemon (`shelbi daemon`) for `event`-verb messages received over the
/// Unix socket — the worker hands us a pre-formatted body line (e.g.
/// `workspace=delta pane_alive=false reason=signal:SIGHUP`) and the daemon
/// is the single authority on the timestamp prefix so ordering matches the
/// arrival order, not the worker's clock.
///
/// `body` must not contain a newline — the line shape is one event per
/// line and an embedded `\n` would inject a second (likely malformed)
/// record. Callers should reject newlines before calling this.
pub fn append_external_event(body: &str) -> Result<()> {
    let ts = Utc::now().to_rfc3339();
    append_event_line(&format!("{ts} {body}"))
}

/// How long to wait for the daemon to read our line before giving up on
/// a single send attempt. The daemon's `handle_client` is one-line-per-
/// connection in steady state and the writes are tiny — this is generous
/// for a healthy daemon and short enough that a wedged one doesn't stall
/// pane teardown.
const SOCKET_EMIT_WRITE_TIMEOUT: Duration = Duration::from_millis(500);

/// Single retry delay between the first and second socket attempt. Matches
/// the agent-instructions guidance (one retry after 500ms) so the hub-side
/// emit path behaves the same as the agent's shell-out — keeps debugging
/// across emit sites uniform.
const SOCKET_EMIT_RETRY_DELAY: Duration = Duration::from_millis(500);

/// The ack line the daemon writes back on the same connection after it
/// has successfully processed one inbound frame. Shared between the
/// daemon (writer) and every socket client (reader): a client that reads
/// this before reporting success gets a real delivery guarantee — a
/// daemon killed between `accept()` and dispatch never acks, so the
/// client-side file fallback fires instead of the event silently
/// vanishing. Shell clients see a literal `ok` echoed by `nc`.
pub const DAEMON_ACK: &[u8] = b"ok\n";

/// How long to wait for the daemon's [`DAEMON_ACK`] after our write.
/// Longer than the write timeout because the daemon does real IO
/// (events.log append) before acking; still short enough that a wedged
/// daemon doesn't stall pane teardown beyond the retry budget.
const SOCKET_EMIT_ACK_TIMEOUT: Duration = Duration::from_secs(2);

/// Emit a pre-formatted event body, preferring the hub daemon socket and
/// falling back to a direct `O_APPEND` write of the timestamped line to
/// `events.log` if the socket is unreachable.
///
/// **Preferred path:** open `hub_socket_path()`, send one
/// `{"verb":"event","line":"<body>"}` line, then wait for the daemon's
/// [`DAEMON_ACK`] confirming the append happened. The daemon prepends
/// the timestamp and appends the line — same shape we'd produce locally.
/// On `ConnectionRefused` / `NotFound` (or any other write error) we wait
/// 500ms and retry once. If both attempts fail the **degraded-mode
/// fallback** writes the timestamped line directly to events.log; we
/// lose the single-writer property but the line still lands and any
/// downstream tail keeps working. This is the hub-side mirror of the
/// fallback paragraph in the developer agent instructions.
///
/// `body` is the trailing portion that lands after `<rfc3339> `; callers
/// have already sanitized whitespace. Embedded newlines would tear the
/// record, so we reject them up front — the daemon rejects them too.
pub fn emit_event_body(body: &str) -> Result<()> {
    emit_event_body_with(body, &std::thread::sleep)
}

/// [`emit_event_body`] with the retry wait injected, so a test can see
/// whether the retry was taken without timing it.
fn emit_event_body_with(body: &str, sleep: &dyn Fn(Duration)) -> Result<()> {
    if body.contains('\n') || body.contains('\r') {
        return Err(shelbi_core::Error::Other(
            "emit_event_body: body may not contain newlines".into(),
        ));
    }
    let sock = crate::hub_socket_path()?;
    match try_emit_via_socket(&sock, body) {
        Ok(()) => return Ok(()),
        // Windows' AF_UNIX doesn't report a missing socket file as NotFound,
        // so check for the file itself there.
        Err(e) if !should_retry(&e) || (cfg!(windows) && !sock.exists()) => {
            // No socket file at all (NotFound) — daemon isn't installed
            // or hasn't been started yet. Skip the retry sleep entirely;
            // 500ms isn't going to summon a daemon and the pane teardown
            // path doesn't want to wait on it.
        }
        Err(_) => {
            sleep(SOCKET_EMIT_RETRY_DELAY);
            if try_emit_via_socket(&sock, body).is_ok() {
                return Ok(());
            }
        }
    }
    // Degraded-mode fallback: the daemon is down or the socket is gone.
    // POSIX guarantees writes ≤ PIPE_BUF are atomic under O_APPEND, so
    // concurrent appenders still interleave whole lines.
    append_external_event(body)
}

/// True for socket errors that might be transient (daemon momentarily not
/// reading, accept-queue full, etc.) — worth one 500ms retry. `NotFound`
/// is excluded: if the socket file doesn't exist, no daemon will be
/// listening to it in 500ms either.
fn should_retry(err: &std::io::Error) -> bool {
    !matches!(err.kind(), std::io::ErrorKind::NotFound)
}

/// One socket attempt: connect → send one JSON line → half-close → read
/// the daemon's [`DAEMON_ACK`]. Returns the underlying IO error on any
/// step so the caller can decide whether to retry, fall back, or
/// surface. Write timeout is short on purpose — the daemon's hot path
/// is tiny.
///
/// The ack read is what makes this a delivery guarantee rather than a
/// hope: a kernel-buffered `write_all` succeeds even against a daemon
/// that's already exiting, so before the ack existed a SIGTERM'd daemon
/// could eat the event *and* convince us not to fall back. No ack (EOF,
/// timeout, wrong bytes) → error → the caller's file fallback fires.
/// Worst case is a duplicated event (daemon appended, then died before
/// acking) — strictly better than a lost one.
fn try_emit_via_socket(sock: &std::path::Path, body: &str) -> std::io::Result<()> {
    let mut stream = UnixStream::connect(sock)?;
    let _ = stream.set_write_timeout(Some(SOCKET_EMIT_WRITE_TIMEOUT));
    let msg = serde_json::json!({
        "verb": "event",
        "line": body,
    });
    let mut payload = serde_json::to_vec(&msg)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    payload.push(b'\n');
    stream.write_all(&payload)?;
    // Half-close on our side so the daemon sees EOF on the read loop —
    // it's done with this connection after one line. The read side stays
    // open for the ack.
    let _ = stream.shutdown(std::net::Shutdown::Write);
    let _ = stream.set_read_timeout(Some(SOCKET_EMIT_ACK_TIMEOUT));
    // Stable daemons answer event frames with a bare ack. The shared reader
    // also tolerates the briefly-shipped server-first hello so upgrades can
    // still communicate with and restart that interim daemon.
    crate::hub_version::read_daemon_ack(&stream)
}

/// Open `events.log` with O_APPEND and write one terminated line in a
/// single `write_all` call. POSIX guarantees that writes <= PIPE_BUF
/// (4096B) under O_APPEND are atomic relative to other appenders, so
/// concurrent writes from the CLI and the poller interleave whole lines
/// rather than tearing. We must hand the kernel one finished buffer —
/// `writeln!(f, …)` would split the line into separate `write` syscalls
/// per format fragment, which the OS is free to interleave.
fn append_event_line(line: &str) -> Result<()> {
    // Last-line defense against record injection: an embedded newline (from
    // an unsanitized interpolated field) would split one logical event into
    // two physical lines, the second of which a downstream parser reads as a
    // forged record. Every `append_*` helper sanitizes its fields, but this
    // shared sink rejects the tear outright so a future caller that forgets
    // can't punch a hole. Mirrors the guard `emit_event_body` already applies.
    if line.contains('\n') || line.contains('\r') {
        return Err(shelbi_core::Error::Other(
            "append_event_line: line may not contain newlines".into(),
        ));
    }
    let path = events_log_path()?;
    if let Some(parent) = path.parent() {
        ensure_dir(parent)?;
    }
    // Lines naming the consumers a rotation just cost history. They go in the
    // new generation ahead of the line that triggered it, under the same lock:
    // appending them separately would re-enter this lock and deadlock.
    let mut loss_lines = Vec::new();
    {
        let _lock = acquire_file_lock(&event_log_lock_path(&path))?;
        match load_event_log_index(&path) {
            Ok(mut index) => {
                match maybe_rotate_events_log(&path, EVENTS_LOG_MAX_BYTES, &mut index) {
                    Ok(losses) => {
                        let ts = Utc::now().to_rfc3339();
                        loss_lines = losses
                            .unwrap_or_default()
                            .iter()
                            .map(|loss| loss.log_line(&ts, index.earliest()))
                            .collect();
                    }
                    Err(EventLogRotationFailure::BeforeRename(error)) => {
                        tracing::warn!(
                            %error,
                            path = %path.display(),
                            "event-log rotation preparation failed; appending without rotation"
                        );
                    }
                    Err(EventLogRotationFailure::AfterRename(error)) => {
                        return Err(shelbi_core::Error::Other(format!(
                            "event-log rotation failed after renaming current data; recovery is required before append: {error}"
                        )));
                    }
                }
            }
            Err(error) if pending_rotation_is_post_rename_or_ambiguous(&path) => {
                return Err(shelbi_core::Error::Other(format!(
                    "event-log bookkeeping failed with a pending post-rename rotation; refusing an ambiguous append: {error}"
                )));
            }
            Err(error) => {
                tracing::warn!(
                    %error,
                    path = %path.display(),
                    "event-log bookkeeping unavailable; appending without rotation"
                );
            }
        }
        let mut buf = String::with_capacity(line.len() + 1);
        for loss_line in &loss_lines {
            buf.push_str(loss_line);
            buf.push('\n');
        }
        buf.push_str(line);
        buf.push('\n');
        let mut f = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .map_err(|e| shelbi_core::Error::Io(crate::annotate_io_error(&path, e)))?;
        f.write_all(buf.as_bytes())
            .map_err(|e| shelbi_core::Error::Io(crate::annotate_io_error(&path, e)))?;
    }
    for loss_line in &loss_lines {
        deliver_event_envelope(&EventEnvelope::from_log_line(loss_line));
    }
    deliver_event_envelope(&EventEnvelope::from_log_line(line));
    Ok(())
}

fn is_permission_denied(err: &shelbi_core::Error) -> bool {
    matches!(err, shelbi_core::Error::Io(e) if e.kind() == std::io::ErrorKind::PermissionDenied)
}

fn deliver_event_envelope(envelope: &EventEnvelope) {
    let Some(sock) = std::env::var_os(ORCH_EVENT_CALLBACK_SOCK_ENV) else {
        return;
    };
    let payload = match serde_json::to_vec(envelope) {
        Ok(mut bytes) => {
            bytes.push(b'\n');
            bytes
        }
        Err(e) => {
            tracing::warn!(error = %e, "failed to serialize event envelope");
            return;
        }
    };
    match UnixStream::connect(PathBuf::from(sock)).and_then(|mut stream| {
        let _ = stream.set_write_timeout(Some(Duration::from_millis(100)));
        stream.write_all(&payload)
    }) {
        Ok(()) => {}
        Err(e) => {
            tracing::debug!(
                error = %e,
                "orchestrator event callback unavailable; durable events.log remains the fallback",
            );
        }
    }
}

/// Size ceiling for `events.log` before an append rotates it. The log is
/// append-only and otherwise grows without bound; rotating at ~8 MiB
/// bounds disk use and keeps the tail-scan readers cheap (the CLI's
/// crash-recovery check reads only the last 64 KiB — see
/// `commands::status`). One `.1` generation is kept; older history is
/// dropped on the next rotation.
const EVENTS_LOG_MAX_BYTES: u64 = 8 * 1024 * 1024;

/// How far past the size limit a live consumer can hold rotation back, as a
/// multiple of the limit. At this size rotation proceeds anyway and logs who
/// lost data: one stuck consumer must not grow the log, and slow every whole-log
/// reader, for every project on the hub.
const EVENTS_LOG_CEILING_FACTOR: u64 = 4;

/// How long after its last ack a project's cursor still holds rotation back.
/// An orchestrator that is running drains constantly, so a week of silence means
/// nobody is coming back soon, and if they do the cursor resynchronizes.
const EVENT_CURSOR_ACTIVE_WINDOW: Duration = Duration::from_secs(7 * 24 * 60 * 60);

fn events_log_ceiling(max_bytes: u64) -> u64 {
    max_bytes.saturating_mul(EVENTS_LOG_CEILING_FACTOR)
}

#[derive(Debug)]
enum EventLogRotationFailure {
    /// No rename completed, so the current file is still safe to append.
    BeforeRename(shelbi_core::Error),
    /// The current file moved to `.1`; callers must recover before appending
    /// instead of guessing which generation owns the next logical offset.
    AfterRename(shelbi_core::Error),
}

/// A failed bookkeeping load is normally safe to bypass because no rename
/// was attempted by the current append. With a pending journal, bypass is
/// safe only when the current file still has the journaled source identity;
/// a missing, replaced, or uninspectable source may be post-rename.
fn pending_rotation_is_post_rename_or_ambiguous(path: &Path) -> bool {
    let journal_path = event_log_rotation_path(path);
    let text = match fs::read_to_string(&journal_path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return false,
        Err(_) => return true,
    };
    let rotation: EventLogRotation = match serde_json::from_str(&text) {
        Ok(rotation) => rotation,
        Err(_) if malformed_journal_is_definitely_pre_rename(path) => {
            if let Err(error) = fs::remove_file(&journal_path) {
                if error.kind() != std::io::ErrorKind::NotFound {
                    tracing::warn!(
                        %error,
                        path = %journal_path.display(),
                        "malformed pre-rename event-log journal cleanup failed"
                    );
                }
            }
            return false;
        }
        Err(_) => return true,
    };
    match fs::metadata(path) {
        Ok(metadata) => !metadata_is_pre_rename_source(path, &metadata, &rotation),
        Err(_) => true,
    }
}

/// A malformed journal has lost the source inode needed for exact recovery.
/// It is still positively pre-rename when current remains over the rotation
/// threshold and the retained generation still matches the persisted index:
/// the rename would have replaced that retained file (or created it for the
/// first generation). Any other shape remains ambiguous and fails closed.
fn malformed_journal_is_definitely_pre_rename(path: &Path) -> bool {
    let current = match fs::metadata(path) {
        Ok(metadata) if metadata.len() >= EVENTS_LOG_MAX_BYTES => metadata,
        _ => return false,
    };
    let index = match fs::read_to_string(event_log_index_path(path))
        .ok()
        .and_then(|text| serde_json::from_str::<EventLogIndex>(&text).ok())
    {
        Some(index) if index.version == EVENT_LOG_INDEX_VERSION => index,
        _ => return false,
    };
    let rotated = path.with_extension("log.1");
    (match index.previous_base {
        None => rotated.try_exists().ok() == Some(false),
        Some(previous_base) => index
            .current_base
            .checked_sub(previous_base)
            .and_then(|expected_len| {
                fs::metadata(rotated)
                    .ok()
                    .map(|metadata| metadata.len() == expected_len)
            })
            .unwrap_or(false),
    }) && current.is_file()
}

/// Why a project's cursor does or doesn't count toward holding rotation back.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CursorLiveness {
    /// Registered and acked within [`EVENT_CURSOR_ACTIVE_WINDOW`]: holds rotation.
    Active,
    /// Registered, but silent past the window.
    Idle,
    /// A leftover directory with no project registration behind it.
    Unregistered,
}

/// A project cursor still inside (or behind) the previous generation.
#[derive(Debug, Clone)]
struct LaggingCursor {
    project: String,
    /// `None` when the file doesn't parse.
    cursor: Option<u64>,
    last_ack: Option<SystemTime>,
    liveness: CursorLiveness,
}

/// A consumer a rotation just cost history, as the event line names it.
#[derive(Debug, Clone)]
struct ConsumerLoss {
    project: String,
    cursor: Option<u64>,
    liveness: CursorLiveness,
    /// Unread bytes the rotation discarded; `None` for an unreadable cursor.
    lost_bytes: Option<u64>,
}

impl ConsumerLoss {
    /// `<rfc3339> project=<p> event-log data-lost reason=<why> cursor=<c>
    /// earliest=<e> [lost_bytes=<n>]`, project-scoped so the consumer that lost
    /// the data sees it in its own feed when it next drains.
    fn log_line(&self, ts: &str, earliest: u64) -> String {
        let reason = match self.liveness {
            CursorLiveness::Active => "ceiling",
            CursorLiveness::Idle => "idle",
            CursorLiveness::Unregistered => "unregistered",
        };
        let project = sanitize_field(&self.project);
        let cursor = self
            .cursor
            .map_or_else(|| "malformed".to_string(), |cursor| cursor.to_string());
        let lost = self
            .lost_bytes
            .map_or_else(String::new, |bytes| format!(" lost_bytes={bytes}"));
        format!(
            "{ts} project={project} event-log data-lost reason={reason} \
             cursor={cursor} earliest={earliest}{lost}"
        )
    }
}

/// Every project cursor below `current_base`, classified. A cursor at or past it
/// needs nothing from `.1`, and a project with no cursor has never consumed.
fn lagging_event_cursors(current_base: u64) -> Result<Vec<LaggingCursor>> {
    let dir = projects_dir()?;
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(shelbi_core::Error::Io(e)),
    };
    let now = SystemTime::now();
    let mut lagging = Vec::new();
    for entry in entries {
        let entry = entry.map_err(shelbi_core::Error::Io)?;
        if !entry.file_type().map_err(shelbi_core::Error::Io)?.is_dir() {
            continue;
        }
        let cursor_path = entry.path().join("event-cursor");
        let text = match fs::read_to_string(&cursor_path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(shelbi_core::Error::Io(e)),
        };
        let cursor = text.trim().parse::<u64>().ok();
        if cursor.is_some_and(|cursor| cursor >= current_base) {
            continue;
        }
        let project = entry.file_name().to_string_lossy().into_owned();
        let last_ack = fs::metadata(&cursor_path).and_then(|m| m.modified()).ok();
        let liveness = if !crate::has_project_registration(&project).unwrap_or(false) {
            CursorLiveness::Unregistered
        } else if last_ack
            .and_then(|at| now.duration_since(at).ok())
            .is_some_and(|age| age > EVENT_CURSOR_ACTIVE_WINDOW)
        {
            CursorLiveness::Idle
        } else {
            // An unreadable or future mtime can't prove the consumer is gone.
            CursorLiveness::Active
        };
        lagging.push(LaggingCursor {
            project,
            cursor,
            last_ack,
            liveness,
        });
    }
    lagging.sort_by(|a, b| a.project.cmp(&b.project));
    Ok(lagging)
}

/// Who loses data if `.1` is replaced now. A live consumer is always named. An
/// idle or unregistered one is named only the first time it loses readable
/// bytes: once its cursor is below `previous_base` it has nothing left to lose,
/// and repeating it at every rotation would only be noise.
fn rotation_losses(
    lagging: Vec<LaggingCursor>,
    previous_base: u64,
    current_base: u64,
) -> Vec<ConsumerLoss> {
    lagging
        .into_iter()
        .filter(|lag| {
            lag.liveness == CursorLiveness::Active
                || lag.cursor.is_some_and(|cursor| cursor >= previous_base)
        })
        .map(|lag| ConsumerLoss {
            lost_bytes: lag
                .cursor
                .map(|cursor| current_base - cursor.max(previous_base)),
            project: lag.project,
            cursor: lag.cursor,
            liveness: lag.liveness,
        })
        .collect()
}

/// A project cursor holding rotation back, for `shelbi doctor`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EventLogBlocker {
    pub project: String,
    /// `None` when the cursor file doesn't parse.
    pub cursor: Option<u64>,
    /// Unread bytes the cursor still needs from the previous generation.
    pub behind: Option<u64>,
    pub last_ack: Option<DateTime<Utc>>,
}

/// Where `events.log` stands against its rotation limits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EventLogRotationStatus {
    pub len: u64,
    pub limit: u64,
    /// Size at which rotation proceeds despite [`Self::blockers`].
    pub ceiling: u64,
    /// Live consumers that still need the previous generation.
    pub blockers: Vec<EventLogBlocker>,
}

impl EventLogRotationStatus {
    /// Over the limit and not rotating, because of [`Self::blockers`].
    pub fn deferred(&self) -> bool {
        self.len >= self.limit && !self.blockers.is_empty()
    }
}

/// Report the log's size against its limits and which projects are blocking
/// rotation, using the same rule the append path does.
pub fn event_log_rotation_status() -> Result<EventLogRotationStatus> {
    let path = events_log_path()?;
    let _lock = lock_event_log_for_read(&path)?;
    let index = load_event_log_index(&path)?;
    let len = match fs::metadata(&path) {
        Ok(metadata) => metadata.len(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => 0,
        Err(e) => return Err(shelbi_core::Error::Io(e)),
    };
    // With no `.1` yet there is nothing to protect, so nothing can block.
    let blockers = match index.previous_base {
        None => Vec::new(),
        Some(_) => lagging_event_cursors(index.current_base)?
            .into_iter()
            .filter(|lag| lag.liveness == CursorLiveness::Active)
            .map(|lag| EventLogBlocker {
                behind: lag
                    .cursor
                    .map(|cursor| index.current_base.saturating_sub(cursor)),
                project: lag.project,
                cursor: lag.cursor,
                last_ack: lag.last_ack.map(DateTime::<Utc>::from),
            })
            .collect(),
    };
    Ok(EventLogRotationStatus {
        len,
        limit: EVENTS_LOG_MAX_BYTES,
        ceiling: events_log_ceiling(EVENTS_LOG_MAX_BYTES),
        blockers,
    })
}

/// Size-based rotation with monotonic logical offsets. The caller holds the
/// event-log lock. A second rotation is deferred while a live consumer's cursor
/// still needs `.1`, so the current file may exceed the soft size bound, but only
/// up to [`events_log_ceiling`]: past that, liveness of the whole hub outranks one
/// consumer's history. Returns `None` when nothing rotated, otherwise the
/// consumers this rotation cost data, for the caller to log.
fn maybe_rotate_events_log(
    path: &Path,
    max_bytes: u64,
    index: &mut EventLogIndex,
) -> std::result::Result<Option<Vec<ConsumerLoss>>, EventLogRotationFailure> {
    let metadata = match fs::metadata(path) {
        Ok(metadata) if metadata.len() >= max_bytes => metadata,
        Ok(_) => return Ok(None),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => {
            return Err(EventLogRotationFailure::BeforeRename(
                shelbi_core::Error::Io(e),
            ))
        }
    };
    let len = metadata.len();
    let mut losses = Vec::new();
    if let Some(previous_base) = index.previous_base {
        let lagging = lagging_event_cursors(index.current_base)
            .map_err(EventLogRotationFailure::BeforeRename)?;
        let held = lagging
            .iter()
            .any(|lag| lag.liveness == CursorLiveness::Active);
        if held && len < events_log_ceiling(max_bytes) {
            return Ok(None);
        }
        losses = rotation_losses(lagging, previous_base, index.current_base);
    }

    let (old_dev, old_ino) = file_identity(path, &metadata).map_err(|e| {
        EventLogRotationFailure::BeforeRename(shelbi_core::Error::Io(e))
    })?;
    let journal = EventLogRotation {
        version: EVENT_LOG_INDEX_VERSION,
        old_base: index.current_base,
        old_len: len,
        old_dev,
        old_ino,
    };
    let journal_bytes = serde_json::to_vec(&journal).map_err(|e| {
        EventLogRotationFailure::BeforeRename(shelbi_core::Error::Other(format!(
            "serialize event-log rotation: {e}"
        )))
    })?;
    atomic_write(&event_log_rotation_path(path), &journal_bytes)
        .map_err(EventLogRotationFailure::BeforeRename)?;
    let rotated = path.with_extension("log.1");
    if let Err(error) = fs::rename(path, &rotated) {
        let error = shelbi_core::Error::Io(crate::annotate_io_error(path, error));
        return match fs::metadata(path) {
            Ok(_) => {
                let _ = fs::remove_file(event_log_rotation_path(path));
                Err(EventLogRotationFailure::BeforeRename(error))
            }
            Err(_) => Err(EventLogRotationFailure::AfterRename(error)),
        };
    }
    let rotated_metadata = fs::metadata(&rotated).map_err(|error| {
        EventLogRotationFailure::AfterRename(shelbi_core::Error::Io(
            crate::annotate_io_error(&rotated, error),
        ))
    })?;
    if !metadata_matches_rotation_source(&rotated, &rotated_metadata, &journal) {
        return Err(EventLogRotationFailure::AfterRename(
            shelbi_core::Error::Other(
                "event-log source changed across rename; refusing to commit its index".into(),
            ),
        ));
    }
    *index = EventLogIndex {
        version: EVENT_LOG_INDEX_VERSION,
        previous_base: Some(journal.old_base),
        current_base: journal.old_base.saturating_add(journal.old_len),
    };
    save_event_log_index(path, index).map_err(EventLogRotationFailure::AfterRename)?;
    if let Err(error) = fs::remove_file(event_log_rotation_path(path)) {
        if error.kind() != std::io::ErrorKind::NotFound {
            tracing::warn!(
                %error,
                path = %event_log_rotation_path(path).display(),
                "event-log index committed but rotation journal cleanup failed"
            );
        }
    }
    for loss in &losses {
        tracing::warn!(
            project = %loss.project,
            cursor = ?loss.cursor,
            lost_bytes = ?loss.lost_bytes,
            "event-log rotation discarded history this consumer had not read"
        );
    }
    Ok(Some(losses))
}

fn sanitize_reason(s: &str) -> String {
    s.chars()
        .map(|c| if c.is_whitespace() { '_' } else { c })
        .collect()
}

fn event_field<'a>(body: &'a str, key: &str) -> Option<&'a str> {
    let prefix = format!("{key}=");
    body.split_whitespace()
        .find_map(|part| part.strip_prefix(&prefix))
}

/// Sanitize an *identifier* field before interpolating it into an events.log
/// line. Unlike [`sanitize_reason`] (which only folds whitespace, keeping
/// free-text readable), identifiers — task ids from filenames, workflow
/// names from user-editable YAML frontmatter, workspace/project/space/machine
/// names from config that may be synced from a checked-out repo — are pinned
/// to a strict `[A-Za-z0-9._:-]` allowlist. Every other byte, including
/// whitespace, `\n`/`\r`, and `=`, folds to `_`.
///
/// This closes the record-injection gap: a raw newline in an id would
/// otherwise write a second, attacker-shaped line the orchestrator's reaction
/// rules act on, and stray whitespace would shift the space-delimited token
/// positions every prefix/position-keyed parser depends on.
pub(crate) fn sanitize_field(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | ':' | '-') {
                c
            } else {
                '_'
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_lock::{SockGuard, LOCK as TEST_LOCK};
    use chrono::DateTime;
    use shelbi_core::platform::ipc::UnixListener;
    use std::io::BufRead;
    use std::path::PathBuf;

    fn fresh_home() -> PathBuf {
        let p = std::env::temp_dir().join(format!(
            "shelbi-workspace-status-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    /// Run `f` with a scoped tracing subscriber and return everything it logged.
    /// Scoped via `with_default` (not a global install) so it captures only this
    /// call and never races another test — tests already serialize on `TEST_LOCK`.
    fn capture_tracing<T>(f: impl FnOnce() -> T) -> (T, String) {
        use std::sync::{Arc, Mutex};
        use tracing_subscriber::fmt::MakeWriter;

        #[derive(Clone)]
        struct BufWriter(Arc<Mutex<Vec<u8>>>);
        impl std::io::Write for BufWriter {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(buf);
                Ok(buf.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        impl<'a> MakeWriter<'a> for BufWriter {
            type Writer = BufWriter;
            fn make_writer(&'a self) -> Self::Writer {
                self.clone()
            }
        }

        let buf = Arc::new(Mutex::new(Vec::new()));
        let subscriber = tracing_subscriber::fmt()
            .with_writer(BufWriter(buf.clone()))
            .with_ansi(false)
            .finish();
        let out = tracing::subscriber::with_default(subscriber, f);
        let logs = String::from_utf8(buf.lock().unwrap().clone()).unwrap();
        (out, logs)
    }

    fn journal_for(path: &Path, old_base: u64) -> EventLogRotation {
        let metadata = std::fs::metadata(path).unwrap();
        let (old_dev, old_ino) = file_identity(path, &metadata).unwrap();
        EventLogRotation {
            version: EVENT_LOG_INDEX_VERSION,
            old_base,
            old_len: metadata.len(),
            old_dev,
            old_ino,
        }
    }

    #[test]
    fn event_envelope_normalizes_project_heartbeat_and_workspace_lines() {
        let heartbeat = EventEnvelope::from_log_line(
            "2026-07-06T12:00:00+00:00 project=demo heartbeat zen_eligible=1 idle_workspaces=2",
        );
        assert_eq!(heartbeat.version, 1);
        assert_eq!(heartbeat.transport, "shelbi.events");
        assert_eq!(heartbeat.kind, EventKind::Heartbeat);
        assert_eq!(heartbeat.project.as_deref(), Some("demo"));
        assert_eq!(
            heartbeat.timestamp.as_deref(),
            Some("2026-07-06T12:00:00+00:00")
        );

        let workspace = EventEnvelope::from_log_line(
            "2026-07-06T12:01:00+00:00 project=demo workspace=alpha working -> awaiting_input",
        );
        assert_eq!(workspace.kind, EventKind::Workspace);
        assert_eq!(workspace.project.as_deref(), Some("demo"));

        let send = EventEnvelope::from_log_line(
            "2026-07-06T12:02:00+00:00 send project=demo workspace=alpha status=stuck detail=unconfirmed_after_retry",
        );
        assert_eq!(send.kind, EventKind::Send);
        assert_eq!(send.project.as_deref(), Some("demo"));
        assert_eq!(
            serde_json::to_value(&send).unwrap()["kind"],
            serde_json::json!("send")
        );
    }

    #[test]
    fn a_machine_line_says_what_happened_and_only_lost_work_wakes() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        let since: DateTime<Utc> = "2026-12-15T14:50:00.1Z".parse().unwrap();
        let last_seen = Some(since);
        let work = |active| MachineWork { workspaces: 3, active };
        let offline = |active| MachineEvent::Offline { last_seen, work: work(active) };
        let link = "https://login.tailscale.com/a/123".to_string();
        append_machine_event("demo", "devbox", offline(Some(1))).unwrap();
        append_machine_event("demo", "devbox", offline(Some(0))).unwrap();
        let nothing = MachineWork { workspaces: 0, active: None };
        append_machine_event("demo", "my active=9\nbox", MachineEvent::Offline { last_seen: None, work: nothing }).unwrap();
        append_machine_event("demo", "devbox", MachineEvent::Online).unwrap();
        for active in [1, 0] {
            let event = MachineEvent::NeedsApproval { link: link.clone(), work: work(Some(active)) };
            append_machine_event("demo", "devbox", event).unwrap();
        }
        append_machine_event("demo", "devbox", MachineEvent::CutOff { work: work(Some(2)) }).unwrap();
        let names = || vec!["alpha".to_string(), "bravo".to_string()];
        for active in [1, 0] {
            let work = MachineWork { workspaces: 2, active: Some(active) };
            let event = MachineEvent::NotPolled { since, names: names(), work };
            append_machine_event("demo", "devbox", event).unwrap();
        }
        append_machine_event("demo", "devbox", MachineEvent::Polled { names: names() }).unwrap();
        let log = std::fs::read_to_string(events_log_path().unwrap()).unwrap();
        let bodies: Vec<_> = log.lines().map(|l| l.split_once(' ').unwrap().1).collect();
        assert_eq!(
            bodies,
            [
                "project=demo machine=devbox state=offline source=tailscale last_seen=2026-12-15T14:50:00Z workspaces=3 active=1",
                "project=demo machine=devbox state=offline source=tailscale last_seen=2026-12-15T14:50:00Z workspaces=3 active=0",
                "project=demo machine=\"my active=9 box\" state=offline source=tailscale workspaces=0",
                "project=demo machine=devbox state=online source=tailscale",
                "project=demo machine=devbox state=needs-approval source=tailscale workspaces=3 active=1 link=\"https://login.tailscale.com/a/123\"",
                "project=demo machine=devbox state=needs-approval source=tailscale workspaces=3 active=0 link=\"https://login.tailscale.com/a/123\"",
                "project=demo machine=devbox state=cut-off source=tailscale workspaces=3 active=2 \
                 note=\"Workers there can't report back. Restart them when you can.\"",
                "project=demo machine=devbox state=not-polled source=poller since=2026-12-15T14:50:00Z workspaces=2 active=1 \
                 names=alpha,bravo note=\"What they are doing isn't known, and an issue finished there isn't picked up, until they are polled again.\"",
                "project=demo machine=devbox state=not-polled source=poller since=2026-12-15T14:50:00Z workspaces=2 active=0 \
                 names=alpha,bravo note=\"What they are doing isn't known, and an issue finished there isn't picked up, until they are polled again.\"",
                "project=demo machine=devbox state=polled source=poller names=alpha,bravo",
            ]
        );
        let fields = |line: &str| -> BTreeMap<String, String> {
            let words = split_event_words(line).into_iter().filter_map(|w| w.split_once('='));
            words.map(|(k, v)| (k.to_string(), v.to_string())).collect()
        };
        let wakes: Vec<_> = log.lines().map(|l| machine_event_wakes(&fields(l))).collect();
        assert_eq!(wakes, [true, false, false, false, true, false, true, true, false, false].map(Some));
        for line in log.lines() {
            let envelope = EventEnvelope::from_log_line(line);
            assert_eq!((envelope.kind, envelope.project.as_deref()), (EventKind::Machine, Some("demo")), "{line}");
            assert!(!is_awareness_digest_trigger(line, "demo"), "{line}");
        }
        // Lines that only share a word with it.
        for line in [
            "t project=demo workspace=alpha machine=devbox working -> idle",
            "t review-ready project=demo task=a workspace=review state=serving port=3000",
        ] {
            assert_eq!(machine_event_wakes(&fields(line)), None, "{line}");
            assert_ne!(EventEnvelope::from_log_line(line).kind, EventKind::Machine, "{line}");
        }
        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn event_envelope_classifies_ci_state_change_not_as_a_task_transition() {
        // A `ci` line carries `task=` metadata; its ` ci ` discriminator must
        // win over the broad `task=` branch or CI verdicts would be mislabeled
        // as ordinary task transitions and skip the CI reaction rule.
        let green = EventEnvelope::from_log_line(
            "2026-07-06T12:03:00+00:00 project=demo task=fix-login ci pr=42 check=all conclusion=success head_sha=deadbeef",
        );
        assert_eq!(green.kind, EventKind::Ci);
        assert_eq!(green.project.as_deref(), Some("demo"));
        assert_eq!(
            serde_json::to_value(&green).unwrap()["kind"],
            serde_json::json!("ci")
        );

        let red = EventEnvelope::from_log_line(
            "2026-07-06T12:04:00+00:00 project=demo task=fix-login ci pr=42 check=build conclusion=failure head_sha=deadbeef",
        );
        assert_eq!(red.kind, EventKind::Ci);
    }

    #[test]
    fn event_envelope_classifies_issue_comment_not_as_a_task_transition() {
        // An issue-comment notice carries `task=` metadata; its ` comment `
        // discriminator must win over the broad `task=` branch so a new comment
        // classifies as its own kind rather than a task move.
        let env = EventEnvelope::from_log_line(
            "2026-08-31T09:00:00+00:00 project=demo task=fix-login comment id=555 author=alice reason=poller:issue-comment",
        );
        assert_eq!(env.kind, EventKind::Comment);
        assert_eq!(env.project.as_deref(), Some("demo"));
        assert_eq!(
            serde_json::to_value(&env).unwrap()["kind"],
            serde_json::json!("comment")
        );
    }

    #[test]
    fn issue_comment_event_writes_a_classifiable_line() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        append_issue_comment_event("demo", "fix-login", "555", Some("alice")).unwrap();
        let body = std::fs::read_to_string(events_log_path().unwrap()).unwrap();
        assert!(body.contains("project=demo task=fix-login comment id=555 author=alice"));
        assert!(body.contains(&format!("reason={EXTERNAL_ISSUE_COMMENT_CAUSE}")));

        // A missing author folds to `-`.
        append_issue_comment_event("demo", "fix-login", "556", None).unwrap();
        let body = std::fs::read_to_string(events_log_path().unwrap()).unwrap();
        assert!(body.contains("comment id=556 author=-"));

        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn merge_conflict_event_carries_a_matchable_reason_and_the_parent_tip() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        append_merge_conflict_event(
            "c06",
            "hotel",
            "jlong/settings-redesign",
            Some("abc1234"),
            "branch `x` does not descend",
        )
        .unwrap();
        append_merge_conflict_event("c08", "charlie", "feature/x", None, "d").unwrap();

        let body = std::fs::read_to_string(events_log_path().unwrap()).unwrap();
        let lines: Vec<&str> = body.lines().collect();
        assert_eq!(lines.len(), 2, "{body}");
        assert!(
            lines[0].contains(
                " merge task=c06 workspace=hotel base=jlong/settings-redesign status=failed \
                 reason=rebase_conflict tip=abc1234 detail=branch_`x`_does_not_descend"
            ),
            "{body}"
        );
        assert_eq!(event_field(lines[0], "reason"), Some(MERGE_REBASE_CONFLICT_REASON));
        // An unreadable tip still leaves the field in place.
        assert!(lines[1].contains(" reason=rebase_conflict tip=- detail=d"), "{body}");

        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn last_pushed_tip_reads_the_latest_handed_off_push_for_the_branch() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        assert_eq!(last_pushed_tip_from_events("jlong/feat").unwrap(), None);

        append_push_event("feat", "charlie", "jlong/feat", "pushed", "ff_(new)..07e953f").unwrap();
        // Another branch's push, and a failed/blocked push, never count.
        append_push_event("other", "charlie", "jlong/other", "pushed", "ff_(new)..ec458bc").unwrap();
        append_push_event(
            "feat",
            "charlie",
            "jlong/feat",
            "blocked",
            "remote_has_unrebased_commits:origin_tip_07e953f_not_pushed_by_shelbi",
        )
        .unwrap();
        append_push_event("feat", "charlie", "jlong/feat", "failed", "push_rejected:x..abcdef1").unwrap();
        assert_eq!(
            last_pushed_tip_from_events("jlong/feat").unwrap().as_deref(),
            Some("07e953f")
        );

        append_push_event("feat", "delta", "jlong/feat", "force-pushed", "forced_07e953f..2e72c88").unwrap();
        assert_eq!(
            last_pushed_tip_from_events("jlong/feat").unwrap().as_deref(),
            Some("2e72c88")
        );
        append_push_event("feat", "delta", "jlong/feat", "up-to-date", "local=3f00d1e").unwrap();
        assert_eq!(
            last_pushed_tip_from_events("jlong/feat").unwrap().as_deref(),
            Some("3f00d1e")
        );
        assert_eq!(
            last_pushed_tip_from_events("jlong/other").unwrap().as_deref(),
            Some("ec458bc")
        );

        // The retained `.1` generation is older history: it answers for a branch
        // the live file never mentions, and loses to the live file otherwise.
        let rotated = events_log_path().unwrap().with_extension("log.1");
        std::fs::write(
            &rotated,
            "2026-10-01T05:00:00Z push task=old workspace=alpha branch=jlong/old \
             status=pushed detail=ff_(new)..1111111\n\
             2026-10-01T05:00:01Z push task=feat workspace=alpha branch=jlong/feat \
             status=pushed detail=ff_(new)..2222222\n",
        )
        .unwrap();
        save_event_log_index(
            &events_log_path().unwrap(),
            &EventLogIndex {
                version: EVENT_LOG_INDEX_VERSION,
                previous_base: Some(0),
                current_base: std::fs::metadata(&rotated).unwrap().len(),
            },
        )
        .unwrap();
        assert_eq!(
            last_pushed_tip_from_events("jlong/old").unwrap().as_deref(),
            Some("1111111")
        );
        assert_eq!(
            last_pushed_tip_from_events("jlong/feat").unwrap().as_deref(),
            Some("3f00d1e")
        );

        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn review_ready_event_carries_location_and_notes_and_classifies() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        append_review_ready_event(&ReviewReadyEvent {
            project: "demo",
            task_id: "fix-login",
            title: "Fix the login redirect loop",
            workspace: "review",
            session: "demo/ws/review",
            worktree: "/repo/.shelbi/wt/review",
            port: Some(4310),
            url: Some("http://localhost:4310"),
            notes: "Redirect resolves once; no loop on refresh",
        })
        .unwrap();

        let log = std::fs::read_to_string(events_log_path().unwrap()).unwrap();
        let line = log.lines().next_back().expect("one line written");

        // Human-readable structured tokens are all present on the single line.
        assert!(line.contains(" review-ready "), "line: {line}");
        assert!(line.contains(" project=demo "));
        assert!(line.contains(" task=fix-login "));
        assert!(line.contains(" workspace=review "));
        assert!(line.contains(" state=serving "));
        assert!(line.contains(" session=demo/ws/review "));
        assert!(line.contains(" worktree=/repo/.shelbi/wt/review "));
        assert!(line.contains(" port=4310 "));
        assert!(line.contains(" url=http://localhost:4310 "));
        // Free text folds whitespace to underscores so the record stays one line.
        assert!(line.contains(" title=Fix_the_login_redirect_loop "));
        assert!(line.contains("notes=Redirect_resolves_once;_no_loop_on_refresh"));

        // It classifies as its own kind despite carrying task=/workspace= fields.
        let env = EventEnvelope::from_log_line(line);
        assert_eq!(env.kind, EventKind::ReviewReady);
        assert_eq!(env.project.as_deref(), Some("demo"));
        assert_eq!(
            serde_json::to_value(&env).unwrap()["kind"],
            serde_json::json!("review-ready")
        );

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn review_ready_event_omits_absent_port_and_url_and_bounds_notes() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        let long_notes = "verify ".repeat(200); // well over the notes budget
        append_review_ready_event(&ReviewReadyEvent {
            project: "demo",
            task_id: "diff-only",
            title: "",
            workspace: "review",
            session: "demo/ws/review",
            worktree: "/repo/.shelbi/wt/review",
            port: None,
            url: None,
            notes: &long_notes,
        })
        .unwrap();

        let log = std::fs::read_to_string(events_log_path().unwrap()).unwrap();
        let line = log.lines().next_back().unwrap();
        // A diff-only review (no server) carries neither port nor url.
        assert!(!line.contains(" port="), "line: {line}");
        assert!(!line.contains(" url="), "line: {line}");
        // The over-long notes are ellipsis-truncated, keeping the line bounded.
        assert!(line.contains('…'), "notes should be truncated: {line}");
        assert!(line.len() < 600, "line unexpectedly long: {}", line.len());
        // Still a single record.
        assert_eq!(log.lines().count(), 1);

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn integration_event_line_classifies_and_round_trips() {
        let line = append_integration_line_for_test(
            "demo",
            "orchestrator",
            IntegrationMode::Degraded,
            IntegrationMode::Degraded,
            "protocol-incompatible",
        );
        // The ` integration ` discriminator must win over the trailing
        // `project=` / `reason=` fields so the envelope isn't mislabeled as a
        // generic project or workspace event.
        let envelope = EventEnvelope::from_log_line(&line);
        assert_eq!(envelope.kind, EventKind::Integration);
        assert_eq!(envelope.project.as_deref(), Some("demo"));
        assert_eq!(
            serde_json::to_value(&envelope).unwrap()["kind"],
            serde_json::json!("integration")
        );
        assert!(line.contains("agent=orchestrator"), "line: {line}");
        assert!(
            line.contains("wake=degraded messages=degraded"),
            "line: {line}"
        );
        assert!(line.contains("reason=protocol-incompatible"), "line: {line}");
    }

    /// Build the exact `append_integration_event` line body without touching
    /// the on-disk log, so the classifier can be checked in isolation.
    fn append_integration_line_for_test(
        project: &str,
        agent: &str,
        wake: IntegrationMode,
        messages: IntegrationMode,
        reason: &str,
    ) -> String {
        format!(
            "2026-07-06T12:03:00+00:00 project={} agent={} integration wake={} messages={} reason={}",
            sanitize_field(project),
            sanitize_field(agent),
            wake,
            messages,
            sanitize_reason(reason),
        )
    }

    #[test]
    fn handoff_launch_event_line_reads_as_a_handoff_outcome() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        append_handoff_launch_event("alpha", "injected", "812 bytes").unwrap();

        let log = std::fs::read_to_string(events_log_path().unwrap()).unwrap();
        let line = log.trim_end();
        assert!(
            line.contains("project=alpha handoff outcome=injected stage=launch detail=812_bytes"),
            "unexpected launch line: {line}"
        );

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn handoff_event_line_is_scoped_parseable_and_sanitized() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        // A reason with whitespace/newlines must fold to a single token so the
        // line stays a parseable one-record `key=value` log entry.
        append_handoff_event("alpha", "send-failed", "pane gone\naway").unwrap();

        let log = std::fs::read_to_string(events_log_path().unwrap()).unwrap();
        let line = log.trim_end();
        assert!(
            line.contains("project=alpha handoff outcome=send-failed"),
            "unexpected handoff line: {line}"
        );
        assert!(line.contains("detail=pane_gone_away"), "detail not folded: {line}");
        assert_eq!(line.lines().count(), 1, "handoff event must be one line: {line}");

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn callback_socket_receives_same_envelope_after_log_append() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        let sock = test_tmp().join(format!(
            "sb-cb-{}-{}.sock",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_file(&sock);
        let listener = match UnixListener::bind(&sock) {
            Ok(listener) => listener,
            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
                std::env::remove_var("SHELBI_HOME");
                let _ = std::fs::remove_file(&sock);
                let _ = std::fs::remove_dir_all(&home);
                eprintln!("skipping callback socket test: Unix sockets unavailable in sandbox");
                return;
            }
            Err(e) => panic!("bind callback socket: {e}"),
        };
        std::env::set_var(ORCH_EVENT_CALLBACK_SOCK_ENV, &sock);

        append_heartbeat_event("demo", 3, 4, None, None).unwrap();

        let stream = shelbi_core::platform::ipc::accept_within(&listener, crate::TEST_WAIT).unwrap();
        let mut line = String::new();
        std::io::BufReader::new(stream)
            .read_line(&mut line)
            .unwrap();
        let envelope: EventEnvelope = serde_json::from_str(line.trim_end()).unwrap();
        assert_eq!(envelope.kind, EventKind::Heartbeat);
        assert_eq!(envelope.project.as_deref(), Some("demo"));
        assert!(envelope.line.contains("project=demo heartbeat"));

        let log = std::fs::read_to_string(events_log_path().unwrap()).unwrap();
        assert_eq!(log.trim_end(), envelope.line);

        std::env::remove_var(ORCH_EVENT_CALLBACK_SOCK_ENV);
        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_file(&sock);
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn callback_socket_receives_ready_task_without_polling_turn() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        let sock = test_tmp().join(format!(
            "sb-cbr-{}-{}.sock",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_file(&sock);
        let listener = match UnixListener::bind(&sock) {
            Ok(listener) => listener,
            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
                std::env::remove_var("SHELBI_HOME");
                let _ = std::fs::remove_file(&sock);
                let _ = std::fs::remove_dir_all(&home);
                eprintln!("skipping callback socket test: Unix sockets unavailable in sandbox");
                return;
            }
            Err(e) => panic!("bind callback socket: {e}"),
        };
        listener
            .set_nonblocking(false)
            .expect("callback listener should accept");
        std::env::set_var(ORCH_EVENT_CALLBACK_SOCK_ENV, &sock);

        append_task_event(
            "demo",
            "ready-task",
            "default",
            Column::backlog(),
            Column::todo(),
            "user:move",
        )
        .unwrap();

        let stream = shelbi_core::platform::ipc::accept_within(&listener, crate::TEST_WAIT).unwrap();
        let mut line = String::new();
        std::io::BufReader::new(stream)
            .read_line(&mut line)
            .unwrap();
        let envelope: EventEnvelope = serde_json::from_str(line.trim_end()).unwrap();

        assert_eq!(envelope.kind, EventKind::Task);
        assert_eq!(envelope.project.as_deref(), Some("demo"));
        assert!(envelope.line.contains(" task=ready-task "));
        assert!(envelope.line.contains("backlog -> todo"));
        assert!(envelope.line.contains(" to_category=ready"));

        let log = std::fs::read_to_string(events_log_path().unwrap()).unwrap();
        assert_eq!(log.trim_end(), envelope.line);

        std::env::remove_var(ORCH_EVENT_CALLBACK_SOCK_ENV);
        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_file(&sock);
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn task_event_categorizes_custom_active_status_from_the_catalog() {
        use shelbi_core::{ProjectStatus, ProjectStatuses};
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        // The documented intermediate-agent set: a custom `review-app` gate
        // carrying `category: active`, declared between `in-progress` and
        // `review`.
        let statuses = ProjectStatuses {
            managed_by: None,
            statuses: vec![
                ProjectStatus {
                    id: "backlog".into(),
                    name: "Backlog".into(),
                    category: StatusCategory::Backlog,
                    external_id: None,
                },
                ProjectStatus {
                    id: "todo".into(),
                    name: "Todo".into(),
                    category: StatusCategory::Ready,
                    external_id: None,
                },
                ProjectStatus {
                    id: "in-progress".into(),
                    name: "In Progress".into(),
                    category: StatusCategory::Active,
                    external_id: None,
                },
                ProjectStatus {
                    id: "review-app".into(),
                    name: "Review App".into(),
                    category: StatusCategory::Active,
                    external_id: None,
                },
                ProjectStatus {
                    id: "review".into(),
                    name: "Review".into(),
                    category: StatusCategory::Handoff,
                    external_id: None,
                },
                ProjectStatus {
                    id: "done".into(),
                    name: "Done".into(),
                    category: StatusCategory::Done,
                    external_id: None,
                },
            ],
        };
        crate::save_project_statuses("demo", &statuses).unwrap();

        // Move a card `review -> review-app` (a bounce left into the custom
        // active gate) — the exact reproduction from the bug report.
        append_task_event(
            "demo",
            "web-8895",
            "task",
            Column::review(),
            Column::from_status_id("review-app"),
            "user:tui",
        )
        .unwrap();

        let log = std::fs::read_to_string(events_log_path().unwrap()).unwrap();
        assert!(log.contains("review -> review-app"), "log: {log}");
        assert!(
            log.contains(" from_category=handoff "),
            "from_category should resolve `review` -> handoff from the catalog; log: {log}"
        );
        // Regression: this used to read `to_category=backlog` because the
        // custom id fell through Column::category()'s stock-only fallback,
        // losing the gate's real `active` category while writing the event.
        assert!(
            log.contains(" to_category=active"),
            "to_category should resolve the custom `review-app` -> active from \
             the catalog, not fall back to backlog; log: {log}"
        );

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn task_event_categories_fall_back_to_stock_mapping_without_a_catalog() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        // No statuses.yaml written: load_project_statuses returns the default
        // catalog, so a stock move still categorizes correctly.
        append_task_event(
            "demo",
            "t1",
            "task",
            Column::in_progress(),
            Column::review(),
            "user:tui",
        )
        .unwrap();

        let log = std::fs::read_to_string(events_log_path().unwrap()).unwrap();
        assert!(
            log.contains(" from_category=active ") && log.contains(" to_category=handoff"),
            "stock in-progress -> review must categorize active -> handoff; log: {log}"
        );

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn events_log_rotates_when_over_size() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        let path = events_log_path().unwrap();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let rotated = path.with_extension("log.1");
        let mut index = load_event_log_index(&path).unwrap();

        // Under the (test) threshold: no rotation, file untouched.
        std::fs::write(&path, "small\n").unwrap();
        assert!(maybe_rotate_events_log(&path, 1024, &mut index).unwrap().is_none());
        assert!(path.exists());
        assert!(!rotated.exists());

        // At/over the threshold: current log renames to `.1`, leaving room
        // for a fresh file on the next append.
        std::fs::write(&path, "x".repeat(2048)).unwrap();
        assert!(maybe_rotate_events_log(&path, 1024, &mut index).unwrap().is_some());
        assert!(!path.exists(), "over-size log should be rotated away");
        assert!(rotated.exists(), "rotated generation should exist");
        assert_eq!(index.previous_base, Some(0));
        assert_eq!(index.current_base, 2048);

        // A second rotation replaces the prior `.1` rather than erroring.
        std::fs::write(&path, "y".repeat(2048)).unwrap();
        assert!(maybe_rotate_events_log(&path, 1024, &mut index).unwrap().is_some());
        assert!(rotated.exists());
        assert_eq!(std::fs::read(&rotated).unwrap(), b"y".repeat(2048));
        assert_eq!(index.previous_base, Some(2048));
        assert_eq!(index.current_base, 4096);

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn reconcile_cursor_with_hwm_trusts_at_or_ahead_and_flags_behind() {
        // No mark on record: trust the stored cursor unchanged.
        assert_eq!(
            reconcile_cursor_with_hwm(40, None),
            CursorResolution::Trusted(40)
        );
        // At or ahead of the mark: healthy, trust it.
        assert_eq!(
            reconcile_cursor_with_hwm(100, Some(100)),
            CursorResolution::Trusted(100)
        );
        assert_eq!(
            reconcile_cursor_with_hwm(150, Some(100)),
            CursorResolution::Trusted(150)
        );
        // Strictly behind the mark: a rewind, carrying both values.
        assert_eq!(
            reconcile_cursor_with_hwm(40, Some(100)),
            CursorResolution::Rewound {
                stored: 40,
                hwm: 100
            }
        );
    }

    #[test]
    fn ack_then_rotation_then_append_drains_only_new_lines() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        // Seed the current generation with history the consumer then acks.
        append_workspace_event("demo", "alpha", None, WorkspaceState::Working).unwrap();
        append_workspace_event("demo", "beta", None, WorkspaceState::Working).unwrap();
        let acked = event_log_head().unwrap();
        write_event_cursor("demo", acked).unwrap();

        // The hub rotates events.log exactly as the size-cap path does.
        let path = events_log_path().unwrap();
        {
            let _lock = acquire_file_lock(&event_log_lock_path(&path)).unwrap();
            let mut index = load_event_log_index(&path).unwrap();
            assert!(maybe_rotate_events_log(&path, 1, &mut index).unwrap().is_some());
        }
        assert!(path.with_extension("log.1").exists());

        // New events land in the fresh generation.
        append_workspace_event("demo", "gamma", None, WorkspaceState::Working).unwrap();

        // The acked cursor survives rotation unmoved, and draining from it
        // returns only the post-ack line — the logical offset is stable across
        // the rename, so the rotated history is never redelivered.
        let cursor = read_or_initialize_event_cursor("demo").unwrap();
        assert_eq!(cursor, acked);
        let read = read_event_log_from(cursor).unwrap();
        let text = String::from_utf8(read.bytes).unwrap();
        assert!(text.contains("workspace=gamma"), "drain = {text}");
        assert!(!text.contains("workspace=alpha"), "drain = {text}");
        assert!(!text.contains("workspace=beta"), "drain = {text}");

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn cursor_behind_high_water_mark_resumes_from_mark_and_logs_once() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        // Establish the logical index (as any live hub already has) so the read
        // path skips the one-time legacy-offset migration.
        append_workspace_event("demo", "alpha", None, WorkspaceState::Working).unwrap();

        // A prior ack recorded a high-water mark (the incident's 05:30 ack).
        write_event_cursor("demo", 17_111_374).unwrap();

        // A stale index / botched reinit rewinds the applied cursor to an old
        // rotated offset (the incident: event-cursor held ~events.log.1's size).
        atomic_write(&event_cursor_path("demo").unwrap(), b"8388867").unwrap();

        // The closure stays minimal: read twice and return the values, so an
        // assertion failure can't panic inside the scoped subscriber.
        let (reads, logs) = capture_tracing(|| {
            let first = read_or_initialize_event_cursor("demo").unwrap();
            // Second read finds the cursor healed on disk, so it stays quiet.
            let second = read_or_initialize_event_cursor("demo").unwrap();
            (first, second)
        });

        // Both reads resume from the high-water mark, not the rewound value.
        assert_eq!(reads, (17_111_374, 17_111_374));

        let cursor_path = event_cursor_path("demo").unwrap();
        // The rewound cursor file was durably repaired to the mark.
        assert_eq!(
            std::fs::read_to_string(&cursor_path).unwrap().trim(),
            "17111374"
        );

        // The discrepancy was logged exactly once, naming both values.
        assert_eq!(
            logs.matches("behind the acked high-water mark").count(),
            1,
            "logs = {logs}"
        );
        assert!(logs.contains("8388867"), "logs = {logs}");
        assert!(logs.contains("17111374"), "logs = {logs}");

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn missing_cursor_reinit_below_high_water_mark_resumes_from_mark() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        // A prior ack left a high-water mark, then the cursor file went missing
        // (the incident's reinit path). The current generation base is 0, so a
        // naive reinit would resume from 0 and replay everything.
        append_workspace_event("demo", "alpha", None, WorkspaceState::Working).unwrap();
        write_event_cursor("demo", 500).unwrap();
        std::fs::remove_file(event_cursor_path("demo").unwrap()).unwrap();

        assert_eq!(read_or_initialize_event_cursor("demo").unwrap(), 500);
        assert_eq!(
            std::fs::read_to_string(event_cursor_path("demo").unwrap())
                .unwrap()
                .trim(),
            "500"
        );

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn malformed_pre_rename_bookkeeping_does_not_suppress_event_append() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        let path = events_log_path().unwrap();
        let original = "x".repeat(EVENTS_LOG_MAX_BYTES as usize);
        std::fs::write(&path, &original).unwrap();
        std::fs::write(event_log_index_path(&path), b"{not-json").unwrap();

        append_workspace_event("demo", "alpha", None, WorkspaceState::Working).unwrap();

        let current = std::fs::read_to_string(&path).unwrap();
        assert!(current.len() > original.len());
        assert!(current.contains("project=demo workspace=alpha"));
        assert!(!path.with_extension("log.1").exists());

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn malformed_pre_rename_journal_does_not_suppress_event_append() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        let path = events_log_path().unwrap();
        load_event_log_index(&path).unwrap();
        let original = "x".repeat(EVENTS_LOG_MAX_BYTES as usize);
        std::fs::write(&path, &original).unwrap();
        std::fs::write(event_log_rotation_path(&path), b"{not-json").unwrap();

        append_workspace_event("demo", "alpha", None, WorkspaceState::Working).unwrap();

        let current = std::fs::read_to_string(&path).unwrap();
        assert!(current.len() > original.len());
        assert!(current.contains("project=demo workspace=alpha"));
        assert!(!event_log_rotation_path(&path).exists());
        assert!(!path.with_extension("log.1").exists());

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn pre_rename_journal_remains_recoverable_after_unindexed_appends() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        let path = events_log_path().unwrap();
        std::fs::write(&path, b"current-generation\n").unwrap();
        let index = load_event_log_index(&path).unwrap();
        let journal = journal_for(&path, index.current_base);
        atomic_write(
            &event_log_rotation_path(&path),
            &serde_json::to_vec(&journal).unwrap(),
        )
        .unwrap();
        std::fs::write(event_log_index_path(&path), b"{not-json").unwrap();

        append_workspace_event("demo", "alpha", None, WorkspaceState::Working).unwrap();
        append_workspace_event("demo", "bravo", None, WorkspaceState::Working).unwrap();
        let current = std::fs::read_to_string(&path).unwrap();
        assert!(current.contains("workspace=alpha"));
        assert!(current.contains("workspace=bravo"));

        save_event_log_index(&path, &index).unwrap();
        assert_eq!(load_event_log_index(&path).unwrap().current_base, 0);
        assert!(!event_log_rotation_path(&path).exists());

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn legacy_migration_retry_keeps_original_length_cutoff_after_append() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        let path = events_log_path().unwrap();
        std::fs::write(&path, b"x\n").unwrap();
        let broken_cursor = project_dir("a-broken").unwrap().join("event-cursor");
        std::fs::create_dir_all(&broken_cursor).unwrap();
        write_event_cursor("z-demo", 50).unwrap();

        // The sorted migration sweep fails on a-broken after persisting its
        // original two-byte cutoff. The event itself must still append.
        append_workspace_event("z-demo", "alpha", None, WorkspaceState::Working).unwrap();
        assert!(std::fs::metadata(&path).unwrap().len() > 50);
        assert!(!event_log_index_path(&path).exists());
        assert!(event_log_migration_path(&path).exists());

        std::fs::remove_dir(&broken_cursor).unwrap();
        assert_eq!(read_or_initialize_event_cursor("z-demo").unwrap(), 0);
        assert!(event_log_index_path(&path).exists());
        assert!(!event_log_migration_path(&path).exists());

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn malformed_legacy_cursor_normalizes_once_then_fails_closed() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        let path = event_cursor_path("demo").unwrap();
        atomic_write(&path, b"not-a-cursor").unwrap();
        assert_eq!(read_or_initialize_event_cursor("demo").unwrap(), 0);

        atomic_write(&path, b"still-not-a-cursor").unwrap();
        let error = read_or_initialize_event_cursor("demo").unwrap_err();
        assert!(error.to_string().contains("invalid event cursor"));

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn ambiguous_post_rename_bookkeeping_refuses_to_create_current_log() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        let path = events_log_path().unwrap();
        let rotated = path.with_extension("log.1");
        std::fs::write(&rotated, b"renamed-generation\n").unwrap();
        std::fs::write(event_log_index_path(&path), b"{not-json").unwrap();
        let journal = journal_for(&rotated, 0);
        atomic_write(
            &event_log_rotation_path(&path),
            &serde_json::to_vec(&journal).unwrap(),
        )
        .unwrap();

        let error = append_workspace_event("demo", "alpha", None, WorkspaceState::Working)
            .unwrap_err();
        assert!(error.to_string().contains("ambiguous append"));
        assert!(!path.exists());

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn malformed_journal_with_missing_current_refuses_ambiguous_append() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        let path = events_log_path().unwrap();
        load_event_log_index(&path).unwrap();
        std::fs::write(path.with_extension("log.1"), b"renamed-generation\n").unwrap();
        std::fs::write(event_log_rotation_path(&path), b"{not-json").unwrap();

        let error = append_workspace_event("demo", "alpha", None, WorkspaceState::Working)
            .unwrap_err();
        assert!(error.to_string().contains("ambiguous append"));
        assert!(!path.exists());

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn recovery_rejects_current_recreated_after_rename() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        let path = events_log_path().unwrap();
        let index = load_event_log_index(&path).unwrap();
        std::fs::write(&path, b"renamed-generation\n").unwrap();
        let journal = journal_for(&path, index.current_base);
        atomic_write(
            &event_log_rotation_path(&path),
            &serde_json::to_vec(&journal).unwrap(),
        )
        .unwrap();
        std::fs::rename(&path, path.with_extension("log.1")).unwrap();
        std::fs::write(&path, b"degraded-writer-current\n").unwrap();

        let error = load_event_log_index(&path).unwrap_err();
        assert!(error.to_string().contains("refusing ambiguous recovery"));
        assert!(event_log_rotation_path(&path).exists());
        let append_error = append_workspace_event(
            "demo",
            "alpha",
            None,
            WorkspaceState::Working,
        )
        .unwrap_err();
        assert!(append_error.to_string().contains("ambiguous append"));
        assert_eq!(
            std::fs::read(&path).unwrap(),
            b"degraded-writer-current\n"
        );

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn recovery_rejects_rotated_generation_with_wrong_length() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        let path = events_log_path().unwrap();
        let index = load_event_log_index(&path).unwrap();
        std::fs::write(&path, b"renamed-generation\n").unwrap();
        let journal = journal_for(&path, index.current_base);
        atomic_write(
            &event_log_rotation_path(&path),
            &serde_json::to_vec(&journal).unwrap(),
        )
        .unwrap();
        let rotated = path.with_extension("log.1");
        std::fs::rename(&path, &rotated).unwrap();
        std::fs::write(&rotated, b"truncated\n").unwrap();

        let error = load_event_log_index(&path).unwrap_err();
        assert!(error
            .to_string()
            .contains("rotated generation does not match"));
        assert!(event_log_rotation_path(&path).exists());

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn rotation_journal_before_rename_rolls_back_without_moving_current() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        let path = events_log_path().unwrap();
        let current = b"current-generation\n";
        std::fs::write(&path, current).unwrap();
        let index = load_event_log_index(&path).unwrap();
        let journal = journal_for(&path, index.current_base);
        atomic_write(
            &event_log_rotation_path(&path),
            &serde_json::to_vec(&journal).unwrap(),
        )
        .unwrap();

        let recovered = load_event_log_index(&path).unwrap();
        assert_eq!(recovered.previous_base, index.previous_base);
        assert_eq!(recovered.current_base, index.current_base);
        assert_eq!(std::fs::read(&path).unwrap(), current);
        assert!(!event_log_rotation_path(&path).exists());

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn rotation_journal_after_rename_reconstructs_logical_index() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        let path = events_log_path().unwrap();
        let index = load_event_log_index(&path).unwrap();
        let previous = b"previous-generation\n";
        std::fs::write(&path, previous).unwrap();
        let journal = journal_for(&path, index.current_base);
        atomic_write(
            &event_log_rotation_path(&path),
            &serde_json::to_vec(&journal).unwrap(),
        )
        .unwrap();
        std::fs::rename(&path, path.with_extension("log.1")).unwrap();

        let recovered = load_event_log_index(&path).unwrap();
        assert_eq!(recovered.previous_base, Some(index.current_base));
        assert_eq!(
            recovered.current_base,
            index.current_base + previous.len() as u64
        );
        assert!(!event_log_rotation_path(&path).exists());
        let persisted: EventLogIndex = serde_json::from_str(
            &std::fs::read_to_string(event_log_index_path(&path)).unwrap(),
        )
        .unwrap();
        assert_eq!(persisted.previous_base, recovered.previous_base);
        assert_eq!(persisted.current_base, recovered.current_base);

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn committed_rotation_index_cleans_up_leftover_journal() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        let path = events_log_path().unwrap();
        let index = load_event_log_index(&path).unwrap();
        let previous = b"previous-generation\n";
        std::fs::write(&path, previous).unwrap();
        let journal = journal_for(&path, index.current_base);
        atomic_write(
            &event_log_rotation_path(&path),
            &serde_json::to_vec(&journal).unwrap(),
        )
        .unwrap();
        std::fs::rename(&path, path.with_extension("log.1")).unwrap();
        let committed = EventLogIndex {
            version: EVENT_LOG_INDEX_VERSION,
            previous_base: Some(journal.old_base),
            current_base: journal.old_base + journal.old_len,
        };
        save_event_log_index(&path, &committed).unwrap();
        std::fs::write(&path, b"new-current\n").unwrap();

        let recovered = load_event_log_index(&path).unwrap();
        assert_eq!(recovered.previous_base, committed.previous_base);
        assert_eq!(recovered.current_base, committed.current_base);
        assert!(!event_log_rotation_path(&path).exists());
        assert_eq!(std::fs::read(&path).unwrap(), b"new-current\n");

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn logical_cursor_reads_rotated_tail_before_regrown_current_prefix() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        let path = events_log_path().unwrap();
        let old_first = b"old-first\n";
        let old_second = b"old-second\n";
        let mut old = old_first.to_vec();
        old.extend_from_slice(old_second);
        std::fs::write(&path, &old).unwrap();
        let cursor = old_first.len() as u64;
        let mut index = load_event_log_index(&path).unwrap();
        assert!(maybe_rotate_events_log(&path, 1, &mut index).unwrap().is_some());

        // Grow current beyond the old physical cursor. A length-only reader
        // would now seek `cursor` into this generation and skip its prefix.
        let current = b"new-prefix-longer-than-old-cursor\nnew-second\n";
        assert!(current.len() as u64 > cursor);
        std::fs::write(&path, current).unwrap();

        let read = read_event_log_from(cursor).unwrap();
        let mut expected = old_second.to_vec();
        expected.extend_from_slice(current);
        assert_eq!(read.bytes, expected);
        assert_eq!(read.start, cursor);
        assert_eq!(read.head, old.len() as u64 + current.len() as u64);

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn logical_reader_rejects_mismatched_retained_generation_length() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        let path = events_log_path().unwrap();
        std::fs::write(&path, b"complete-generation\n").unwrap();
        let mut index = load_event_log_index(&path).unwrap();
        assert!(maybe_rotate_events_log(&path, 1, &mut index).unwrap().is_some());
        std::fs::write(path.with_extension("log.1"), b"short\n").unwrap();
        std::fs::write(&path, b"current\n").unwrap();

        let error = read_event_log_from(0).unwrap_err();
        assert!(error
            .to_string()
            .contains("does not match indexed length"));

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    /// Register `project` the way a real install does, so its cursor counts.
    fn register_project(project: &str) {
        let dir = projects_dir().unwrap();
        std::fs::create_dir_all(dir.join(project)).unwrap();
        std::fs::write(dir.join(format!("{project}.yaml")), "name: test\n").unwrap();
    }

    /// Age a project's cursor as if its last ack was `age` ago.
    fn age_cursor(project: &str, age: Duration) {
        std::fs::File::options()
            .write(true)
            .open(event_cursor_path(project).unwrap())
            .unwrap()
            .set_modified(SystemTime::now() - age)
            .unwrap();
    }

    /// A hub past its first rotation: `.1` holds `first` bytes, `index` says so.
    fn rotated_once(path: &Path, first: usize) -> EventLogIndex {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, "f".repeat(first)).unwrap();
        let mut index = load_event_log_index(path).unwrap();
        assert!(maybe_rotate_events_log(path, 1, &mut index).unwrap().is_some());
        index
    }

    const LIMIT: u64 = 1024;
    const OVER_LIMIT: usize = 1100;
    const IDLE: Duration = Duration::from_secs(8 * 24 * 60 * 60);

    #[test]
    fn rotation_waits_for_slowest_of_two_project_cursors() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        let path = events_log_path().unwrap();
        let mut index = rotated_once(&path, 64);
        let current_base = index.current_base;

        register_project("fast");
        register_project("slow");
        write_event_cursor("fast", current_base).unwrap();
        write_event_cursor("slow", 0).unwrap();
        std::fs::write(&path, "s".repeat(OVER_LIMIT)).unwrap();
        assert!(maybe_rotate_events_log(&path, LIMIT, &mut index).unwrap().is_none());
        assert_eq!(index.current_base, current_base);

        write_event_cursor("slow", current_base).unwrap();
        assert_eq!(
            maybe_rotate_events_log(&path, LIMIT, &mut index)
                .unwrap()
                .map(|losses| losses.len()),
            Some(0),
            "a caught-up hub rotates and nobody lost anything"
        );
        assert!(index.current_base > current_base);

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn unregistered_or_idle_cursors_do_not_hold_rotation_back() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        let path = events_log_path().unwrap();
        let mut index = rotated_once(&path, 64);
        let first_base = index.current_base;

        // A leftover directory with no registration behind it (freshly written,
        // so only the registration rule can excuse it), a registered project
        // nobody has opened in over a week, and one whose file doesn't parse.
        std::fs::create_dir_all(project_dir("leftover").unwrap()).unwrap();
        write_event_cursor("leftover", 0).unwrap();
        register_project("dormant");
        write_event_cursor("dormant", 0).unwrap();
        age_cursor("dormant", IDLE);
        register_project("garbled");
        std::fs::write(event_cursor_path("garbled").unwrap(), "not-a-cursor").unwrap();
        age_cursor("garbled", IDLE);
        std::fs::write(&path, "x".repeat(OVER_LIMIT)).unwrap();

        let status_before = lagging_event_cursors(index.current_base).unwrap();
        assert_eq!(status_before.len(), 3);

        let losses = maybe_rotate_events_log(&path, LIMIT, &mut index)
            .unwrap()
            .expect("idle and unregistered cursors must not defer rotation");
        assert!(index.current_base > first_base);

        // Both readable cursors were inside `.1`, so both lost bytes and are
        // named once with why they didn't count. Nothing can be said about the
        // bytes of the garbled one, which was idle anyway.
        let lines: Vec<String> = losses.iter().map(|l| l.log_line("T", 7)).collect();
        assert_eq!(
            lines,
            vec![
                "T project=dormant event-log data-lost reason=idle cursor=0 earliest=7 \
                 lost_bytes=64",
                "T project=leftover event-log data-lost reason=unregistered cursor=0 earliest=7 \
                 lost_bytes=64",
            ]
        );

        // Their cursors are now behind `.1` entirely: the next rotation has
        // nothing more to take from them and doesn't repeat itself.
        std::fs::write(&path, "y".repeat(OVER_LIMIT)).unwrap();
        let losses = maybe_rotate_events_log(&path, LIMIT, &mut index).unwrap().unwrap();
        assert!(losses.is_empty(), "already-expired consumers repeat: {losses:?}");

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn recently_acked_registered_cursor_defers_until_the_ceiling_then_loses_data() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        let path = events_log_path().unwrap();
        let mut index = rotated_once(&path, 64);
        let (first_previous, first_current) = (index.previous_base, index.current_base);
        register_project("stuck");
        write_event_cursor("stuck", 10).unwrap();

        // Over the limit but under the ceiling: deferred.
        std::fs::write(&path, "x".repeat(events_log_ceiling(LIMIT) as usize - 1)).unwrap();
        assert!(maybe_rotate_events_log(&path, LIMIT, &mut index).unwrap().is_none());
        assert_eq!(index.previous_base, first_previous);
        assert_eq!(index.current_base, first_current);

        // At the ceiling: rotation proceeds and names the consumer.
        std::fs::write(&path, "x".repeat(events_log_ceiling(LIMIT) as usize)).unwrap();
        let losses = maybe_rotate_events_log(&path, LIMIT, &mut index).unwrap().unwrap();
        assert_eq!(index.previous_base, Some(first_current));
        assert_eq!(losses.len(), 1);
        assert_eq!(losses[0].project, "stuck");
        assert_eq!(losses[0].lost_bytes, Some(first_current - 10));

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn append_past_the_ceiling_logs_the_consumer_that_lost_data() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        let path = events_log_path().unwrap();
        let mut index = rotated_once(&path, 64);
        let first_current = index.current_base;
        register_project("stuck");
        write_event_cursor("stuck", 10).unwrap();

        // The real path, at the real limits: sparse, so the test stays cheap.
        std::fs::File::create(&path)
            .unwrap()
            .set_len(events_log_ceiling(EVENTS_LOG_MAX_BYTES))
            .unwrap();
        append_daemon_event("session-lost", "test").unwrap();

        index = load_event_log_index(&path).unwrap();
        assert_eq!(index.previous_base, Some(first_current));
        let log = std::fs::read_to_string(&path).unwrap();
        let lines: Vec<&str> = log.lines().collect();
        assert_eq!(lines.len(), 2, "log: {log}");
        let loss = EventEnvelope::from_log_line(lines[0]);
        assert_eq!(loss.kind, EventKind::Project);
        assert_eq!(loss.project.as_deref(), Some("stuck"));
        assert!(
            lines[0].contains(&format!(
                " project=stuck event-log data-lost reason=ceiling cursor=10 \
                 earliest={first_current} lost_bytes={}",
                first_current - 10
            )),
            "line: {}",
            lines[0]
        );
        assert!(lines[1].contains(" daemon session-lost reason=test"));

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn rotation_status_names_blockers_only_for_live_consumers() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        let path = events_log_path().unwrap();
        let index = rotated_once(&path, 64);
        register_project("stuck");
        write_event_cursor("stuck", 10).unwrap();
        register_project("dormant");
        write_event_cursor("dormant", 0).unwrap();
        age_cursor("dormant", IDLE);
        std::fs::create_dir_all(project_dir("leftover").unwrap()).unwrap();
        write_event_cursor("leftover", 0).unwrap();
        register_project("current");
        write_event_cursor("current", index.current_base).unwrap();

        // Under the limit: blockers are known but rotation isn't due.
        std::fs::write(&path, "x").unwrap();
        let status = event_log_rotation_status().unwrap();
        assert!(!status.deferred());
        assert_eq!(status.ceiling, status.limit * EVENTS_LOG_CEILING_FACTOR);

        // Over it: deferred, and only the live consumer is named.
        std::fs::File::create(&path)
            .unwrap()
            .set_len(EVENTS_LOG_MAX_BYTES)
            .unwrap();
        let status = event_log_rotation_status().unwrap();
        assert!(status.deferred());
        assert_eq!(status.blockers.len(), 1);
        let blocker = &status.blockers[0];
        assert_eq!(blocker.project, "stuck");
        assert_eq!(blocker.cursor, Some(10));
        assert_eq!(blocker.behind, Some(index.current_base - 10));
        assert!(blocker.last_ack.is_some());

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn an_expired_cursor_resumes_at_the_earliest_retained_byte() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        let path = events_log_path().unwrap();
        let mut index = rotated_once(&path, 64);
        register_project("demo");
        write_event_cursor("demo", 0).unwrap();
        age_cursor("demo", IDLE);
        std::fs::write(&path, "x".repeat(OVER_LIMIT)).unwrap();
        assert!(maybe_rotate_events_log(&path, LIMIT, &mut index).unwrap().is_some());
        let earliest = index.earliest();
        assert!(earliest > 0);

        // The blocking read fails closed on this cursor, so the cursor read that
        // feeds it must not hand it one.
        assert!(read_event_log_from(0).is_err());
        assert_eq!(read_or_initialize_event_cursor("demo").unwrap(), earliest);
        assert_eq!(
            std::fs::read_to_string(event_cursor_path("demo").unwrap()).unwrap(),
            earliest.to_string()
        );
        assert!(read_event_log_from(earliest).is_ok());

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    /// `.1` holds `previous`, the current file holds `current`, indexed.
    fn two_generations(path: &Path, previous: &str, current: &str) -> EventLogIndex {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, previous).unwrap();
        let mut index = load_event_log_index(path).unwrap();
        assert!(maybe_rotate_events_log(path, 1, &mut index).unwrap().is_some());
        std::fs::write(path, current).unwrap();
        index
    }

    #[test]
    fn tail_spans_generations_and_starts_on_a_line_boundary() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        let path = events_log_path().unwrap();
        two_generations(&path, "old-1\nold-2\n", "new-1\nnew-2\n");

        // Everything: `.1` then current.
        let all = read_event_log_retained().unwrap();
        assert_eq!(all.start, 0);
        assert_eq!(all.text(), "old-1\nold-2\nnew-1\nnew-2\n");
        assert_eq!(all.start + all.bytes.len() as u64, all.head);

        // Exactly on a line boundary: that line is kept.
        assert_eq!(read_event_log_tail(12).unwrap().text(), "new-1\nnew-2\n");
        // Across the seam, mid-line: the torn fragment is dropped.
        assert_eq!(read_event_log_tail(14).unwrap().text(), "new-1\nnew-2\n");
        assert_eq!(read_event_log_tail(18).unwrap().text(), "old-2\nnew-1\nnew-2\n");
        // Inside current, mid-line.
        let tail = read_event_log_tail(8).unwrap();
        assert_eq!(tail.text(), "new-2\n");
        assert_eq!(tail.start, tail.head - 6);

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn readers_degrade_to_the_current_file_when_the_retained_generation_is_unusable() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        let path = events_log_path().unwrap();
        two_generations(&path, "old-1\n", "new-1\n");
        std::fs::write(path.with_extension("log.1"), "wrong length\n").unwrap();
        assert_eq!(read_event_log_retained().unwrap().text(), "new-1\n");
        std::fs::remove_file(path.with_extension("log.1")).unwrap();
        assert_eq!(read_event_log_retained().unwrap().text(), "new-1\n");

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn readers_treat_a_missing_log_as_empty() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        assert!(read_event_log_retained().unwrap().bytes.is_empty());
        assert_eq!(read_event_log_last_lines(5).unwrap(), (String::new(), false));
        assert_eq!(message_delivery_status("m1").unwrap(), MessageDelivery::Unknown);
        assert!(!event_log_rotation_status().unwrap().deferred());

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[cfg(unix)]
    #[test]
    fn readers_still_read_when_the_lock_file_is_off_limits() {
        use std::os::unix::fs::PermissionsExt;
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        let path = events_log_path().unwrap();
        two_generations(&path, "old-1\n", "new-1\n");
        let lock = event_log_lock_path(&path);
        std::fs::write(&lock, b"").unwrap();
        std::fs::set_permissions(&lock, std::fs::Permissions::from_mode(0o400)).unwrap();
        // Root ignores file modes, so this only proves anything when it applies.
        if std::fs::OpenOptions::new().write(true).open(&lock).is_err() {
            assert_eq!(read_event_log_retained().unwrap().text(), "old-1\nnew-1\n");
        }
        std::fs::set_permissions(&lock, std::fs::Permissions::from_mode(0o600)).unwrap();

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn read_since_follows_across_a_rotation_without_losing_a_line() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        let path = events_log_path().unwrap();
        let mut index = rotated_once(&path, 6);
        std::fs::write(&path, "seen\n").unwrap();
        let first = read_event_log_since(index.current_base).unwrap();
        assert_eq!(first.text(), "seen\n");
        let offset = first.head;

        // A line lands in the old file, and it rotates, between two polls.
        std::fs::write(&path, "seen\nraced\n").unwrap();
        assert!(maybe_rotate_events_log(&path, 1, &mut index).unwrap().is_some());
        std::fs::write(&path, "fresh\n").unwrap();
        let next = read_event_log_since(offset).unwrap();
        assert_eq!(next.start, offset);
        assert_eq!(next.text(), "raced\nfresh\n");

        // Nothing new reads as nothing.
        assert!(read_event_log_since(next.head).unwrap().bytes.is_empty());
        // An expired offset restarts forward, a replaced log restarts backward.
        let expired = read_event_log_since(0).unwrap();
        assert_eq!(expired.start, index.earliest());
        let past_head = read_event_log_since(next.head + 100).unwrap();
        assert!(past_head.start < next.head + 100);
        assert_eq!(past_head.start, index.earliest());

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn last_lines_pages_back_across_generations() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        let line = |i: usize| format!("line-{i:05}-padding-to-span-several-read-windows\n");
        let older: String = (0..3000).map(line).collect();
        let newer: String = (3000..6000).map(line).collect();
        let path = events_log_path().unwrap();
        two_generations(&path, &older, &newer);
        let all: Vec<String> = (0..6000).map(|i| line(i).trim().to_string()).collect();

        let (text, has_older) = read_event_log_last_lines(10).unwrap();
        assert!(has_older);
        assert_eq!(text.lines().collect::<Vec<_>>(), all[5990..].to_vec());

        // Reaches back through the seam into `.1`.
        let (text, has_older) = read_event_log_last_lines(5000).unwrap();
        assert!(has_older);
        assert_eq!(text.lines().count(), 5000);
        assert_eq!(text.lines().next(), Some(all[1000].as_str()));

        // A window past the start returns every line and nothing older.
        let (text, has_older) = read_event_log_last_lines(9000).unwrap();
        assert!(!has_older);
        assert_eq!(text.lines().count(), 6000);

        // Blank lines don't count; a missing trailing newline is fine.
        std::fs::remove_file(path.with_extension("log.1")).unwrap();
        std::fs::write(&path, "a\n\nb\nc").unwrap();
        let (text, has_older) = read_event_log_last_lines(2).unwrap();
        assert_eq!(text, "b\nc");
        assert!(has_older);

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn a_rotation_does_not_hide_a_message_or_a_dispatch_from_their_readers() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        append_message_event("m1", "t1").unwrap();
        append_message_ack_event("m1", "t1", "worker").unwrap();
        append_dispatch_event("demo", "t1", "alpha", "confirmed", "-").unwrap();
        // Force the rotation the append path would do, right after those lines.
        let path = events_log_path().unwrap();
        let mut index = load_event_log_index(&path).unwrap();
        assert!(maybe_rotate_events_log(&path, 1, &mut index).unwrap().is_some());
        assert!(!path.exists(), "the current generation is empty");

        assert_eq!(message_delivery_status("m1").unwrap(), MessageDelivery::Delivered);
        assert!(recent_dispatch_active("demo", "alpha", Duration::from_secs(60)));

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn supervision_events_are_project_scoped_for_both_pane_kinds() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        // A workspace pane relaunch carries the workspace scope.
        append_supervision_event("demo", Some("alpha"), "restart", "crash").unwrap();
        // A crash-loop give-up on the same workspace.
        append_supervision_event("demo", Some("alpha"), "gave-up", "crash-loop").unwrap();
        // The orchestrator pane has no workspace — it gets `target=orchestrator`.
        append_supervision_event("demo", None, "restart", "crash").unwrap();

        let log = std::fs::read_to_string(events_log_path().unwrap()).unwrap();
        let lines: Vec<&str> = log.lines().collect();
        assert!(
            lines[0].contains(" project=demo workspace=alpha supervision=restart reason=crash"),
            "line: {}",
            lines[0]
        );
        assert!(
            lines[1]
                .contains(" project=demo workspace=alpha supervision=gave-up reason=crash-loop"),
            "line: {}",
            lines[1]
        );
        assert!(
            lines[2].contains(" project=demo supervision=restart target=orchestrator reason=crash"),
            "line: {}",
            lines[2]
        );
        // Every supervision line is project-scoped so a hub-global tail can
        // tell two projects' same-named workspaces apart (acceptance §5).
        assert!(
            lines.iter().all(|l| l.contains("project=demo")),
            "log: {log}"
        );

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn limit_resume_events_carry_status_and_folded_details() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        // The scheduled half of the cycle: when the resume will fire.
        append_limit_resume_event(
            "demo",
            "alpha",
            "scheduled",
            &[("scheduled_for", "2026-07-11T11:21:30+00:00")],
        )
        .unwrap();
        // The delivery half: the prompt provably submitted.
        append_limit_resume_event("demo", "alpha", "sent", &[]).unwrap();
        // The degrade path: an unparseable banner surfaces the raw hint
        // (whitespace folded so the line stays one record).
        append_limit_resume_event(
            "demo",
            "alpha",
            "needs-human",
            &[("reason", "unparseable-reset"), ("reset", "soon ish (ET)")],
        )
        .unwrap();

        let log = std::fs::read_to_string(events_log_path().unwrap()).unwrap();
        let lines: Vec<&str> = log.lines().collect();
        assert!(
            lines[0].contains(
                " project=demo workspace=alpha supervision=limit-resume status=scheduled \
                 scheduled_for=2026-07-11T11:21:30+00:00"
            ),
            "line: {}",
            lines[0]
        );
        assert!(
            lines[1].contains(" project=demo workspace=alpha supervision=limit-resume status=sent")
                && !lines[1].contains("status=sent "),
            "line: {}",
            lines[1]
        );
        assert!(
            lines[2].contains(
                " supervision=limit-resume status=needs-human reason=unparseable-reset \
                 reset=soon_ish_(ET)"
            ),
            "line: {}",
            lines[2]
        );

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    /// A subscribed client repaints off the change bus, so entering Paused has
    /// to publish like every other workspace transition or the ⏸ badge waits on
    /// some unrelated refresh.
    #[test]
    fn runner_pause_line_carries_the_runner_reason_and_retry_time() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        std::fs::create_dir_all(events_log_path().unwrap().parent().unwrap()).unwrap();
        let until: DateTime<Utc> = "2026-11-24T12:00:05Z".parse().unwrap();
        append_runner_pause_event(
            "demo",
            "alpha",
            Some(WorkspaceState::Working),
            Some("provider.rate-limit"),
            Some(until),
        )
        .unwrap();
        append_runner_pause_event("demo", "bravo", None, None, None).unwrap();
        let body = std::fs::read_to_string(events_log_path().unwrap()).unwrap();
        let lines: Vec<&str> = body.lines().collect();
        assert!(
            lines[0].ends_with(
                " project=demo workspace=alpha working -> paused reason=provider.rate-limit \
                 until=2026-11-24T12:00:05+00:00"
            ),
            "{}",
            lines[0]
        );
        assert!(lines[1].ends_with(" project=demo workspace=bravo working -> paused reason=runner"), "{}", lines[1]);
        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn entering_paused_publishes_a_workspace_change() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        std::fs::create_dir_all(events_log_path().unwrap().parent().unwrap()).unwrap();

        // Project name unique to this test: the bus is process-global.
        let project = "pause-publishes-change";
        let sub = crate::subscribe_changes();
        append_workspace_pause_event(project, "alpha", Some(WorkspaceState::Working), None).unwrap();

        let want = crate::ChangeNotification::Workspace {
            project: project.into(),
            workspace: "alpha".into(),
        };
        let deadline = std::time::Instant::now() + crate::TEST_WAIT;
        let got = loop {
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            match sub.recv_timeout(left) {
                Some(change) if change == want => break true,
                Some(_) => continue,
                None => break false,
            }
        };
        assert!(got, "pausing must publish a workspace change");

        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn pause_event_carries_usage_limit_reason_and_optional_reset() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        std::fs::create_dir_all(events_log_path().unwrap().parent().unwrap()).unwrap();

        // With a reset hint scraped from the pane.
        append_workspace_pause_event(
            "demo",
            "alpha",
            Some(WorkspaceState::Working),
            Some("3pm (America/New_York)"),
        )
        .unwrap();
        // Without a reset hint (claude didn't show one) — the `reset=` token is
        // omitted entirely rather than emitted empty.
        append_workspace_pause_event("demo", "alpha", None, None).unwrap();

        let log = std::fs::read_to_string(events_log_path().unwrap()).unwrap();
        let lines: Vec<&str> = log.lines().collect();
        assert!(
            lines[0].contains(
                " project=demo workspace=alpha working -> paused reason=usage-limit \
                 reset=3pm_(America/New_York)"
            ),
            "line: {}",
            lines[0]
        );
        assert!(
            lines[1].contains(" project=demo workspace=alpha working -> paused reason=usage-limit")
                && !lines[1].contains("reset="),
            "line: {}",
            lines[1]
        );

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn append_external_event_prepends_timestamp() {
        // Round-trip a daemon-supplied body and confirm the file picks up
        // the RFC3339 timestamp prefix the daemon contract guarantees,
        // followed by the verbatim body. The body is preserved exactly —
        // sanitization is the caller's job, not the storage layer's.
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        append_external_event("workspace=delta pane_alive=false reason=signal:SIGHUP").unwrap();
        let log = std::fs::read_to_string(events_log_path().unwrap()).unwrap();
        let line = log.lines().next().unwrap();

        // Leading token is a parseable RFC3339 timestamp.
        let ts_str = line.split_whitespace().next().unwrap();
        DateTime::parse_from_rfc3339(ts_str)
            .unwrap_or_else(|e| panic!("expected RFC3339 prefix in `{line}`: {e}"));
        // Body is preserved verbatim after the timestamp + single space.
        assert!(
            line.ends_with(" workspace=delta pane_alive=false reason=signal:SIGHUP"),
            "line: {line}",
        );

        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn append_workspace_event_writes_transition_line() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        append_workspace_event("demo", "alpha", None, WorkspaceState::Working).unwrap();
        append_workspace_event(
            "demo",
            "alpha",
            Some(WorkspaceState::Working),
            WorkspaceState::AwaitingInput,
        )
        .unwrap();
        let log = std::fs::read_to_string(events_log_path().unwrap()).unwrap();
        let lines: Vec<&str> = log.lines().collect();
        assert_eq!(lines.len(), 2);
        // The `project=` scope leads the workspace token so a hub-global tail
        // can be filtered per-project.
        assert!(lines[0].contains("project=demo workspace=alpha"));
        assert!(lines[0].contains("none -> working"));
        assert!(lines[1].contains("project=demo workspace=alpha"));
        assert!(lines[1].contains("working -> awaiting_input"));

        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn append_workspace_dialog_event_writes_block_and_recovery_lines() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        append_workspace_dialog_event("demo", "alpha", "usage-limit", true).unwrap();
        append_workspace_dialog_event("demo", "alpha", "usage-limit", false).unwrap();
        // A kind with whitespace folds to underscores so the line stays a
        // single parseable record.
        append_workspace_dialog_event("demo", "bravo", "trust prompt", true).unwrap();

        let log = std::fs::read_to_string(events_log_path().unwrap()).unwrap();
        let lines: Vec<&str> = log.lines().collect();
        assert_eq!(lines.len(), 3, "log: {log}");

        // Each line carries a parseable RFC3339 timestamp prefix.
        for line in &lines {
            let ts = line.split_whitespace().next().unwrap();
            DateTime::parse_from_rfc3339(ts).unwrap();
        }
        // The `project=` scope leads the workspace token on every dialog line.
        assert!(
            lines[0].ends_with(
                " project=demo workspace=alpha working -> blocked reason=dialog:usage-limit"
            ),
            "line: {}",
            lines[0]
        );
        assert!(
            lines[1].ends_with(
                " project=demo workspace=alpha blocked -> working reason=dialog:usage-limit:cleared"
            ),
            "line: {}",
            lines[1]
        );
        assert!(
            lines[2].ends_with(
                " project=demo workspace=bravo working -> blocked reason=dialog:trust_prompt"
            ),
            "line: {}",
            lines[2]
        );

        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn append_marker_skipped_event_writes_a_task_scoped_reason_line() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        append_marker_skipped_event("fix-login", "alpha", "not-in-progress").unwrap();
        append_marker_skipped_event("gone-task", "bravo", "task-gone").unwrap();

        let log = std::fs::read_to_string(events_log_path().unwrap()).unwrap();
        let lines: Vec<&str> = log.lines().collect();
        assert_eq!(lines.len(), 2, "log: {log}");
        for line in &lines {
            let ts = line.split_whitespace().next().unwrap();
            DateTime::parse_from_rfc3339(ts).unwrap();
        }
        assert!(
            lines[0].ends_with(
                " marker-skipped task=fix-login workspace=alpha reason=marker-skipped:not-in-progress"
            ),
            "line: {}",
            lines[0]
        );
        assert!(
            lines[1]
                .ends_with(" marker-skipped task=gone-task workspace=bravo reason=marker-skipped:task-gone"),
            "line: {}",
            lines[1]
        );

        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn append_transition_marker_event_is_project_scoped_and_names_task_and_reason() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        append_transition_marker_event(
            "demo",
            "fix-login",
            "alpha",
            "no such\nstatus",
            "refused",
            "unknown-target-status",
        )
        .unwrap();

        let log = std::fs::read_to_string(events_log_path().unwrap()).unwrap();
        let lines: Vec<&str> = log.lines().collect();
        assert_eq!(lines.len(), 1, "a hostile target must not tear the line: {log}");
        DateTime::parse_from_rfc3339(lines[0].split_whitespace().next().unwrap()).unwrap();
        assert!(
            lines[0].ends_with(
                " transition-marker project=demo task=fix-login workspace=alpha target=no_such_status status=refused reason=unknown-target-status"
            ),
            "line: {}",
            lines[0]
        );

        std::env::remove_var("SHELBI_HOME");
    }

    /// Phase 3 of Worker → Orchestrator Communication: emit_event_body
    /// is the hub-side mirror of the agent's `nc -U $SHELBI_HUB_SOCK`
    /// path. When the daemon is up, it must hit the socket and the
    /// daemon's append (timestamp + body) lands the line — same shape we
    /// produce when we write directly. Stand up a minimal in-test
    /// listener that mimics `shelbi daemon`'s `event`-verb handler and
    /// confirm the line lands via that path, not via the fallback.
    #[test]
    fn emit_event_body_prefers_socket_when_daemon_is_up() {
        use std::io::BufRead;
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        // A socket under fresh_home() can be too long a path (SUN_LEN), so
        // the env override names a short one.
        let sock = SockGuard::new("dn-up");

        // The minimal daemon: accept one connection, read one JSON line,
        // append `<rfc3339> <line>` to events.log, ack, exit. Mirrors
        // `shelbi-cli::commands::daemon::handle_client`/`handle_event`
        // without pulling the whole binary into this crate.
        let listener = UnixListener::bind(sock.path()).unwrap();
        let log_path = events_log_path().unwrap();
        let daemon = std::thread::spawn(move || {
            let mut stream = shelbi_core::platform::ipc::accept_within(&listener, crate::TEST_WAIT).unwrap();
            let mut reader = std::io::BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            let msg: serde_json::Value = serde_json::from_str(line.trim()).unwrap();
            let body = msg["line"].as_str().unwrap().to_string();
            append_external_event(&body).unwrap();
            stream.write_all(DAEMON_ACK).unwrap();
        });

        emit_event_body("workspace=alpha pane_alive=false reason=signal:SIGTERM").unwrap();
        daemon.join().unwrap();

        let log = std::fs::read_to_string(&log_path).unwrap();
        let line = log.lines().next().expect("daemon should have appended");
        assert!(
            line.ends_with(" workspace=alpha pane_alive=false reason=signal:SIGTERM"),
            "line: {line}"
        );
        // Exactly one line — the fallback must NOT have fired alongside
        // the daemon append (that would duplicate the event).
        assert_eq!(log.lines().count(), 1, "log: {log}");

        std::env::remove_var("SHELBI_HOME");
    }

    #[cfg(unix)] // file modes
    #[test]
    fn append_task_event_uses_socket_when_direct_append_is_permission_denied() {
        use std::io::BufRead;
        use std::os::unix::fs::PermissionsExt;
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        let sock = SockGuard::new("task-perm");

        let log_path = events_log_path().unwrap();
        std::fs::write(&log_path, "").unwrap();
        std::fs::set_permissions(&log_path, std::fs::Permissions::from_mode(0o444)).unwrap();

        let listener = UnixListener::bind(sock.path()).unwrap();
        let daemon_log_path = log_path.clone();
        let daemon = std::thread::spawn(move || {
            let mut stream = shelbi_core::platform::ipc::accept_within(&listener, crate::TEST_WAIT).unwrap();
            let mut reader = std::io::BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            let msg: serde_json::Value = serde_json::from_str(line.trim()).unwrap();
            let body = msg["line"].as_str().unwrap().to_string();
            std::fs::set_permissions(&daemon_log_path, std::fs::Permissions::from_mode(0o644))
                .unwrap();
            append_external_event(&body).unwrap();
            stream.write_all(DAEMON_ACK).unwrap();
        });

        append_task_event(
            "demo",
            "promote-me",
            "default",
            Column::backlog(),
            Column::todo(),
            "orchestrator:zen-promote category=2",
        )
        .unwrap();
        daemon.join().unwrap();

        let log = std::fs::read_to_string(&log_path).unwrap();
        let line = log
            .lines()
            .next()
            .expect("daemon should have appended task event");
        assert!(line.contains(" task=promote-me "), "line: {line}");
        assert!(line.contains(" backlog -> todo "), "line: {line}");
        assert!(
            line.contains(" reason=orchestrator:zen-promote_category=2 "),
            "line: {line}"
        );
        assert_eq!(log.lines().count(), 1, "log: {log}");

        std::env::remove_var("SHELBI_HOME");
    }

    /// A daemon that accepts and reads the frame but dies before acking
    /// must NOT count as delivery — that's the restart window where
    /// `write_all` succeeds against a kernel buffer nobody will ever
    /// dispatch. The client has to notice the missing ack and fire the
    /// file fallback so the event still lands (exactly once).
    #[test]
    fn emit_event_body_falls_back_when_daemon_never_acks() {
        use std::io::BufRead;
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        let sock = SockGuard::new("dn-noack");

        // Malicious-restart stand-in: read the client's line, then close
        // without acking (and without appending). Serve both the first
        // attempt and the 500ms retry so each fails fast on EOF.
        let listener = UnixListener::bind(sock.path()).unwrap();
        let daemon = std::thread::spawn(move || {
            for _ in 0..2 {
                let Ok(stream) = shelbi_core::platform::ipc::accept_within(&listener, crate::TEST_WAIT) else {
                    return;
                };
                let mut reader = std::io::BufReader::new(stream);
                let mut line = String::new();
                let _ = reader.read_line(&mut line);
                // Drop: connection closes with no ack written.
            }
        });

        emit_event_body("workspace=echo pane_alive=false reason=exit:1").unwrap();
        daemon.join().unwrap();

        let log = std::fs::read_to_string(events_log_path().unwrap()).unwrap();
        let line = log.lines().next().expect("fallback should have appended");
        assert!(
            line.ends_with(" workspace=echo pane_alive=false reason=exit:1"),
            "line: {line}"
        );
        assert_eq!(log.lines().count(), 1, "log: {log}");

        std::env::remove_var("SHELBI_HOME");
    }

    /// A short scratch dir for socket paths, which macOS caps at ~104 bytes:
    /// `/tmp`, or the temp dir on Windows, which has no `/tmp`.
    fn test_tmp() -> PathBuf {
        #[cfg(unix)]
        return PathBuf::from("/tmp");
        #[cfg(not(unix))]
        return std::env::temp_dir();
    }

    /// Phase 3 fallback: when no daemon is listening on the configured
    /// socket, `emit_event_body` falls through to a direct timestamped
    /// append to events.log. Same line shape as the socket path so a
    /// downstream tail can't tell which path produced the line — that's
    /// the whole point of the degraded mode.
    #[test]
    fn emit_event_body_falls_back_to_file_when_daemon_is_down() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        // Pin a short, definitely-absent socket path so we hit
        // NotFound deterministically (and dodge the SUN_LEN trap that
        // would otherwise hide the fast-path assertion below).
        let _sock = SockGuard::new("dn-down");
        // No listener, no file at hub_socket_path — the connect should
        // fail with NotFound and we skip the retry sleep entirely. The
        // sleep is injected, so the test sees whether it was asked for
        // rather than timing the call against the 500ms it would add.
        let retried = std::cell::Cell::new(false);
        emit_event_body_with("workspace=delta pane_alive=false reason=exit:0", &|_| {
            retried.set(true)
        })
        .unwrap();
        assert!(!retried.get(), "the NotFound fast path waited to retry");

        let log = std::fs::read_to_string(events_log_path().unwrap()).unwrap();
        let line = log.lines().next().unwrap();
        assert!(
            line.ends_with(" workspace=delta pane_alive=false reason=exit:0"),
            "line: {line}"
        );

        std::env::remove_var("SHELBI_HOME");
    }

    /// Embedded newlines in the body would tear the event line across
    /// two records (and the daemon would reject it server-side too).
    /// Reject up front so callers see the error at the emit site, not
    /// downstream in some unrelated parser.
    #[test]
    fn emit_event_body_rejects_embedded_newlines() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        let _sock = SockGuard::unset();

        let err = emit_event_body("workspace=alpha\nfoo=bar").unwrap_err();
        assert!(err.to_string().contains("newlines"), "{err}");
        // Nothing landed in the log — the rejection happens before any
        // socket/file IO.
        assert!(!events_log_path().unwrap().exists());

        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn append_workspace_pane_event_writes_lifecycle_line() {
        // The wrapper writes this line whenever its agent subprocess
        // exits (any reason — clean exit, signal, kill-window, child
        // crash). The orchestrator's reaction rules key on the
        // `workspace=` prefix + `pane_alive=` field, so pin both.
        // `reason` whitespace folds to underscores so the line stays a
        // single parseable record alongside the other event shapes.
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        append_workspace_pane_event("demo", "alpha", false, "signal:SIGTERM").unwrap();
        append_workspace_pane_event("demo", "bravo", false, "exit:0").unwrap();
        append_workspace_pane_event("demo", "charlie", false, "claude exited normally").unwrap();

        let log = std::fs::read_to_string(events_log_path().unwrap()).unwrap();
        let lines: Vec<&str> = log.lines().collect();
        assert_eq!(lines.len(), 3, "log: {log}");

        // The `project=` scope leads the `workspace=` token so a hub-global
        // tail can tell two projects' same-named panes apart.
        assert!(
            lines[0].contains(" project=demo workspace=alpha "),
            "line: {}",
            lines[0]
        );
        assert!(
            lines[0].contains(" pane_alive=false "),
            "line: {}",
            lines[0]
        );
        assert!(
            lines[0].ends_with(" reason=signal:SIGTERM"),
            "line: {}",
            lines[0]
        );

        assert!(lines[1].ends_with(" reason=exit:0"), "line: {}", lines[1]);

        // Whitespace in reason folds to underscores so the field stays a
        // single token (matches the sanitize_reason contract used by the
        // other append_… helpers).
        assert!(
            lines[2].ends_with(" reason=claude_exited_normally"),
            "line: {}",
            lines[2],
        );

        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn same_named_workspace_in_two_projects_does_not_cross_talk() {
        // Regression for the cross-project false-death bug: two projects each
        // own a workspace named `alpha`. Project `beta`'s alpha pane exits
        // (real death) while project `demo`'s alpha stays healthy. Because
        // every line carries a `project=` scope, an orchestrator filtering the
        // hub-global log to its own project can tell the two apart — `demo`
        // sees no death for *its* alpha, so the "pane died, surface to user"
        // rule never trips spuriously.
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        let _sock = SockGuard::unset();

        // Only beta's alpha dies. demo's alpha is alive and emits nothing.
        append_workspace_pane_event("beta", "alpha", false, "exit:0").unwrap();

        let log = std::fs::read_to_string(events_log_path().unwrap()).unwrap();

        // The death is scoped to beta on the wire.
        assert!(
            log.contains(" project=beta workspace=alpha pane_alive=false "),
            "beta's alpha death must be project-scoped; got: {log}"
        );
        // A demo-scoped orchestrator (filtering `project=demo`) sees no death
        // for its own alpha — no cross-talk, no false burst.
        assert!(
            !log.contains("project=demo workspace=alpha pane_alive=false"),
            "demo's healthy alpha must not appear dead; got: {log}"
        );

        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn healthy_pane_emits_no_pane_death_on_the_wire() {
        // The false-death burst scenario: a workspace whose pane is alive and
        // mid-task must produce no `pane_alive=false` line for its own project.
        // The pane-death line is only ever written by the pane wrapper on a
        // real subprocess exit (see `append_workspace_pane_event`) — the poller
        // never fabricates one, even when its status.yaml was reset. So for a
        // healthy pane, the only workspace lines that can appear are state
        // transitions, all scoped to the project. Assert the log carries no
        // death line for the healthy project.
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        let _sock = SockGuard::unset();

        // A healthy pane's poller only ever emits scoped state transitions.
        append_workspace_event("demo", "alpha", None, WorkspaceState::Working).unwrap();
        append_workspace_event(
            "demo",
            "alpha",
            Some(WorkspaceState::Working),
            WorkspaceState::AwaitingInput,
        )
        .unwrap();

        let log = std::fs::read_to_string(events_log_path().unwrap()).unwrap();
        assert!(
            !log.contains("pane_alive=false"),
            "a healthy pane must never produce a pane-death line; got: {log}"
        );
        // Every workspace line it *does* produce is project-scoped.
        for line in log.lines().filter(|l| l.contains("workspace=alpha")) {
            assert!(
                line.contains("project=demo workspace=alpha"),
                "workspace line must be project-scoped: {line}"
            );
        }

        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn append_message_event_writes_push_line() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        append_message_event("m-123", "fix-login").unwrap();
        let log = std::fs::read_to_string(events_log_path().unwrap()).unwrap();
        let line = log.lines().next().unwrap();
        // Leading RFC3339 timestamp keeps the line uniform with the rest of
        // events.log (and parseable by the activity feed / `events tail`).
        assert!(DateTime::parse_from_rfc3339(line.split_whitespace().next().unwrap()).is_ok());
        assert!(line.contains("message=m-123"));
        assert!(line.contains("task=fix-login"));
        assert!(line.ends_with("push=ok"));

        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn append_send_event_writes_delivery_verdict_line() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        append_send_event("demo", "alpha", "submitted", "busy_observed").unwrap();
        append_send_event("demo", "alpha", "stuck", "no submit signal").unwrap();
        let log = std::fs::read_to_string(events_log_path().unwrap()).unwrap();
        let lines: Vec<&str> = log.lines().collect();
        assert_eq!(lines.len(), 2);
        // Leading RFC3339 timestamp keeps the line uniform with the rest of
        // events.log (and parseable by the activity feed / `events tail`).
        assert!(DateTime::parse_from_rfc3339(lines[0].split_whitespace().next().unwrap()).is_ok());
        assert!(
            lines[0].contains(
                " send project=demo workspace=alpha status=submitted detail=busy_observed"
            ),
            "{}",
            lines[0]
        );
        // Detail whitespace folds to underscores so the line stays a
        // single-record `key=value` stream.
        assert!(
            lines[1].contains(
                " send project=demo workspace=alpha status=stuck detail=no_submit_signal"
            ),
            "{}",
            lines[1]
        );

        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn append_send_degraded_event_names_the_fallback() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        append_send_degraded_event("demo", "alpha", "opencode-inbox-silent", "0123456789abXYZ").unwrap();
        let log = std::fs::read_to_string(events_log_path().unwrap()).unwrap();
        assert_eq!(log.lines().count(), 1, "{log}");
        assert!(
            log.contains(
                " send project=demo workspace=alpha status=degraded detail=opencode-inbox-silent \
                 integration=degraded fallback=paste delivery=0123456789abXYZ"
            ),
            "{log}"
        );
        let envelope = EventEnvelope::from_log_line(log.lines().next().unwrap());
        assert_eq!(envelope.project.as_deref(), Some("demo"));

        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn append_settings_selfheal_event_writes_disclosure_line() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        append_settings_selfheal_event("alpha", ".claude/settings.local.json", "hooks-merged")
            .unwrap();
        let log = std::fs::read_to_string(events_log_path().unwrap()).unwrap();
        let lines: Vec<&str> = log.lines().collect();
        assert_eq!(lines.len(), 1);
        // Leading RFC3339 timestamp, then the `settings-selfheal` verb keyed by
        // workspace + file — the disclosure that a user-facing config was
        // modified.
        assert!(DateTime::parse_from_rfc3339(lines[0].split_whitespace().next().unwrap()).is_ok());
        assert!(
            lines[0].contains(
                " settings-selfheal workspace=alpha path=.claude/settings.local.json detail=hooks-merged"
            ),
            "{}",
            lines[0]
        );
        // The path's `/` separators survive (folded like a reason, not pinned to
        // the identifier allowlist).
        assert!(lines[0].contains("path=.claude/settings.local.json"), "{}", lines[0]);

        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn append_message_ack_event_writes_worker_and_timeout_lines() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        append_message_ack_event("m-1", "fix-login", "worker").unwrap();
        append_message_ack_event("m-1", "fix-login", "timeout").unwrap();
        let log = std::fs::read_to_string(events_log_path().unwrap()).unwrap();
        let lines: Vec<&str> = log.lines().collect();
        assert_eq!(lines.len(), 2);
        // Each line is `<ts> message=<id> task=<id> ack=<kind>` and the
        // ack kind must round-trip verbatim so the activity feed can
        // distinguish worker-confirmed from synthesized timeouts.
        assert!(
            lines[0].contains(" message=m-1 task=fix-login ack=worker"),
            "{}",
            lines[0]
        );
        assert!(
            lines[1].contains(" message=m-1 task=fix-login ack=timeout"),
            "{}",
            lines[1]
        );
        for line in &lines {
            let ts = line.split_whitespace().next().unwrap();
            DateTime::parse_from_rfc3339(ts).unwrap();
        }

        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn append_clarification_event_truncates_long_text_and_folds_whitespace() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        // 240 chars — well past the 120-char budget, so the line should
        // get a trailing `…` and stop expanding events.log into a
        // multi-screen blob. Whitespace folds to `_` so the line stays
        // parseable as a single space-separated record.
        let q = "lorem ipsum dolor sit amet ".repeat(10);
        append_clarification_event(None, "q-001", "feat-X", &q, None).unwrap();
        let log = std::fs::read_to_string(events_log_path().unwrap()).unwrap();
        let line = log.lines().next().unwrap();
        // Shape: `<ts> question=q-001 task=feat-X kind=clarification text=…`
        assert!(line.contains(" question=q-001 "), "{line}");
        assert!(line.contains(" task=feat-X "), "{line}");
        assert!(line.contains(" kind=clarification "), "{line}");
        assert!(line.contains(" text="), "{line}");
        assert!(line.ends_with('…'), "expected ellipsis tail: {line}");
        // No internal whitespace inside the text= token — sanitize_reason
        // collapsed it. The 120-char body + one ellipsis lands well under
        // a typical terminal width.
        let text = line.split(" text=").nth(1).unwrap();
        assert!(
            !text.contains(' '),
            "internal whitespace not folded: {text}"
        );

        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn append_clarification_event_keeps_short_text_intact_and_no_ellipsis() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        append_clarification_event(None, "q-002", "fix-bug", "use http or https?", None).unwrap();
        let log = std::fs::read_to_string(events_log_path().unwrap()).unwrap();
        let line = log.lines().next().unwrap();
        // Short question fits entirely; sanitize folds the two spaces in
        // the question to underscores so the record stays single-line.
        assert!(line.ends_with(" text=use_http_or_https?"), "{line}");
    }

    #[test]
    fn append_clarification_event_names_project_and_question_file() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        let file = Path::new("/h/projects/demo/questions/t/q-1.md");
        append_clarification_event(Some("demo"), "q-1", "t", "why?", Some(file)).unwrap();
        // A path holding whitespace would tear the record, so it is left out.
        append_clarification_event(Some("demo"), "q-2", "t", "how?", Some(Path::new("/a b/q.md")))
            .unwrap();
        let log = std::fs::read_to_string(events_log_path().unwrap()).unwrap();
        let lines: Vec<&str> = log.lines().collect();
        assert!(
            lines[0].ends_with(
                " question=q-1 task=t project=demo kind=clarification \
                 file=/h/projects/demo/questions/t/q-1.md text=why?"
            ),
            "{}",
            lines[0]
        );
        assert!(
            lines[1].ends_with(" question=q-2 task=t project=demo kind=clarification text=how?"),
            "{}",
            lines[1]
        );

        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn truncate_with_ellipsis_respects_char_boundary() {
        // Non-ASCII content must split cleanly on character boundaries —
        // a byte-level slice could panic mid-codepoint. We construct a
        // 130-char string of 3-byte chars and assert the output is exactly
        // 120 chars + the ellipsis.
        let s: String = "é".repeat(130);
        let out = truncate_with_ellipsis(&s, 120);
        assert_eq!(out.chars().count(), 121, "chars: {}", out.chars().count());
        assert!(out.ends_with('…'));
    }

    #[test]
    fn append_task_event_round_trips() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        append_task_event(
            "demo",
            "fix-login",
            "default",
            Column::todo(),
            Column::in_progress(),
            "assigned",
        )
        .unwrap();
        append_task_event(
            "demo",
            "fix-login",
            "default",
            Column::in_progress(),
            Column::review(),
            "workspace_review",
        )
        .unwrap();

        let log = std::fs::read_to_string(events_log_path().unwrap()).unwrap();
        let lines: Vec<&str> = log.lines().collect();
        assert_eq!(lines.len(), 2);

        // Each line must split cleanly back into its fields:
        // `<ts> project=<project> task=<id> workflow=<name> <from> -> <to> reason=<r>
        //  from_category=<c> to_category=<c>` — see `Plans/workflows.md` §10.
        let parsed: Vec<Vec<&str>> = lines
            .iter()
            .map(|line| line.split(' ').collect::<Vec<&str>>())
            .collect();

        // Timestamp parses as RFC3339.
        for tokens in &parsed {
            let ts = tokens[0];
            chrono::DateTime::parse_from_rfc3339(ts)
                .unwrap_or_else(|_| panic!("not rfc3339: {ts}"));
        }
        assert_eq!(parsed[0][1], "project=demo");
        assert_eq!(parsed[0][2], "task=fix-login");
        assert_eq!(parsed[0][3], "workflow=default");
        assert_eq!(parsed[0][4], "todo");
        assert_eq!(parsed[0][5], "->");
        assert_eq!(parsed[0][6], "in_progress");
        assert_eq!(parsed[0][7], "reason=assigned");
        assert_eq!(parsed[0][8], "from_category=ready");
        assert_eq!(parsed[0][9], "to_category=active");
        assert_eq!(parsed[1][6], "review");
        assert_eq!(parsed[1][7], "reason=workspace_review");
        assert_eq!(parsed[1][8], "from_category=active");
        assert_eq!(parsed[1][9], "to_category=handoff");

        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn latest_task_transition_targets_folds_to_the_most_recent_move_per_task() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        // Two moves for `fix-login`: the later review wins over the earlier
        // in_progress.
        append_task_event(
            "demo",
            "fix-login",
            "default",
            Column::todo(),
            Column::in_progress(),
            "assigned",
        )
        .unwrap();
        append_task_event(
            "demo",
            "fix-login",
            "default",
            Column::in_progress(),
            Column::review(),
            READY_MARKER_HANDOFF_CAUSE,
        )
        .unwrap();
        // A different task in the same project.
        append_task_event(
            "demo",
            "add-search",
            "default",
            Column::todo(),
            Column::in_progress(),
            "user:cli",
        )
        .unwrap();
        // A task in a different project must not leak into `demo`'s map.
        append_task_event(
            "other",
            "fix-login",
            "default",
            Column::todo(),
            Column::done(),
            "user:cli",
        )
        .unwrap();
        // A non-transition task line (a content edit) carries no ` -> ` and must
        // be ignored rather than clobbering the recorded target.
        append_task_edit_event("demo", "fix-login", "title,body", "user:cli").unwrap();

        let map = latest_task_transition_targets("demo").unwrap();
        assert_eq!(map.get("fix-login"), Some(&Column::review()));
        assert_eq!(map.get("add-search"), Some(&Column::in_progress()));
        // Scoped to `demo`: the `other` project's move is absent, and its
        // `fix-login` done target did not overwrite demo's review.
        assert_eq!(map.len(), 2);

        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn transition_target_extracts_the_to_column_or_none() {
        assert_eq!(
            transition_target(
                "project=demo task=t workflow=default in_progress -> review reason=x"
            ),
            Some("review")
        );
        // A `task edit` line has no transition arrow.
        assert_eq!(
            transition_target("project=demo task=t edited fields=title reason=x"),
            None
        );
    }

    /// The daemon's `board reopened` line must classify as a project event, the
    /// same bucket the `board refreshed=` line lands in — never as a task
    /// transition. It uses `issue=` (not `task=`) precisely so the broad `task=`
    /// branch in [`EventKind::from_body`] doesn't claim it and make it look like
    /// a status move to the orchestrator drain and the TUIs.
    #[test]
    fn board_reopened_line_classifies_as_project_not_task() {
        let body = "project=demo board reopened issue=fix-login status=done";
        assert_eq!(EventKind::from_body(body), EventKind::Project);
        assert_ne!(EventKind::from_body(body), EventKind::Task);
    }

    /// Contract test binding the ready-marker handoff emitter to the
    /// orchestrator-facing fields the instruction template documents. Feeds
    /// *genuine* emitter output ([`task_event_body`], the exact body
    /// [`append_task_event`] writes) through the *real* event parser
    /// ([`EventEnvelope::from_log_line`] + [`event_field`]) and asserts the
    /// four fields a reaction rule keys off — `kind`, `reason`,
    /// `from_category`, `to_category` — are what the template shows. The token
    /// itself is sourced from [`READY_MARKER_HANDOFF_CAUSE`] on both sides, so
    /// the emitter and the docs can't drift apart without failing here.
    #[test]
    fn ready_marker_handoff_contract() {
        // The emitter promotes `in_progress -> review` (active -> handoff)
        // when a worker's ready marker fires — see the poller's
        // `maybe_apply_ready_handoff`.
        let body = task_event_body(
            "demo",
            "fix-login",
            "default",
            Column::in_progress(),
            Column::review(),
            READY_MARKER_HANDOFF_CAUSE,
            StatusCategory::Active,
            StatusCategory::Handoff,
        );
        // Prefix a timestamp exactly as the append path does, then parse the
        // whole record back through the shipping parser.
        let line = format!("2026-06-22T14:31:52+00:00 {body}");
        let envelope = EventEnvelope::from_log_line(&line);

        // `kind`: classified as a task transition, not a workspace/pane event.
        assert_eq!(envelope.kind, EventKind::Task, "line: {line}");

        // The three positional/keyed fields the orchestrator template matches.
        assert_eq!(
            event_field(&body, "reason"),
            Some(READY_MARKER_HANDOFF_CAUSE),
            "reason token drifted from the constant"
        );
        assert_eq!(event_field(&body, "from_category"), Some("active"));
        assert_eq!(event_field(&body, "to_category"), Some("handoff"));

        // The token classifies as a handoff cause on the typed parser path.
        assert_eq!(
            HandoffCause::from_reason(READY_MARKER_HANDOFF_CAUSE),
            Some(HandoffCause::ReadyMarker),
        );

        // The orchestrator instruction template documents this exact token and
        // category — this is the "one constant, two consumers" pin.
        let template = crate::agent_workspaces::DEFAULT_ORCHESTRATOR_INSTRUCTIONS;
        assert!(
            template.contains(&format!(
                "to_category=handoff reason={READY_MARKER_HANDOFF_CAUSE}"
            )),
            "orchestrator template no longer documents the normalized ready-marker \
             handoff cause `{READY_MARKER_HANDOFF_CAUSE}`; update the template so it \
             matches the emitter",
        );
        // And it must not still carry a superseded spelling.
        assert!(
            !template.contains("reason=workspace:review-marker")
                && !template.contains("reason=worker:review-marker"),
            "orchestrator template still references a historical ready-marker token; \
             normalize it to `{READY_MARKER_HANDOFF_CAUSE}`",
        );
    }

    /// Every historical spelling of the ready-marker handoff still classifies
    /// as the same typed cause, so old `events.log` lines keep parsing.
    #[test]
    fn ready_marker_handoff_accepts_historical_aliases() {
        for token in READY_MARKER_HANDOFF_ALIASES {
            assert_eq!(
                HandoffCause::from_reason(token),
                Some(HandoffCause::ReadyMarker),
                "historical token `{token}` no longer classifies as a handoff cause",
            );
        }
        // The three tokens the task calls out are all covered.
        for token in [
            "workspace:ready-marker",
            "workspace:review-marker",
            "worker:review-marker",
        ] {
            assert_eq!(HandoffCause::from_reason(token), Some(HandoffCause::ReadyMarker));
        }
        // A normalized round-trip lands on the canonical token regardless of
        // which alias was parsed in.
        assert_eq!(
            HandoffCause::from_reason("worker:review-marker")
                .unwrap()
                .as_token(),
            READY_MARKER_HANDOFF_CAUSE,
        );
        // Unrelated reasons are not misclassified.
        assert_eq!(HandoffCause::from_reason("user:cli"), None);
        assert_eq!(HandoffCause::from_reason("orchestrator:auto-dispatch"), None);
    }

    #[test]
    fn append_task_event_uses_default_workflow_when_blank() {
        // Callers that haven't yet plumbed through `task.workflow_or_default()`
        // can pass an empty string and still get a well-formed line — the
        // line never carries `workflow=` with no value.
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        append_task_event("demo", "a", "", Column::todo(), Column::done(), "assigned").unwrap();
        let log = std::fs::read_to_string(events_log_path().unwrap()).unwrap();
        let line = log.lines().next().unwrap();
        assert!(line.contains(" workflow=default "), "line: {line}");

        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn append_task_event_emits_workflow_name_verbatim() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        append_task_event(
            "demo",
            "ship-it",
            "feature-task",
            Column::in_progress(),
            Column::review(),
            "workspace:review-marker",
        )
        .unwrap();
        let log = std::fs::read_to_string(events_log_path().unwrap()).unwrap();
        let line = log.lines().next().unwrap();
        assert!(line.contains(" workflow=feature-task "), "line: {line}");
        assert!(line.ends_with(" to_category=handoff"), "line: {line}");

        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn github_merge_reconcile_event_carries_reason_pr_and_sha() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        append_github_merge_reconcile_event(
            "demo",
            "sign-commits",
            "task",
            Column::review(),
            Column::done(),
            236,
            Some("abc1234def"),
        )
        .unwrap();
        let log = std::fs::read_to_string(events_log_path().unwrap()).unwrap();
        let line = log.lines().next().unwrap();
        assert!(line.contains(" task=sign-commits "), "line: {line}");
        assert!(line.contains(" review -> done "), "line: {line}");
        assert!(
            line.contains(&format!("reason={GITHUB_MERGE_RECONCILE_CAUSE}")),
            "line: {line}"
        );
        assert!(line.contains(" to_category=done "), "line: {line}");
        // `pr` and `sha` ride as trailing key=value tokens (not folded into reason).
        assert!(line.ends_with(" pr=236 sha=abc1234def"), "line: {line}");

        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn github_merge_reconcile_event_renders_absent_sha_as_dash() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        append_github_merge_reconcile_event(
            "demo",
            "t",
            "task",
            Column::review(),
            Column::done(),
            7,
            None,
        )
        .unwrap();
        let log = std::fs::read_to_string(events_log_path().unwrap()).unwrap();
        assert!(
            log.lines().next().unwrap().ends_with(" pr=7 sha=-"),
            "line: {}",
            log.lines().next().unwrap()
        );

        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn heartbeat_event_writes_project_scoped_line_with_counts() {
        // Shape: `<ts> project=<name> heartbeat zen_eligible=<N>
        // idle_workspaces=<M>`. No `task=`/`workspace=` prefix on purpose —
        // the orchestrator's tail uses the leading token after the timestamp
        // to dispatch handlers, and the `project=…` form lets a heartbeat
        // live alongside other project-scoped events without colliding. The
        // two counts trail the `heartbeat` keyword so prefix-keyed parsers
        // are unaffected.
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        append_heartbeat_event("myapp", 5, 4, None, None).unwrap();
        append_heartbeat_event("myapp", 0, 0, None, None).unwrap();

        let log = std::fs::read_to_string(events_log_path().unwrap()).unwrap();
        let lines: Vec<&str> = log.lines().collect();
        assert_eq!(lines.len(), 2);
        assert!(
            lines[0].ends_with(" project=myapp heartbeat zen_eligible=5 idle_workspaces=4"),
            "line: {}",
            lines[0]
        );
        assert!(
            lines[1].ends_with(" project=myapp heartbeat zen_eligible=0 idle_workspaces=0"),
            "line: {}",
            lines[1]
        );
        for line in &lines {
            // Timestamp parses as RFC3339 so `--since` filtering works
            // the same way it does for every other event shape.
            let ts = line.split_whitespace().next().unwrap();
            chrono::DateTime::parse_from_rfc3339(ts)
                .unwrap_or_else(|_| panic!("not rfc3339: {ts}"));
        }

        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn heartbeat_low_disk_appends_warning_tokens_and_stays_quiet_above() {
        // Below the threshold the line gains `disk_free_gib=<n> disk_low=true`
        // after the counts; a healthy/unknown disk (None) leaves the line shape
        // byte-identical to the no-disk form.
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        // 7.1 GiB free, below threshold → warn.
        let low = (7.1_f64 * 1024.0 * 1024.0 * 1024.0) as u64;
        append_heartbeat_event("myapp", 1, 2, None, Some(low)).unwrap();
        // Healthy → quiet.
        append_heartbeat_event("myapp", 1, 2, None, None).unwrap();

        let log = std::fs::read_to_string(events_log_path().unwrap()).unwrap();
        let lines: Vec<&str> = log.lines().collect();
        assert_eq!(lines.len(), 2);
        assert!(
            lines[0].ends_with(
                " project=myapp heartbeat zen_eligible=1 idle_workspaces=2 disk_free_gib=7.1 disk_low=true"
            ),
            "low-disk line: {}",
            lines[0]
        );
        assert!(
            lines[1].ends_with(" project=myapp heartbeat zen_eligible=1 idle_workspaces=2"),
            "healthy line must carry no disk token: {}",
            lines[1]
        );

        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn format_gib_renders_one_decimal() {
        assert_eq!(format_gib(0), "0.0");
        assert_eq!(format_gib(1024 * 1024 * 1024), "1.0");
        assert_eq!(format_gib(20 * 1024 * 1024 * 1024), "20.0");
    }

    #[test]
    fn heartbeat_zen_cues_write_expected_shapes() {
        // Zen-on heartbeats carry a `zen=on` marker right after `heartbeat`.
        // Plain adds nothing more; Summary appends the one-line reminder;
        // Reread appends the full re-read instruction. Zen-off stays bare.
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        append_heartbeat_event("myapp", 2, 1, Some(ZenHeartbeatCue::Plain), None).unwrap();
        append_heartbeat_event(
            "myapp",
            2,
            1,
            Some(ZenHeartbeatCue::Summary("Zen: do the thing.".into())),
            None,
        )
        .unwrap();
        append_heartbeat_event("myapp", 2, 1, Some(ZenHeartbeatCue::Reread), None).unwrap();
        append_heartbeat_event("myapp", 2, 1, None, None).unwrap();

        let log = std::fs::read_to_string(events_log_path().unwrap()).unwrap();
        let lines: Vec<&str> = log.lines().collect();
        assert_eq!(lines.len(), 4);
        assert!(
            lines[0].ends_with(" project=myapp heartbeat zen=on zen_eligible=2 idle_workspaces=1"),
            "plain: {}",
            lines[0]
        );
        assert!(
            lines[1].ends_with(
                " project=myapp heartbeat zen=on zen_eligible=2 idle_workspaces=1 — Zen: do the thing."
            ),
            "summary: {}",
            lines[1]
        );
        assert!(
            lines[2].ends_with(
                " project=myapp heartbeat zen=on zen_eligible=2 idle_workspaces=1 — re-read zenmode.md now to refresh Zen policy"
            ),
            "reread: {}",
            lines[2]
        );
        // Zen off: no `zen=on`, no reminder — the pre-Zen-pairing shape.
        assert!(
            lines[3].ends_with(" project=myapp heartbeat zen_eligible=2 idle_workspaces=1"),
            "off: {}",
            lines[3]
        );
        assert!(!lines[3].contains("zen=on"), "off must not carry zen=on");

        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn dispatch_event_writes_distinct_shape() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        // `confirmed` and `stalled` are the two dispatch-verification statuses
        // the workspace dispatch path emits (see `shelbi_orchestrator::workspace`);
        // the orchestrator greps for `stalled` to recover a dispatch that never
        // reached its workspace.
        append_dispatch_event("acme", "fix-login", "alpha", "confirmed", "busy observed").unwrap();
        append_dispatch_event("acme", "build-thing", "charlie", "stalled", "readiness timeout")
            .unwrap();
        let log = std::fs::read_to_string(events_log_path().unwrap()).unwrap();
        let lines: Vec<&str> = log.lines().collect();
        assert_eq!(lines.len(), 2);
        // Shape: `<ts> dispatch project=<p> task=<id> workspace=<name> status=<s> detail=<d>`.
        // The `dispatch` prefix lets `shelbi events tail` show it without
        // colliding with task=... or workspace=... lines.
        let line = lines[0];
        assert!(line.contains(" dispatch project=acme "), "line: {line}");
        assert!(line.contains(" task=fix-login "), "line: {line}");
        assert!(line.contains(" workspace=alpha "), "line: {line}");
        assert!(line.contains(" status=confirmed "), "line: {line}");
        // Whitespace in detail folds to underscores so the line stays parseable.
        assert!(line.ends_with(" detail=busy_observed"), "line: {line}");
        assert!(lines[1].contains(" status=stalled "), "line: {}", lines[1]);

        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn recent_dispatch_active_matches_a_fresh_launch_signal_for_the_slot() {
        use std::io::Write as _;

        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        // A `confirmed` dispatch to bravo written just now is a fresh launch
        // signal for that slot.
        append_dispatch_event("acme", "fix-login", "bravo", "confirmed", "seed busy observed")
            .unwrap();
        assert!(
            recent_dispatch_active("acme", "bravo", Duration::from_secs(60)),
            "a just-written confirmation for bravo must match",
        );

        // The race-closing case: `message-channel` is written at the *start* of a
        // launch, before the pane exists, so it is the signal present when the
        // stranded sweep reads the still-launching window dead. It must count as
        // an active launch even though the `confirmed` line has not landed yet.
        append_dispatch_event(
            "acme",
            "new-task",
            "golf",
            "message-channel",
            "mode=hooks runner=claude",
        )
        .unwrap();
        assert!(
            recent_dispatch_active("acme", "golf", Duration::from_secs(60)),
            "a message-channel (launch in flight, pre-confirmation) must match",
        );

        // `unverified` (pane up, submit not cleanly verified) is also an active
        // launch, not a failure.
        append_dispatch_event("acme", "odd-task", "hotel", "unverified", "verification unsupported")
            .unwrap();
        assert!(
            recent_dispatch_active("acme", "hotel", Duration::from_secs(60)),
            "an unverified dispatch landed a live pane and must match",
        );

        // Not another slot's signal…
        assert!(
            !recent_dispatch_active("acme", "alpha", Duration::from_secs(60)),
            "a launch signal for bravo must not match alpha",
        );

        // …and not a failure status for the same slot: a `stalled` dispatch left
        // the task put for retry, it did not bring a pane up.
        append_dispatch_event("acme", "build-thing", "delta", "stalled", "readiness timeout")
            .unwrap();
        assert!(
            !recent_dispatch_active("acme", "delta", Duration::from_secs(60)),
            "a stalled dispatch is a failure, not an active launch",
        );

        // A launch signal older than the grace window (the pre-`quit` case a
        // genuinely stranded slot presents) must NOT match a short window, but
        // does match a window wide enough to reach it — proving it's the age,
        // not the shape, that excludes it. This line is also deliberately in the
        // legacy unscoped shape (no `project=`) a pre-upgrade binary wrote, so it
        // doubles as coverage that such a line still parses and matches.
        let old_ts = (Utc::now() - chrono::Duration::seconds(3600)).to_rfc3339();
        let path = events_log_path().unwrap();
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .unwrap();
        writeln!(
            f,
            "{old_ts} dispatch task=old-task workspace=echo status=confirmed detail=busy_observed"
        )
        .unwrap();
        drop(f);
        assert!(
            !recent_dispatch_active("acme", "echo", Duration::from_secs(60)),
            "a launch signal an hour old must not match a 60s window",
        );
        assert!(
            recent_dispatch_active("acme", "echo", Duration::from_secs(2 * 3600)),
            "the same (legacy, unscoped) signal matches a window wide enough to reach it",
        );

        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn recent_dispatch_active_is_scoped_to_the_project() {
        // `events.log` is hub-global and workspace names are unique only within a
        // project, so a launch to project B's `alpha` must not read as "in flight"
        // for project A's genuinely stranded `alpha`. Without `(project,
        // workspace)` scoping, B's fresh `message-channel` line would suppress
        // A's resume for the whole grace window — the cross-project-collision
        // class this fixes.
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        // Project B launches its own `alpha` right now.
        append_dispatch_event("proj-b", "b-task", "alpha", "message-channel", "mode=hooks")
            .unwrap();

        // Project A's `alpha` is genuinely stranded: it has no launch of its own.
        assert!(
            !recent_dispatch_active("proj-a", "alpha", Duration::from_secs(60)),
            "project B's launch of its same-named `alpha` must not read as active \
             for project A's stranded `alpha`",
        );
        // …while project B's own `alpha` does read as active, same line.
        assert!(
            recent_dispatch_active("proj-b", "alpha", Duration::from_secs(60)),
            "project B's launch must still read as active for project B's `alpha`",
        );

        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn zen_dryrun_event_writes_canonical_shape() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        append_zen_dryrun_event("fix-typo", "consider-auto-promote", "mechanically eligible")
            .unwrap();
        let log = std::fs::read_to_string(events_log_path().unwrap()).unwrap();
        let lines: Vec<&str> = log.lines().collect();
        assert_eq!(lines.len(), 1);
        let line = lines[0];
        // Prefix lets the activity feed match and render dry-run rows
        // with a distinct visual tag. Detail whitespace folds to
        // underscores so the line stays parseable.
        assert!(line.contains(" zen-dryrun task=fix-typo "), "line: {line}");
        assert!(
            line.contains(" action=consider-auto-promote "),
            "line: {line}"
        );
        assert!(
            line.ends_with(" detail=mechanically_eligible"),
            "line: {line}"
        );

        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn zen_mode_event_writes_canonical_shape() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        append_zen_mode_event("alpha", "off", "on", "user:cli").unwrap();
        append_zen_mode_event("alpha", "on", "paused", "user:hotkey").unwrap();
        append_zen_mode_event("bravo", "paused", "off", "system:crash-recovery").unwrap();

        let log = std::fs::read_to_string(events_log_path().unwrap()).unwrap();
        let lines: Vec<&str> = log.lines().collect();
        assert_eq!(lines.len(), 3);
        // Each line carries a `project=<name>` scope so the hub-global tail
        // can be filtered per-orchestrator. Shape: `<ts> project=<name>
        // mode=zen <prev> -> <new> reason=<source>`.
        assert!(lines[0].contains(" project=alpha mode=zen off -> on reason=user:cli"));
        assert!(lines[1].contains(" project=alpha mode=zen on -> paused reason=user:hotkey"));
        assert!(
            lines[2].contains(" project=bravo mode=zen paused -> off reason=system:crash-recovery")
        );

        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn task_event_sanitizes_whitespace_in_reason() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        append_task_event(
            "demo",
            "a",
            "default",
            Column::todo(),
            Column::done(),
            "user moved\nit",
        )
        .unwrap();
        let log = std::fs::read_to_string(events_log_path().unwrap()).unwrap();
        let lines: Vec<&str> = log.lines().collect();
        // The reason newline must not produce a torn line — the line keeps
        // going past `reason=` into the trailing category annotations.
        assert_eq!(lines.len(), 1);
        assert!(
            lines[0].contains(" reason=user_moved_it "),
            "line: {}",
            lines[0]
        );
        assert!(
            lines[0].ends_with(" to_category=done"),
            "line: {}",
            lines[0]
        );

        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn identifier_fields_cannot_inject_a_second_record() {
        // A task id or workflow name carrying a newline used to write a
        // second, attacker-shaped events.log line (task ids come from
        // filenames, workflow names from user-editable YAML frontmatter).
        // Every identifier field is now allowlist-sanitized, so the whole
        // event stays a single physical line and the injected token folds
        // to underscores.
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        // The injection payload: a newline followed by a forged
        // `workspace=... pane_alive=false` record the orchestrator would act
        // on. The trailing spaces would also shift token positions.
        let hostile_id = "evil\nworkspace=x pane_alive=false reason=pwned";
        let hostile_workflow = "wf\r\nmode=zen off -> on reason=user:hotkey";
        append_task_event(
            "demo",
            hostile_id,
            hostile_workflow,
            Column::todo(),
            Column::in_progress(),
            "assigned",
        )
        .unwrap();

        let log = std::fs::read_to_string(events_log_path().unwrap()).unwrap();
        let lines: Vec<&str> = log.lines().collect();
        // Exactly one record — the newline never tore the line in two.
        assert_eq!(lines.len(), 1, "log: {log:?}");
        let line = lines[0];
        // No raw injected key survives as its own token.
        assert!(
            !line.contains("pane_alive="),
            "forged record leaked into the line: {line}"
        );
        // The id and workflow appear folded to the allowlist.
        assert!(
            line.contains(" task=evil_workspace_x_pane_alive_false_reason_pwned "),
            "task id not sanitized: {line}"
        );
        assert!(
            line.contains(" workflow=wf__mode_zen_off_-__on_reason_user:hotkey "),
            "workflow not sanitized: {line}"
        );
        // The record still ends with the well-formed category annotations —
        // token positions weren't shifted.
        assert!(line.ends_with(" to_category=active"), "line: {line}");

        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn append_event_line_rejects_embedded_newlines() {
        // Last-line defense: even if a future caller forgets to sanitize a
        // field, the shared sink refuses a line carrying a newline rather
        // than writing a torn/forged second record.
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        let err = append_event_line("task=a\nworkspace=x pane_alive=false").unwrap_err();
        assert!(err.to_string().contains("newlines"), "{err}");
        assert!(!events_log_path().unwrap().exists());

        let err = append_event_line("task=a\rworkspace=x").unwrap_err();
        assert!(err.to_string().contains("newlines"), "{err}");

        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn concurrent_task_and_workspace_appends_dont_tear() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        const N: usize = 200;
        let task_thread = std::thread::spawn(|| {
            for i in 0..N {
                append_task_event(
                    "demo",
                    &format!("t{i:04}"),
                    "default",
                    Column::todo(),
                    Column::in_progress(),
                    "assigned",
                )
                .unwrap();
            }
        });
        let workspace_thread = std::thread::spawn(|| {
            for i in 0..N {
                let prev = if i == 0 {
                    None
                } else {
                    Some(WorkspaceState::Working)
                };
                append_workspace_event("demo", "alpha", prev, WorkspaceState::AwaitingInput)
                    .unwrap();
            }
        });
        task_thread.join().unwrap();
        workspace_thread.join().unwrap();

        let log = std::fs::read_to_string(events_log_path().unwrap()).unwrap();
        let lines: Vec<&str> = log.lines().collect();
        assert_eq!(
            lines.len(),
            2 * N,
            "expected {} lines, got {}",
            2 * N,
            lines.len()
        );

        let mut task_lines = 0usize;
        let mut workspace_lines = 0usize;
        for line in &lines {
            // No line should mix prefixes — that would mean an interleaved
            // write tore one record across another.
            assert!(line.contains(" -> "), "malformed: {line:?}");
            let has_task = line.contains(" task=");
            let has_workspace = line.contains(" workspace=");
            assert!(
                has_task ^ has_workspace,
                "torn or unrecognized line: {line:?}"
            );
            if has_task {
                task_lines += 1;
                assert!(
                    line.contains("reason="),
                    "task line missing reason: {line:?}"
                );
            } else {
                workspace_lines += 1;
            }
        }
        assert_eq!(task_lines, N);
        assert_eq!(workspace_lines, N);

        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn message_delivery_status_unknown_when_never_pushed() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        // No events at all — a status query must be Unknown, not an error.
        assert_eq!(
            message_delivery_status("m-never").unwrap(),
            MessageDelivery::Unknown
        );
        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn message_delivery_status_queued_after_push_without_ack() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        append_message_event("m-queued", "task-a").unwrap();
        assert_eq!(
            message_delivery_status("m-queued").unwrap(),
            MessageDelivery::Queued
        );
        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn message_delivery_status_delivered_after_worker_ack() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        append_message_event("m-ok", "task-a").unwrap();
        append_message_ack_event("m-ok", "task-a", "worker").unwrap();
        assert_eq!(
            message_delivery_status("m-ok").unwrap(),
            MessageDelivery::Delivered
        );
        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn message_delivery_status_timed_out_after_daemon_timeout() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        append_message_event("m-late", "task-a").unwrap();
        append_message_ack_event("m-late", "task-a", "timeout").unwrap();
        assert_eq!(
            message_delivery_status("m-late").unwrap(),
            MessageDelivery::TimedOut
        );
        std::env::remove_var("SHELBI_HOME");
    }

    /// The worker's ack is written unconditionally even after the daemon's
    /// reaper already synthesized `ack=timeout`, so a real delivery must win
    /// over a prior timeout regardless of line order. This is the correctness
    /// property `--wait` relies on when it keeps polling past a mid-wait
    /// timeout.
    #[test]
    fn message_delivery_status_delivered_wins_over_prior_timeout() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        append_message_event("m-race", "task-a").unwrap();
        append_message_ack_event("m-race", "task-a", "timeout").unwrap();
        append_message_ack_event("m-race", "task-a", "worker").unwrap();
        assert_eq!(
            message_delivery_status("m-race").unwrap(),
            MessageDelivery::Delivered
        );
        std::env::remove_var("SHELBI_HOME");
    }

    /// A `message=` token that is a prefix of the queried id (or vice-versa)
    /// must not match — the status query keys on the exact msg_id, so unrelated
    /// messages on the same stream never leak into another's verdict.
    #[test]
    fn message_delivery_status_matches_exact_id_only() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        append_message_event("m-100", "task-a").unwrap();
        append_message_ack_event("m-100", "task-a", "worker").unwrap();
        // A different id that shares a prefix must be Unknown, not Delivered.
        assert_eq!(
            message_delivery_status("m-1").unwrap(),
            MessageDelivery::Unknown
        );
        std::env::remove_var("SHELBI_HOME");
    }

    /// Regression guard for the garbled `2833840333762` (`2833840` + `333762`)
    /// cursor: `write_event_cursor` goes through `atomic_write`, which
    /// `create`-truncates a temp file and `rename`s it into place, so a shorter
    /// value fully replaces a longer one and concurrent writers never interleave
    /// their bytes into a concatenation.
    #[test]
    fn write_event_cursor_atomicity_never_concatenates() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        // Assert on the raw registry bytes: this is the writer's atomicity
        // property, isolated from the read-side legacy-cursor normalization
        // (which would rewrite a cursor sitting ahead of an empty log's head).
        let cursor_file = event_cursor_path("cur").unwrap();
        write_event_cursor("cur", 2_833_840).unwrap();
        write_event_cursor("cur", 333_762).unwrap();
        let raw = fs::read_to_string(&cursor_file).unwrap();
        assert_eq!(
            raw.trim(),
            "333762",
            "a shorter cursor must fully replace the longer prior value"
        );

        // Concurrent writers each land a whole value; the persisted file always
        // parses back to exactly one of them, never a splice of two.
        let writers: Vec<_> = (0..8u64)
            .map(|i| std::thread::spawn(move || write_event_cursor("cur", 1_000_000 + i).unwrap()))
            .collect();
        for w in writers {
            w.join().unwrap();
        }
        let final_cursor: u64 = fs::read_to_string(&cursor_file).unwrap().trim().parse().expect(
            "the cursor file must always hold one clean integer, never a concatenation of writes",
        );
        assert!(
            (1_000_000..1_000_008).contains(&final_cursor),
            "cursor {final_cursor} is not a clean single write"
        );

        std::env::remove_var("SHELBI_HOME");
        let _ = fs::remove_dir_all(&home);
    }

    /// Claiming records this process as the project's single event follower;
    /// releasing (while we still own it) clears the registry.
    #[test]
    fn event_follower_claim_records_owner_and_release_clears_it() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        assert_eq!(event_follower_owner("fol").unwrap(), None);
        let pid = claim_event_follower("fol").unwrap();
        assert_eq!(pid, std::process::id());
        assert_eq!(event_follower_owner("fol").unwrap(), Some(pid));

        release_event_follower("fol", pid).unwrap();
        assert_eq!(event_follower_owner("fol").unwrap(), None);

        std::env::remove_var("SHELBI_HOME");
        let _ = fs::remove_dir_all(&home);
    }

    /// A follower leaked by a prior session (its PID sitting in the registry)
    /// is superseded on the next claim: the newest follower takes the slot. The
    /// prior owner is signalled only when still alive; either way ownership
    /// transfers, which is what stops a leaked consumer from co-draining.
    #[test]
    fn event_follower_claim_supersedes_a_prior_owner() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        // A high, almost-certainly-unused PID stands in for the leaked prior
        // follower — claiming must not depend on it being alive, and using a
        // dead PID keeps the test from signalling any real process.
        let prior: u32 = 0x7fff_fff0;
        atomic_write(
            &event_follower_path("fol").unwrap(),
            prior.to_string().as_bytes(),
        )
        .unwrap();
        assert_eq!(event_follower_owner("fol").unwrap(), Some(prior));

        let pid = claim_event_follower("fol").unwrap();
        assert_eq!(pid, std::process::id());
        assert_eq!(event_follower_owner("fol").unwrap(), Some(pid));

        std::env::remove_var("SHELBI_HOME");
        let _ = fs::remove_dir_all(&home);
    }

    /// Windows: takeover terminates the prior follower outright, so a live pid
    /// is only killed when its start time matches the record. A record without
    /// one, or with another process's, leaves that process running (a real
    /// follower then exits itself on its next owner check).
    #[cfg(windows)]
    #[test]
    fn event_follower_claim_never_kills_an_unverified_pid() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        let mut child = std::process::Command::new("ping")
            .args(["-n", "300", "127.0.0.1"])
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let prior = child.id();
        let start = shelbi_core::platform::process_start_time(prior).unwrap();
        let path = event_follower_path("fol").unwrap();
        for body in [prior.to_string(), format!("{prior}\n{}", start + 1)] {
            atomic_write(&path, body.as_bytes()).unwrap();
            assert_eq!(event_follower_owner("fol").unwrap(), Some(prior));
            claim_event_follower("fol").unwrap();
            std::thread::sleep(std::time::Duration::from_millis(200));
            assert!(child.try_wait().unwrap().is_none(), "record {body:?} must not kill pid {prior}");
        }
        // The claim records this process with its start time.
        let own = std::process::id();
        let own_start = shelbi_core::platform::process_start_time(own).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), format!("{own}\n{own_start}"));
        assert_eq!(event_follower_owner("fol").unwrap(), Some(own));

        // A verified record is taken over.
        atomic_write(&path, format!("{prior}\n{start}").as_bytes()).unwrap();
        claim_event_follower("fol").unwrap();
        let _ = child.wait();

        std::env::remove_var("SHELBI_HOME");
        let _ = fs::remove_dir_all(&home);
    }

    /// A superseded follower calling `release` with its own (now stale) PID must
    /// not clobber the successor's claim — release only clears the registry when
    /// it still names the releaser.
    #[test]
    fn event_follower_release_leaves_a_successors_claim_intact() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        let current = claim_event_follower("fol").unwrap();
        let superseded_pid: u32 = 424_242; // an older follower that lost the slot
        release_event_follower("fol", superseded_pid).unwrap();
        assert_eq!(
            event_follower_owner("fol").unwrap(),
            Some(current),
            "releasing a stale PID must not clear the live owner"
        );

        std::env::remove_var("SHELBI_HOME");
        let _ = fs::remove_dir_all(&home);
    }

    /// A garbled/partial registry (the follower-file analogue of the cursor
    /// concatenation bug) reads as unowned rather than erroring, so at worst one
    /// redundant claim happens — never a wedged follower.
    #[test]
    fn event_follower_owner_treats_garbled_registry_as_unowned() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        atomic_write(&event_follower_path("fol").unwrap(), b"not-a-pid\n").unwrap();
        assert_eq!(event_follower_owner("fol").unwrap(), None);

        std::env::remove_var("SHELBI_HOME");
        let _ = fs::remove_dir_all(&home);
    }
}
