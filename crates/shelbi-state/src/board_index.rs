//! The hub-owned board index (`<project_dir>/board-index.json`).
//!
//! Phase 1 of `Plans/github-issue-caching-and-rate-limits.md` §5 makes the
//! `shelbi daemon` the single board reader per hub: one refresh loop per open
//! project reads the board through the store and publishes it here, and every
//! *list* consumer (sidebar, Issues board, pollers, `events next`, `zen scan`,
//! `issue list`) reads this file instead of hitting GitHub on its own cadence.
//!
//! This module owns the file's **format and IO** — the type, the atomic write,
//! the read, and the change-count diff the daemon uses to decide whether a
//! refresh is worth an events.log line. The refresh *loop* and the
//! `refresh-board` hub message live in the daemon (`shelbi-cli`); the consumer
//! read-through lands in a later slice (`gh-cache-p1-consumers-read-index`).
//!
//! ## Relationship to `board-snapshot.json`
//!
//! [`crate::issue_cache`] already persists a per-process `board-snapshot.json`
//! (a bare `Vec<IssueFile>`) so a cold process paints its last-known board
//! without a blocking sweep. The board index is the hub-wide successor: it
//! wraps the same board data in a freshness/quota envelope (`fetched_at`,
//! `stale`, and the token's `remaining`/`reset`) so a consumer can render
//! "stale, last refreshed HH:MM" and a governor can read the budget without a
//! second call. The two coexist during the migration; consumers move to the
//! index in a follow-up.
//!
//! ## Why the board is `Vec<IssueFile>` and not per-field entries
//!
//! The plan's index carries `number`, `id`, `title`, `labels`, `state`,
//! `updated_at` and the fenced metadata block. In Phase 1 the daemon still
//! reads **through the store** ([`crate::issue_store::IssueStore::list_open`]),
//! which yields [`IssueFile`]s — id, title, column (the status/state), priority
//! and the metadata block all ride along, losslessly. GitHub's `number` and raw
//! `labels` are not surfaced by the store trait yet; Phase 2's GraphQL reader
//! adds them. Storing the `IssueFile` list keeps this slice honest (it persists
//! exactly what the store produced) and lossless (nothing a consumer needs is
//! dropped), and matches the shape every list consumer already understands.

use std::path::{Path, PathBuf};
use std::time::Duration;

use chrono::{DateTime, Local, Utc};
use serde::{Deserialize, Serialize};

use shelbi_core::{IssueTrackerBackend, IssueTrackerConfig, Result};

use crate::issue_store::BoardState;
use crate::IssueFile;

/// Basename of the hub-owned board index, under the project's state dir
/// (`<shelbi-root>/projects/<project>/`). JSON so a torn write is a clean parse
/// failure (→ treated as absent), not silently-valid garbage — the same
/// discipline [`crate::issue_cache`] uses for `board-snapshot.json`.
pub const BOARD_INDEX_FILE: &str = "board-index.json";

/// The on-disk shape version of a [`BoardIndex`]. Bump this whenever the
/// persisted format changes in a way an older reader would misinterpret: a
/// published file whose `schema_version` is not this constant is treated as
/// absent (a cold read replaces it), rather than read field-by-field against a
/// changed struct with serde defaults papering over the difference. `0` is the
/// value a pre-identity file deserializes to (the field is absent), so it never
/// matches and every such file is re-read cold on the next tick.
///
/// Bumped 1 → 2 when each [`IssueFile`] gained `tracker_assignees` and the index
/// gained [`BoardIndex::viewer_login`] (external-tracker Zen ownership gating): a
/// v1 index carries neither, so every issue would read back as unassigned and the
/// authenticated login as absent — making Zen fail closed indefinitely. Forcing a
/// v1 index cold means the daemon refetches the board (now selecting assignees)
/// and the viewer login on the next tick, instead of the stale file masquerading
/// as "nothing is owned by the user".
///
/// Bumped 2 → 3 when each [`IssueFile`] gained `home` (where the issue lives,
/// with its tracker identifier and url): a v2 index carries none, so every
/// tracker issue would read back as local. A v2 index reads cold and the daemon
/// refills it on its next tick.
pub const BOARD_INDEX_SCHEMA_VERSION: u32 = 3;

/// The host-qualified repository identity stamped on a board index for a GitHub
/// `owner/repo` selector: `github.com/<owner>/<repo>`. github.com is the only
/// supported host, so the host segment is a literal — there is no GHES host key.
/// One place builds the string so the daemon (which stamps it) and every reader
/// (which validates against it) can never drift.
pub fn github_board_repo(repo: &str) -> String {
    format!("github.com/{repo}")
}

/// The board-index identity stamped for a Linear project:
/// `linear:<team>[/project:<p>][/label:<l>][/assignee:<a>]`, from the filters
/// as written (trimmed, lowercased). The filters define the board, so changing
/// any of them changes the identity and the old index stops serving.
pub fn linear_board_repo(conn: &shelbi_core::LinearConnection) -> String {
    let norm = |s: &str| s.trim().to_lowercase();
    let mut out = format!("linear:{}", norm(&conn.team));
    for (key, value) in [
        ("project", conn.project_ref()),
        ("label", conn.label_ref()),
        ("assignee", conn.assignee_ref()),
    ] {
        if let Some(v) = value {
            out.push_str(&format!("/{key}:{}", norm(v)));
        }
    }
    out
}

/// The board-index repository identity a project's tracker config implies, or
/// `None` for a backend that publishes no index (`file_system`, and the
/// not-yet-resolvable `jira` stub). GitHub stamps its `owner/repo`, Linear
/// its team and filters ([`linear_board_repo`]). Used by every config-holding read path to decide
/// whether a published index describes the repository this project is now
/// pointed at; a mismatch means the file is another repository's board and is
/// treated as absent.
pub fn expected_board_repo(cfg: &IssueTrackerConfig) -> Option<String> {
    match cfg.backend {
        IssueTrackerBackend::Github => cfg.github.as_ref().map(|g| github_board_repo(&g.repo)),
        IssueTrackerBackend::Linear => cfg.linear.as_ref().map(linear_board_repo),
        IssueTrackerBackend::FileSystem | IssueTrackerBackend::Jira => None,
    }
}

/// The hub-owned, on-disk board index for one project.
///
/// Written by the daemon's refresh loop and read by every list consumer. The
/// `board` is the open-issue set exactly as the store produced it; the envelope
/// fields describe *this* read's freshness and the token budget behind it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BoardIndex {
    /// The open board as read through the store: each [`IssueFile`] carries id,
    /// title, column (status/state), priority and the fenced metadata block.
    /// See the module docs for why this is a `Vec<IssueFile>` rather than
    /// per-field index entries in Phase 1.
    pub board: Vec<IssueFile>,
    /// The backend's native issue `number` for each open issue, keyed by shelbi
    /// id. This is the id→number map the single-issue fetch path resolves
    /// through (`Plans/github-issue-caching-and-rate-limits.md` §3): a `get(id)`
    /// on a remote backend looks the number up here and fetches that one issue in
    /// a single request, falling back to a label search only for an id the open
    /// index does not carry (a done task, or one added since the last tick).
    /// Empty on the `file_system` backend (no per-issue number) and on an index
    /// written by a pre-Phase-2 daemon, both of which force the search fallback.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub numbers: std::collections::BTreeMap<String, i64>,
    /// RFC3339 timestamp of the read that produced `board`. Advances every tick
    /// (the daemon rewrites the file each refresh), so a consumer reads it — or
    /// the file mtime — as the freshness signal.
    pub fetched_at: String,
    /// True when this index is known to lag the backend — a refresh failed and
    /// the previous board was carried forward. A fresh successful read clears
    /// it. Consumers render a "stale" banner on this; destructive poller
    /// actions must refuse to act on a `stale` index (Phase 3 wires that rule).
    #[serde(default)]
    pub stale: bool,
    /// Remaining API budget on the token behind the last read, when known.
    /// `None` on the Phase 1 REST path (the rate-limit headers aren't parsed
    /// until the Phase 3 governor); populated once the reader surfaces them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remaining: Option<u64>,
    /// Unix epoch seconds at which the token's budget resets, when known. Same
    /// `None`-until-Phase-3 story as [`remaining`](Self::remaining).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reset: Option<i64>,
    /// True when the last refresh that produced this board came from the REST
    /// fallback rather than the GraphQL path (a GHES host without `filterBy.since`,
    /// a missing GraphQL scope, or a transport blip). `shelbi status` reports it as
    /// the active read path (Phase 3 §6). Defaults false — a GraphQL read, or an
    /// index written by a pre-Phase-3 daemon.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub rest_fallback: bool,
    /// The effective refresh cadence, in seconds, the daemon was actually ticking
    /// at when it published this index. Readers derive their staleness threshold
    /// from this rather than the project's *configured* cadence, so a healthy hub
    /// the budget governor has throttled (ticking at `slow_refresh_secs`, four
    /// times the configured default) never renders stale for the gap between the
    /// two. Stamped by the daemon's successful refresh only; a manual
    /// `refresh-board` carries the last governed value forward rather than resetting
    /// it. `None` on an index written by a pre-change daemon and on a test-built
    /// index, both of which fall back to the configured cadence — exactly today's
    /// behavior.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interval_secs: Option<u64>,
    /// Host-qualified repository this index describes
    /// (`github.com/<owner>/<repo>`), stamped by the daemon on every publish so a
    /// reader can prove the file belongs to the repository the project is now
    /// pointed at. `None` on a pre-identity file (the field is absent) and on a
    /// test-built index that left the identity unset; either way it fails the
    /// [`identity_matches`](Self::identity_matches) check and the file does not
    /// serve. See [`expected_board_repo`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo: Option<String>,
    /// On-disk format version — [`BOARD_INDEX_SCHEMA_VERSION`] for anything this
    /// build wrote. A pre-identity file has no such field and deserializes to
    /// `0`, which never matches, so it is treated as absent and re-read cold.
    #[serde(default)]
    pub schema_version: u32,
    /// RFC3339 timestamp of the last **full cold read** (the paginated open-board
    /// query that rebuilds the whole open set), as opposed to an incremental
    /// delta tick. Carried forward unchanged by incremental ticks and reset to
    /// `fetched_at` on a cold one, so the daemon can schedule a cold read at least
    /// every ten minutes — the reconcile that drops a hard-deleted or transferred
    /// issue an incremental delta can never surface. Survives a daemon restart
    /// because it lives on the published file, not in loop state. `None` on a
    /// pre-schedule file forces the next tick cold, which then stamps it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_cold_read: Option<String>,
    /// The login of the account the backend token is authenticated as — "the
    /// user" for Zen ownership gating on an external tracker. The daemon captures
    /// it on each GraphQL board read (GitHub's `viewer { login }`, which rides
    /// along for free) and stamps it here, so the heartbeat-cadence Zen scan reads
    /// the login straight off this file and adds no GitHub request per tick. A
    /// login the current read didn't resurface (the REST fallback, which carries
    /// no `viewer`) is carried forward from the previous index rather than cleared.
    /// `None` on the `file_system` backend (no tracker identity), on a pre-v2 file,
    /// and until the first GraphQL read lands — in which case the Zen scan fails
    /// closed (nothing eligible) rather than promoting issues it can't attribute.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub viewer_login: Option<String>,
    /// The fingerprint of the board rules this board was published under
    /// ([`crate::board_rules::rules_fingerprint`]). When the project's rules
    /// no longer hash to it, the daemon re-evaluates the scan cache and
    /// republishes without a tracker call. `None` for a backend that applies
    /// no rules and on an index written before rules.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rules_fingerprint: Option<String>,
    /// For each issue on the board through an include rule, the rules that
    /// matched it (`Plans/tracker-matching-rules.md` §2.4, §5). Keyed by shelbi
    /// id like [`numbers`](Self::numbers); empty when there are no include
    /// rules.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub matched: std::collections::BTreeMap<String, Vec<String>>,
    /// Issues on the board although they no longer match the rules, because
    /// work has started on them (the user's decision U4): shown with a "No
    /// longer matches" note until they're done or move back to backlog/ready.
    #[serde(default, skip_serializing_if = "std::collections::BTreeSet::is_empty")]
    pub held: std::collections::BTreeSet<String>,
    /// Issues that left the board because they stopped matching (still open
    /// on the tracker), with when, kept for [`LEFT_RETENTION`]. A reader that
    /// finds an issue missing checks here before treating it as gone (plan
    /// D15): unmatched is not deleted.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub left: std::collections::BTreeMap<String, String>,
    /// Rules the board couldn't apply as written, with the reason: an exclude
    /// rule naming something that no longer exists is ignored (U10), project
    /// conditions without `read:project`. Settings, lint and the board notice
    /// read these.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rule_notices: Vec<crate::board_rules::RuleNotice>,
    /// The board rules this board was published under, as written (empty with
    /// none). With [`rules_resolution`](Self::rules_resolution) and
    /// [`facts`](Self::facts), what explains any board issue without an API
    /// call (`Plans/tracker-matching-rules.md` §5).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rules: Vec<shelbi_core::matching::BoardRule>,
    /// The resolution the rules were evaluated with.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rules_resolution: Option<shelbi_core::matching::Resolution>,
    /// What the rules evaluated for each issue on the board, keyed by shelbi
    /// id. Empty with no rules.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub facts: std::collections::BTreeMap<String, shelbi_core::matching::IssueFacts>,
    /// The workflow and agent rules the board rules give each issue on the
    /// board, for the issues they give any
    /// ([`crate::board_rules::RulesRead::settings`]). Read through
    /// [`crate::issue_rules`], never on its own.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub settings: std::collections::BTreeMap<String, shelbi_core::matching::ResolvedAttrs>,
    /// How the board was read cold: the repo scan, or (past
    /// [`crate::github_search::SEARCH_THRESHOLD`] open issues) a search for
    /// the rules' issues, with whether the search hit its result cap. `None`
    /// on a backend with one way to read and on an index written before
    /// search pushdown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read_strategy: Option<crate::board_rules::StrategyRead>,
    /// Ids that more than one open issue has, with those issues' numbers. None
    /// of them is on [`board`](Self::board), and the store refuses the id until
    /// one label is removed ([`shared_id_text`]).
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub shared_ids: std::collections::BTreeMap<String, Vec<i64>>,
}

/// What to say about an id that several open issues have: which issues, and how
/// to fix it.
pub fn shared_id_text(id: &str, numbers: &[i64]) -> String {
    let refs: Vec<String> = numbers.iter().map(|n| format!("#{n}")).collect();
    let two = refs.len() == 2;
    let issues = match refs.split_last() {
        Some((last, rest)) if !rest.is_empty() => format!("{} and {last}", rest.join(", ")),
        _ => refs.join(""),
    };
    let label = crate::github_store::id_label(id);
    // An id that is one issue's own number: only the others have it by label.
    let fix = match numbers.iter().find(|n| n.to_string() == id) {
        Some(own) => format!("Remove the label `{label}` from every issue but #{own}: it then goes by its own number"),
        None if two => format!(
            "Keep the label `{label}` on the one it belongs to and remove it from the other, which then goes by \
             its number"
        ),
        None => format!(
            "Keep the label `{label}` on the one it belongs to and remove it from the rest, which then go by \
             their numbers"
        ),
    };
    let (all, none) = if two { ("both", "neither") } else { ("all", "none of them") };
    format!("Issues {issues} {all} have the id `{id}`, so Shelbi acts on {none}. {fix}")
}

/// How long an issue that stopped matching stays in [`BoardIndex::left`]: one
/// reconcile period, long enough that no reader mistakes it for deleted.
pub const LEFT_RETENTION: Duration = Duration::from_secs(600);

impl BoardIndex {
    /// Build a fresh index from a board just read from the backend:
    /// `fetched_at` is now, `stale` is false, and the budget fields are unset.
    /// The convenience shape for a read that surfaces no budget or timestamp of
    /// its own; the GraphQL board path uses [`BoardIndex::fresh_at`] to carry the
    /// budget and a pre-read watermark.
    pub fn fresh(board: Vec<IssueFile>) -> Self {
        Self::fresh_at(board, Vec::new(), Utc::now().to_rfc3339(), None, None)
    }

    /// Build a fresh (non-stale) index with an explicit `fetched_at` and the
    /// token budget the read observed.
    ///
    /// `fetched_at` is captured by the daemon **before** it issues the read, so
    /// it is a safe lower bound on the backend state this index reflects: the
    /// next incremental tick uses it as the `since` watermark, and an update that
    /// lands while this read is in flight (`updated_at >= fetched_at`) is caught
    /// on that next tick rather than skipped. `remaining` / `reset` are the
    /// GraphQL `rateLimit` numbers, `None` when the backend didn't surface them.
    pub fn fresh_at(
        board: Vec<IssueFile>,
        numbers: Vec<(String, i64)>,
        fetched_at: String,
        remaining: Option<u64>,
        reset: Option<i64>,
    ) -> Self {
        Self {
            board,
            numbers: numbers.into_iter().collect(),
            last_cold_read: Some(fetched_at.clone()),
            fetched_at,
            stale: false,
            remaining,
            reset,
            rest_fallback: false,
            // The refresh cadence is a governor decision the daemon's publish path
            // stamps; a freshly constructed index (a test, a seed) records none and
            // reads back through the configured-cadence fallback.
            interval_secs: None,
            // A freshly constructed index is by definition the current on-disk
            // shape. The repository identity is left unset here — the daemon's
            // publish path stamps it from the project's tracker config; a
            // test-built index that wants to read as valid stamps it itself.
            repo: None,
            schema_version: BOARD_INDEX_SCHEMA_VERSION,
            // The authenticated login is a daemon-publish concern (captured from
            // the GraphQL board read); a freshly constructed index records none.
            viewer_login: None,
            // Board-rule state is stamped by the daemon's publish.
            rules_fingerprint: None,
            matched: Default::default(),
            held: Default::default(),
            left: Default::default(),
            rule_notices: Vec::new(),
            rules: Vec::new(),
            rules_resolution: None,
            facts: Default::default(),
            settings: Default::default(),
            read_strategy: None,
            shared_ids: Default::default(),
        }
    }

    /// What the board rules made of this board, for explaining an issue on it
    /// ([`crate::board_rules::BoardMembership`]). `None` when the board was
    /// published under no rules.
    pub fn membership(&self) -> Option<crate::board_rules::BoardMembership> {
        if self.rules.is_empty() {
            return None;
        }
        Some(crate::board_rules::BoardMembership {
            rules: self.rules.clone(),
            resolution: self.rules_resolution.clone().unwrap_or_default(),
            matched: self.matched.clone(),
            held: self.held.clone(),
            facts: self.facts.clone(),
            settings: self.settings.clone(),
        })
    }

    /// The board notice (non-blocking) for rules the board couldn't apply and
    /// issues that share an id, or `None` when there is nothing to say.
    pub fn rules_notice(&self) -> Option<String> {
        // A search that hit its result cap comes first: the board is missing
        // issues the rules match (`Plans/tracker-matching-rules.md` §2.2).
        let cap = self.read_strategy.as_ref().and_then(|s| s.cap_notice());
        let rules = match self.rule_notices.as_slice() {
            [] => None,
            [one] => Some(one.describe()),
            many => {
                let mut rules: Vec<&str> = Vec::new();
                for n in many {
                    if !rules.contains(&n.rule.as_str()) {
                        rules.push(&n.rule);
                    }
                }
                Some(format!("{} board rules can't be applied ({})", rules.len(), rules.join(", ")))
            }
        };
        let shared = self.shared_ids.iter().next().map(|(id, numbers)| {
            let text = shared_id_text(id, numbers);
            match self.shared_ids.len() - 1 {
                0 => text,
                more => format!("{text} ({more} more shared)"),
            }
        });
        let parts: Vec<String> = [cap, shared, rules].into_iter().flatten().collect();
        (!parts.is_empty()).then(|| parts.join(" · "))
    }

    /// Whether `id` left this board within [`LEFT_RETENTION`] because it
    /// stopped matching the rules (it is still open on the tracker).
    pub fn left_unmatched(&self, id: &str) -> bool {
        self.left.contains_key(id)
    }

    /// Whether this index's stamped identity matches `expected_repo` and the
    /// current [`BOARD_INDEX_SCHEMA_VERSION`] — the gate every rendering and
    /// id-resolution read applies before trusting the file. A schema mismatch, a
    /// `repo` that differs from `expected_repo`, or an unstamped index (a
    /// pre-identity file, or a retargeted project) all fail, so the file is
    /// treated exactly as absent. `expected_repo` is `None` only for a backend
    /// that stamps no identity, which then matches only an equally unstamped
    /// index.
    pub fn identity_matches(&self, expected_repo: Option<&str>) -> bool {
        self.schema_version == BOARD_INDEX_SCHEMA_VERSION && self.repo.as_deref() == expected_repo
    }
}

/// The on-disk board-index path for `project`, under its state dir. Errors only
/// when the shelbi root can't be resolved or the name is invalid — the same
/// validation [`crate::project_dir`] applies to every per-project state path.
pub fn board_index_path(project: &str) -> Result<PathBuf> {
    Ok(crate::project_dir(project)?.join(BOARD_INDEX_FILE))
}

/// Basename of the sidecar recording the last board-refresh failure for a
/// project, alongside `board-index.json`. Its presence means the daemon's most
/// recent refresh tick for this project failed and no fresh index landed; a
/// successful tick removes it. `shelbi status` / `shelbi doctor` read it to
/// explain a cold or aging board ("last error: no auth token found …").
pub const BOARD_REFRESH_ERROR_FILE: &str = "board-refresh-error.json";

/// The last board-refresh failure the daemon recorded for a project: the error
/// text and when it was recorded. Written on a failing tick, cleared on the next
/// success, so its mere presence marks an in-progress failure episode.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BoardRefreshError {
    /// The failure text, single-lined and length-capped for a status line.
    pub error: String,
    /// RFC3339 timestamp of when the failure was first recorded this episode.
    pub at: String,
}

/// The on-disk path of `project`'s board-refresh error sidecar.
pub fn board_refresh_error_path(project: &str) -> Result<PathBuf> {
    Ok(crate::project_dir(project)?.join(BOARD_REFRESH_ERROR_FILE))
}

/// Collapse a multi-line / oversized error into a single status-safe line: run
/// whitespace together and cap the length so a status line and an events.log
/// record stay one tidy line.
pub(crate) fn sanitize_refresh_error(error: &str) -> String {
    let one_line = error.split_whitespace().collect::<Vec<_>>().join(" ");
    const MAX: usize = 240;
    if one_line.chars().count() > MAX {
        one_line.chars().take(MAX - 1).collect::<String>() + "…"
    } else {
        one_line
    }
}

/// Record a failing board refresh for `project`, returning `true` when this
/// **starts** a new failure episode (no error sidecar was present) and `false`
/// when one was already recorded (the episode is ongoing). The caller uses the
/// return to warn / disclose exactly once per episode rather than every tick.
/// The `at` timestamp is preserved across an ongoing episode so it reflects when
/// the failures began, not the latest tick.
pub fn record_board_refresh_error(project: &str, error: &str) -> Result<bool> {
    let path = board_refresh_error_path(project)?;
    let existing = read_board_refresh_error(project);
    let new_episode = existing.is_none();
    let at = existing.map(|e| e.at).unwrap_or_else(|| Utc::now().to_rfc3339());
    let record = BoardRefreshError {
        error: sanitize_refresh_error(error),
        at,
    };
    let bytes = serde_json::to_vec_pretty(&record)
        .map_err(|e| shelbi_core::Error::Other(format!("serializing board refresh error: {e}")))?;
    crate::atomic_write(&path, &bytes)?;
    Ok(new_episode)
}

/// Read `project`'s last recorded board-refresh error, or `None` when the last
/// tick succeeded (no sidecar), the file is unreadable, or it is torn/corrupt.
pub fn read_board_refresh_error(project: &str) -> Option<BoardRefreshError> {
    let path = board_refresh_error_path(project).ok()?;
    let bytes = std::fs::read(&path).ok()?;
    serde_json::from_slice(&bytes).ok()
}

/// Clear `project`'s board-refresh error sidecar after a successful tick. A
/// missing file is success (idempotent); any other removal error propagates so a
/// genuinely stuck sidecar isn't silently ignored.
pub fn clear_board_refresh_error(project: &str) -> Result<()> {
    let path = board_refresh_error_path(project)?;
    match std::fs::remove_file(&path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(shelbi_core::Error::Other(format!(
            "removing board refresh error {}: {e}",
            path.display()
        ))),
    }
}

/// Persist `index` to `project`'s board-index file atomically (temp file +
/// rename via [`crate::atomic_write`]), so a daemon killed mid-write leaves
/// either the old index or the new one, never a truncated file.
///
/// Holds the sibling `board-index.json.lock` for the duration of the write, so
/// this is a full-snapshot, last-writer-wins publish: any concurrent writer's
/// change is silently reverted. Reserve it for publishing an index constructed
/// from scratch (tests, seeding); every read-modify-replace mutator must route
/// through [`update_board_index`] (or the in-module locked helpers) so the read
/// and the publish sit inside one critical section and no update is lost.
pub fn write_board_index(project: &str, index: &BoardIndex) -> Result<()> {
    let path = board_index_path(project)?;
    let _lock = crate::acquire_file_lock(&crate::sibling_lock_path(&path))?;
    write_board_index_to(&path, index)
}

/// Serialize and atomically write `index` at `path`. Callers must already hold
/// the board-index lock — this is the unlocked inner writer the locked entry
/// points ([`write_board_index`], [`update_board_index`], the in-module
/// helpers) delegate to from inside their critical section, so it never
/// re-acquires the non-reentrant flock.
fn write_board_index_to(path: &Path, index: &BoardIndex) -> Result<()> {
    let bytes = serde_json::to_vec_pretty(index)
        .map_err(|e| shelbi_core::Error::Other(format!("serializing board index: {e}")))?;
    crate::atomic_write(path, &bytes)
}

/// Locked read-modify-publish on `project`'s board index: acquires the sibling
/// `board-index.json.lock`, reads the current index (via the lock-free
/// [`read_board_index_at`]), hands it to `f`, and — when `f` returns
/// `Some(index)` — publishes it through the unlocked inner writer, all inside
/// one critical section so a concurrent writer's update is never lost. `f`
/// returning `None` writes nothing (the read observed nothing to change).
///
/// The lock covers the read as well as the publish: a mutator that read outside
/// this section would merge its delta onto a stale base and clobber the other
/// writer's change under the lock, which is exactly the bug this serializes
/// away. `f` must not call another board-index mutator for the same project —
/// the flock is not reentrant and the nested acquire would deadlock.
fn with_board_index_lock<R>(
    project: &str,
    f: impl FnOnce(Option<BoardIndex>) -> Result<(Option<BoardIndex>, R)>,
) -> Result<R> {
    let path = board_index_path(project)?;
    let _lock = crate::acquire_file_lock(&crate::sibling_lock_path(&path))?;
    let current = read_board_index_at(&path);
    let (updated, out) = f(current)?;
    if let Some(index) = updated {
        write_board_index_to(&path, &index)?;
    }
    Ok(out)
}

/// Locked read-modify-publish the daemon's refresh publishes through — the
/// board-index twin of [`crate::update_state`], for a caller (the daemon lives
/// in `shelbi-cli` and can't see [`crate::acquire_file_lock`]) that must
/// reconcile a just-read board against the *current* index and publish, without
/// a lost update.
///
/// Acquires the sibling lock, reads the current index, hands it to `f`,
/// publishes the [`BoardIndex`] `f` returns through the unlocked inner writer,
/// drops the guard, and returns `f`'s `R`. `R` is what carries a change count
/// (or any other summary) back out so the caller can append its events.log line
/// **after** the guard has dropped — no lock is ever held across an events
/// append, a network call, or a subprocess spawn. `f` runs entirely inside the
/// critical section, so it must do none of those itself and must not call
/// another board-index mutator for the same project (the flock is not
/// reentrant).
pub fn update_board_index<R>(
    project: &str,
    f: impl FnOnce(Option<BoardIndex>) -> Result<(BoardIndex, R)>,
) -> Result<R> {
    with_board_index_lock(project, |current| {
        let (index, out) = f(current)?;
        Ok((Some(index), out))
    })
}

/// Read and parse `project`'s board index. A missing file, an unreadable file,
/// or a torn/corrupt one (truncated mid-write, invalid JSON) all resolve to
/// `None` — the daemon treats that as "no prior index" (everything counts as
/// changed) and a consumer treats it as a cache miss, never an error.
pub fn read_board_index(project: &str) -> Option<BoardIndex> {
    let path = board_index_path(project).ok()?;
    read_board_index_at(&path)
}

/// [`read_board_index`] against an explicit path — the daemon reads by project
/// name; tests read a temp path directly.
pub fn read_board_index_at(path: &Path) -> Option<BoardIndex> {
    let bytes = std::fs::read(path).ok()?;
    serde_json::from_slice(&bytes).ok()
}

/// Read `project`'s board index **only when its stamped identity matches**
/// `expected_repo` and the current [`BOARD_INDEX_SCHEMA_VERSION`]. A mismatched
/// or unstamped index — a project retargeted to a different repository, a
/// pre-identity file, or a future schema — reads as `None`, exactly as a missing
/// file does, so no rendering or id-resolution path ever serves another
/// repository's rows or a stale id→number map. Every read that renders a board
/// or resolves an id routes through this; the unvalidated [`read_board_index`]
/// stays for the daemon's own reconcile (which validates the identity itself as
/// part of the publish) and the read-modify-write mutators.
pub fn read_valid_board_index(project: &str, expected_repo: Option<&str>) -> Option<BoardIndex> {
    read_board_index(project).filter(|idx| idx.identity_matches(expected_repo))
}

/// The tracker's issue number for each open issue of `project`, keyed by
/// shelbi id ([`BoardIndex::numbers`]), read only when the index's identity and
/// schema are current. Empty for a local (file-system) backend, which has no
/// per-issue number, and for a missing or mismatched index. The sidebar labels
/// its review rows with these (`#401`).
pub fn read_board_index_numbers(
    project: &str,
    cfg: &IssueTrackerConfig,
) -> std::collections::BTreeMap<String, i64> {
    if !cfg.backend.is_remote() {
        return Default::default();
    }
    let expected = expected_board_repo(cfg);
    read_valid_board_index(project, expected.as_deref())
        .map(|idx| idx.numbers)
        .unwrap_or_default()
}

/// The authenticated account login the daemon stamped on `project`'s board index
/// ([`BoardIndex::viewer_login`]), read only when the index's identity and schema
/// are current. This is the zero-extra-API-call source the Zen ownership gate
/// reads to learn "who the user is" on an external tracker: a mismatched, stale
/// (pre-v2), or missing index — or one the daemon hasn't yet stamped a login onto
/// — returns `None`, and the gate fails closed. The `cfg` supplies the expected
/// repository identity so one project never reads another's (or a retargeted
/// project's) login.
pub fn read_board_index_viewer_login(
    project: &str,
    cfg: &IssueTrackerConfig,
) -> Result<Option<String>> {
    let expected = expected_board_repo(cfg);
    Ok(read_valid_board_index(project, expected.as_deref()).and_then(|idx| idx.viewer_login))
}

/// One **open** issue from the daemon-published board index, for a remote
/// backend: the zero-API-call lookup a per-tick probe takes before falling back
/// to a live `get`.
///
/// Serves the issue whatever the index's freshness (warm or stale), so it is
/// only for callers that read slow-changing fields (the card's workflow, its
/// title) and tolerate a tick of lag; a correctness-critical read (dispatch, a
/// transition) keeps the live `get`. The local assignment overlay is folded in,
/// since the index's `assigned_to` is captured at publish time. `None` for a
/// `file_system` backend (its `get` is already a cheap file read), for a
/// missing / torn / identity-mismatched index, and for an id the open index
/// does not carry (a closed issue, or one added since the last tick), so the
/// caller's live read still covers those.
pub fn indexed_issue(project: &str, cfg: &IssueTrackerConfig, id: &str) -> Option<IssueFile> {
    if !cfg.backend.is_remote() {
        return None;
    }
    let expected = expected_board_repo(cfg);
    let mut tf = read_valid_board_index(project, expected.as_deref())?
        .board
        .into_iter()
        .find(|tf| tf.task.id == id)?;
    tf.task.assigned_to = crate::get_task_assignment(project, id).ok().flatten();
    Some(tf)
}

/// The shared read every **list** consumer uses instead of sweeping the backend
/// itself: the board the daemon published, tagged with its freshness. This is
/// the consumer-side half of `Plans/github-issue-caching-and-rate-limits.md` §5
/// — the sidebar, Issues board, workspace pollers, `zen scan`, the orchestrator
/// drain and `issue list` / `status` / `workspace list` all route their board
/// reads through here.
///
/// For a **remote** project the daemon is the single board reader per hub, so
/// this returns the persisted `board-index.json` and **never touches the
/// backend** — a consumer running inside a `shelbi __sidebar` / `__tasks` pane
/// spawns no `gh api` of its own. The index's `stale` flag and the age of its
/// `fetched_at` (against the project's refresh cadence) decide
/// [`BoardState::Warm`] vs [`BoardState::Stale`]; a missing or torn file is
/// [`BoardState::Cold`] (the daemon publishes one within a tick or two of the
/// hub opening).
///
/// For a **local** (`file_system`) project there is no daemon and no index — the
/// board is a cheap, authoritative directory read, so this returns
/// [`BoardState::Warm`] straight from disk, exactly as before.
pub fn read_board(project: &str) -> Result<BoardState> {
    let cfg = crate::load_project(project)?.issue_tracker;
    read_board_with_cfg(project, &cfg)
}

/// [`read_board`] for a caller that already holds the resolved
/// [`IssueTrackerConfig`] (a poll or render path with a `&Project` in hand),
/// saving the per-read project-YAML load.
pub fn read_board_with_cfg(project: &str, cfg: &IssueTrackerConfig) -> Result<BoardState> {
    if !cfg.backend.is_remote() {
        // Local board: a directory scan is cheap and always authoritative, and
        // there is no daemon-owned index to read. Serve it warm.
        let store = crate::issue_store::build_store(project, cfg)?;
        return Ok(BoardState::Warm(store.list_open()?));
    }
    with_local_half(project, board_state_from_index(project, cfg, cfg.refresh_interval_secs()))
}

/// A tracker project's board is the published (tracker-only) index plus the
/// local issues on disk (`Plans/tracker-per-workflow.md` D6), in one merged
/// order. Freshness is the tracker half's: a cold index stays cold.
fn with_local_half(project: &str, state: BoardState) -> Result<BoardState> {
    Ok(match state {
        BoardState::Cold => BoardState::Cold,
        BoardState::Warm(t) => {
            BoardState::Warm(crate::split_store::merge_halves(crate::split_store::local_open(project)?, t))
        }
        BoardState::Stale(t) => {
            BoardState::Stale(crate::split_store::merge_halves(crate::split_store::local_open(project)?, t))
        }
    })
}

/// Re-resolve every tracker issue's `assigned_to` in `board` from the local
/// assignment overlay, for a **remote** backend. A no-op for a `file_system`
/// backend, and for a tracker project's local issues: their assignment lives in
/// the card frontmatter the board was read from, which the overlay never holds.
///
/// On a remote (GitHub) board, assignment is local routing that lives only in
/// the overlay (`assignments/<id>`); the published index's `assigned_to` is a
/// fold of that overlay captured at publish time, so it can lag a fresh review
/// load (an overlay write never bumps a GitHub `updatedAt`, and a stale / parked
/// daemon stops re-publishing entirely). A consumer that decides slot ownership
/// from the index alone then reads a serving review slot as unowned: `shelbi
/// workspace list` calls it an `orphaned session` and the sidebar drops it from
/// the Ready-for-Review nav. Folding the overlay here resolves ownership the way
/// `issue show` does. The overlay is authoritative, so an id with no marker
/// resolves to no owner. An overlay read failure leaves `board` untouched.
pub fn fold_assignment_overlay(project: &str, cfg: &IssueTrackerConfig, board: &mut [IssueFile]) {
    if !cfg.backend.is_remote() {
        return;
    }
    let Ok(overlay) = crate::task_assignments(project) else {
        return;
    };
    // A local issue is one whose home says so and whose card is on disk: an
    // index entry never names a local issue, whatever home it was stamped with.
    let on_disk = |id: &str| crate::task_path(project, id).is_ok_and(|p| p.exists());
    for tf in board
        .iter_mut()
        .filter(|tf| !(tf.home.is_local() && on_disk(&tf.task.id)))
    {
        tf.task.assigned_to = overlay.get(&tf.task.id).cloned();
    }
}

/// Map the on-disk index to a [`BoardState`] from its `stale` flag and the age
/// of its `fetched_at` relative to `interval_secs` (the project's refresh
/// cadence). A missing, torn, or identity-mismatched file (another repository's
/// board, or a pre-identity one) is [`BoardState::Cold`]; an index the daemon
/// flagged stale, or one older than [`index_stale_threshold`] (the daemon has
/// missed several ticks — stopped, wedged, or rate-limited), is
/// [`BoardState::Stale`]; anything fresher is [`BoardState::Warm`].
fn board_state_from_index(project: &str, cfg: &IssueTrackerConfig, interval_secs: u64) -> BoardState {
    let expected = expected_board_repo(cfg);
    let Some(idx) = read_valid_board_index(project, expected.as_deref()) else {
        return BoardState::Cold;
    };
    // Prefer the cadence the daemon was actually ticking at when it wrote this
    // index over the project's configured cadence: a governor-throttled hub ticks
    // slower than configured, so the configured value would call a perfectly fresh
    // index stale. An index from a pre-change daemon carries none and falls back to
    // the configured value, exactly as before.
    let interval_secs = idx.interval_secs.unwrap_or(interval_secs);
    if idx.stale || fetched_at_is_stale(&idx.fetched_at, interval_secs) {
        BoardState::Stale(idx.board)
    } else {
        BoardState::Warm(idx.board)
    }
}

/// How old a published index may get before it reads as [`BoardState::Stale`]:
/// three refresh intervals, with a 90s floor. The daemon rewrites the index
/// every `interval_secs` (so `fetched_at`/mtime advance even on a quiet board),
/// which means a *running* daemon keeps the index comfortably inside this
/// window; crossing it means several ticks have been missed and the board can
/// no longer be trusted as current. One or two missed ticks (network jitter,
/// a slow sweep) stay Warm so a healthy hub never flickers to a stale banner.
fn index_stale_threshold(interval_secs: u64) -> Duration {
    Duration::from_secs(interval_secs.saturating_mul(3).max(90))
}

/// Whether an index `fetched_at` timestamp is old enough — or unparseable
/// enough — to be treated as stale. An RFC3339 timestamp older than
/// [`index_stale_threshold`] is stale; a timestamp we can't parse is not
/// something we can vouch for as fresh, so it is stale too.
fn fetched_at_is_stale(fetched_at: &str, interval_secs: u64) -> bool {
    let Ok(ts) = DateTime::parse_from_rfc3339(fetched_at) else {
        return true;
    };
    let age = Utc::now().signed_duration_since(ts.with_timezone(&Utc));
    age.to_std()
        .is_ok_and(|a| a >= index_stale_threshold(interval_secs))
}

// --- staleness UI: freshness descriptor + banner (plan Phase 3 §6) -----------

/// Where a board read came from — the provenance a staleness banner needs to
/// tell "the daemon's index" apart from "this process's own cache fallback".
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BoardSource {
    /// A local `file_system` board read straight from disk — always
    /// authoritative, so it carries no freshness banner.
    Local,
    /// The daemon-owned `board-index.json`. Its `stale` flag / age drive the
    /// `board 4m stale · quota resets 16:03` banner.
    Index,
    /// The per-process snapshot cache, served because no index file exists **and
    /// no daemon socket answered** — a machine whose daemon has never run, or a
    /// bare CLI outside the hub (§5 keeps per-process caching for those). Shown
    /// distinctly from a daemon-published stale index (review note 2).
    CacheFallback,
    /// No board data at all yet: a remote project whose daemon is up (the socket
    /// answers) but hasn't published a first index. Renders as a loading state.
    #[default]
    None,
}

/// Which backend read path last produced the index — surfaced by `shelbi status`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReadPath {
    /// The GraphQL board reader (the healthy path).
    Graphql,
    /// The REST fallback (GHES without `filterBy.since`, missing scope, a blip).
    RestFallback,
    /// Not known — a local board, a cache fallback, or no index yet.
    #[default]
    Unknown,
}

impl ReadPath {
    /// Short human tag for the `shelbi status` GitHub section.
    pub fn as_str(&self) -> &'static str {
        match self {
            ReadPath::Graphql => "graphql",
            ReadPath::RestFallback => "rest-fallback",
            ReadPath::Unknown => "unknown",
        }
    }
}

/// The freshness envelope returned alongside a board read by
/// [`read_board_report`]. Everything a staleness banner or the `shelbi status`
/// GitHub section needs: where the board came from, whether it is stale, how old
/// it is, the token budget behind it, and which read path produced it.
///
/// Serializable for the remote window's query service; `#[serde(default)]` so a
/// field added later still decodes from an older peer's JSON.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct BoardFreshness {
    /// Provenance of the board (index / cache fallback / local / none).
    pub source: BoardSource,
    /// Whether the board is known to lag the backend.
    pub stale: bool,
    /// Age of the data in seconds (`now - fetched_at`), when a timestamp exists.
    pub age_secs: Option<u64>,
    /// Remaining API budget behind the read, when known.
    pub remaining: Option<u64>,
    /// Epoch seconds at which the budget resets, when known.
    pub reset: Option<i64>,
    /// Which backend read path produced the index.
    pub read_path: ReadPath,
    /// Board rules the board couldn't apply, in one line (an ignored broken
    /// exclude rule, project conditions without access): a non-blocking
    /// notice appended to the banner ([`BoardIndex::rules_notice`]).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rules_notice: Option<String>,
}

impl BoardFreshness {
    /// A local `file_system` board: authoritative, no banner.
    fn local() -> Self {
        Self {
            source: BoardSource::Local,
            stale: false,
            age_secs: None,
            remaining: None,
            reset: None,
            read_path: ReadPath::Unknown,
            rules_notice: None,
        }
    }

    /// A remote project whose daemon is up but has published no index yet.
    fn none() -> Self {
        Self {
            source: BoardSource::None,
            stale: false,
            age_secs: None,
            remaining: None,
            reset: None,
            read_path: ReadPath::Unknown,
            rules_notice: None,
        }
    }

    /// The banner text for the sidebar footer / Issues board header, or `None`
    /// when nothing should be shown (a local board, or no data yet).
    ///
    /// - warm index → `board 12s`
    /// - stale index → `board 4m stale · quota resets 16:03` (the reset clause
    ///   only when a reset time is known)
    /// - cache fallback → `board 4m cached · no daemon` (distinct from a stale
    ///   index, per review note 2)
    pub fn banner(&self) -> Option<String> {
        let banner = self.freshness_banner()?;
        Some(match &self.rules_notice {
            Some(notice) => format!("{banner} · {notice}"),
            None => banner,
        })
    }

    /// [`banner`](Self::banner) without the rules notice.
    fn freshness_banner(&self) -> Option<String> {
        let age = self.age_secs.map(format_age);
        match self.source {
            BoardSource::Local | BoardSource::None => None,
            BoardSource::CacheFallback => Some(match age {
                Some(a) => format!("board {a} cached · no daemon"),
                None => "board cached · no daemon".to_string(),
            }),
            BoardSource::Index => {
                let age = age.unwrap_or_else(|| "?".to_string());
                if self.stale {
                    match self.reset.and_then(format_reset) {
                        Some(reset) => Some(format!("board {age} stale · quota resets {reset}")),
                        None => Some(format!("board {age} stale")),
                    }
                } else {
                    Some(format!("board {age}"))
                }
            }
        }
    }
}

/// A board read plus its freshness envelope — the richer read the staleness UI
/// and `shelbi status` use, where the plain [`read_board`] returns only the
/// [`BoardState`].
///
/// Serializable for the remote window's query service (see [`BoardFreshness`]).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct BoardReport {
    /// The renderable board state (the same three-state value [`read_board`]
    /// returns). Destructive gating still keys off `Warm` here.
    pub state: BoardState,
    /// The freshness envelope for the banner and diagnostics.
    pub freshness: BoardFreshness,
    /// What the board rules made of the board, from the index
    /// ([`BoardIndex::membership`]): the issue pane's reason and trace. `None`
    /// with no rules, and off the index (a local board, a cache fallback).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub membership: Option<crate::board_rules::BoardMembership>,
}

/// [`read_board`] with the freshness envelope attached — the read the sidebar,
/// Issues board and `shelbi status` GitHub section use so they can render a
/// staleness banner and report the budget.
///
/// Unlike [`read_board`], for a **remote** project whose index file is absent
/// this distinguishes two cases (review note 2): if a daemon socket answers, the
/// board is [`BoardState::Cold`] (the daemon will publish within a tick or two);
/// if no daemon answers, it falls back to this process's snapshot cache and
/// tags it [`BoardSource::CacheFallback`] — a bare CLI or a machine with no hub
/// still paints its last-known board instead of an empty one. A cache-fallback
/// board is never reported as `Warm` (only the daemon index authorizes the
/// destructive poller paths), so a lagging or absent daemon can never drive a
/// reap off a per-process cache.
pub fn read_board_report(project: &str) -> Result<BoardReport> {
    let cfg = crate::load_project(project)?.issue_tracker;
    read_board_report_with_cfg(project, &cfg)
}

/// [`read_board_report`] for a caller that already holds the resolved config.
pub fn read_board_report_with_cfg(project: &str, cfg: &IssueTrackerConfig) -> Result<BoardReport> {
    if !cfg.backend.is_remote() {
        let store = crate::issue_store::build_store(project, cfg)?;
        return Ok(BoardReport {
            state: BoardState::Warm(store.list_open()?),
            freshness: BoardFreshness::local(),
            membership: None,
        });
    }
    let report = remote_board_report(project, cfg);
    Ok(BoardReport {
        state: with_local_half(project, report.state)?,
        freshness: report.freshness,
        membership: report.membership,
    })
}

/// Build the [`BoardReport`] for a remote project from its published index, or —
/// when no index exists — the daemon-probe/cache-fallback logic described on
/// [`read_board_report_with_cfg`].
fn remote_board_report(project: &str, cfg: &IssueTrackerConfig) -> BoardReport {
    let interval_secs = cfg.refresh_interval_secs();
    let expected = expected_board_repo(cfg);
    if let Some(idx) = read_valid_board_index(project, expected.as_deref()) {
        // The recorded cadence the daemon ticked at wins over the configured one
        // (see `board_state_from_index`); a pre-change index falls back to configured.
        let interval_secs = idx.interval_secs.unwrap_or(interval_secs);
        let stale = idx.stale || fetched_at_is_stale(&idx.fetched_at, interval_secs);
        let age_secs = age_secs_of(&idx.fetched_at);
        let read_path = if idx.rest_fallback {
            ReadPath::RestFallback
        } else {
            ReadPath::Graphql
        };
        let freshness = BoardFreshness {
            source: BoardSource::Index,
            stale,
            age_secs,
            remaining: idx.remaining,
            reset: idx.reset,
            read_path,
            rules_notice: idx.rules_notice(),
        };
        let membership = idx.membership();
        let state = if stale {
            BoardState::Stale(idx.board)
        } else {
            BoardState::Warm(idx.board)
        };
        return BoardReport { state, freshness, membership };
    }
    // No index file. Tell "daemon up, not published yet" (Cold) apart from
    // "no daemon" (per-process cache fallback).
    if daemon_socket_answers() {
        return BoardReport {
            state: BoardState::Cold,
            freshness: BoardFreshness::none(),
            membership: None,
        };
    }
    // No daemon: serve this process's snapshot cache (§5). A warm cache is
    // downgraded to Stale so a cache fallback never authorizes a destructive
    // poller action — only the daemon-owned index yields `Warm` for a remote
    // project. A genuinely empty cache stays Cold so a bare CLI's own
    // Cold-fallback (a direct backend read) still fires.
    // The tracker half only: the caller adds the local issues.
    match crate::issue_store::cached_tracker_store(project, cfg).and_then(|s| s.list_state()) {
        Ok(BoardState::Warm(board)) | Ok(BoardState::Stale(board)) => BoardReport {
            state: BoardState::Stale(board),
            freshness: BoardFreshness {
                source: BoardSource::CacheFallback,
                stale: true,
                age_secs: None,
                remaining: None,
                reset: None,
                read_path: ReadPath::Unknown,
                rules_notice: None,
            },
            membership: None,
        },
        _ => BoardReport {
            state: BoardState::Cold,
            freshness: BoardFreshness {
                source: BoardSource::CacheFallback,
                stale: true,
                age_secs: None,
                remaining: None,
                reset: None,
                read_path: ReadPath::Unknown,
                rules_notice: None,
            },
            membership: None,
        },
    }
}

/// Whether a hub daemon is answering its socket right now — the signal that
/// separates "daemon up, index not published yet" from "no daemon at all".
/// Any answer (matching or mismatched version) counts as up; only a socket that
/// doesn't accept is "no daemon".
fn daemon_socket_answers() -> bool {
    !matches!(
        crate::hub_version::daemon_version_status(),
        crate::hub_version::DaemonVersionStatus::NotRunning
    )
}

/// Age in whole seconds of an RFC3339 `fetched_at` relative to now, or `None`
/// when it doesn't parse or lies in the future.
fn age_secs_of(fetched_at: &str) -> Option<u64> {
    let ts = DateTime::parse_from_rfc3339(fetched_at).ok()?;
    let age = Utc::now().signed_duration_since(ts.with_timezone(&Utc));
    age.num_seconds().try_into().ok()
}

/// Format a compact age like `12s`, `4m`, `2h`, `3d` for the staleness banner.
pub(crate) fn format_age(secs: u64) -> String {
    if secs < 60 {
        format!("{secs}s")
    } else if secs < 3_600 {
        format!("{}m", secs / 60)
    } else if secs < 86_400 {
        format!("{}h", secs / 3_600)
    } else {
        format!("{}d", secs / 86_400)
    }
}

/// Format a budget reset epoch as a local `HH:MM` time for the banner, or `None`
/// when the epoch is unrepresentable.
fn format_reset(reset: i64) -> Option<String> {
    DateTime::from_timestamp(reset, 0).map(|dt| dt.with_timezone(&Local).format("%H:%M").to_string())
}

/// Rewrite a project's published index as **stale**, keeping the last good board
/// but refreshing its budget envelope from `remaining`/`reset` — the daemon-side
/// half of Phase 3 (review note 1). Called when a refresh tick fails (a rate-limit
/// park, a network blip) or the governor pauses the refresh: the board keeps
/// rendering, now flagged stale with the reset time, instead of the file sitting
/// silently un-updated until its age alone crosses the stale threshold.
///
/// `fetched_at` is deliberately left untouched — it dates the last *good* read,
/// so the banner's age reflects how old the served data actually is. A no-op when
/// no index has been published yet (nothing to mark; the first successful tick
/// will publish a fresh one).
pub fn mark_board_index_stale(
    project: &str,
    remaining: Option<u64>,
    reset: Option<i64>,
) -> Result<()> {
    with_board_index_lock(project, |current| {
        let Some(mut idx) = current else {
            return Ok((None, ()));
        };
        // Skip a rewrite when nothing would change — already stale and the budget
        // numbers match — so a paused project doesn't churn the file every 2s tick.
        let budget_unchanged = remaining
            .map(|r| idx.remaining == Some(r))
            .unwrap_or(true)
            && reset.map(|r| idx.reset == Some(r)).unwrap_or(true);
        if idx.stale && budget_unchanged {
            return Ok((None, ()));
        }
        idx.stale = true;
        if remaining.is_some() {
            idx.remaining = remaining;
        }
        if reset.is_some() {
            idx.reset = reset;
        }
        Ok((Some(idx), ()))
    })
}

/// Splice a single freshly-mutated issue into the published index in place — the
/// write-through half of §5. After a mutation the writer holds a current copy of
/// the one issue it touched; patching it into `board-index.json` (with the same
/// atomic temp-file-and-rename [`write_board_index`] uses) lets the sidebar and
/// Issues board reflect the change on their next paint, before the next daemon
/// tick reconciles it.
///
/// The entry is matched by task id: replaced in place when present (a moved /
/// edited card), appended otherwise (a freshly-added card). The index's
/// freshness envelope (`fetched_at`, `stale`, budget) is preserved untouched —
/// only the daemon advances that. Relative ordering of a patched entry is left
/// as-is (the daemon's next tick restores the canonical column-then-priority
/// order); consumers that care order by column and priority themselves.
///
/// A no-op when no index has been published yet (nothing to patch — the first
/// tick will include the issue). Only meaningful for a remote project; a
/// `file_system` project has no index and never calls this.
pub fn patch_board_index_issue(project: &str, issue: &IssueFile) -> Result<()> {
    with_board_index_lock(project, |current| {
        let Some(mut idx) = current else {
            return Ok((None, ()));
        };
        match idx.board.iter_mut().find(|f| f.task.id == issue.task.id) {
            Some(existing) => *existing = issue.clone(),
            None => idx.board.push(issue.clone()),
        }
        Ok((Some(idx), ()))
    })
}

/// [`patch_board_index_issue`] that also records the issue's backend `number` in
/// the id→number map, in one atomic rewrite — the single-issue fetch's
/// write-through (§3 "reads also refresh that issue's entry in the index"). Used
/// when the writer holds both the freshly-read issue and its number, so a later
/// `get` in another process resolves the number without a search. `None` for a
/// backend with no per-issue number leaves the map untouched.
pub fn patch_board_index_issue_with_number(
    project: &str,
    issue: &IssueFile,
    number: Option<i64>,
) -> Result<()> {
    with_board_index_lock(project, |current| {
        let Some(mut idx) = current else {
            return Ok((None, ()));
        };
        match idx.board.iter_mut().find(|f| f.task.id == issue.task.id) {
            Some(existing) => *existing = issue.clone(),
            None => idx.board.push(issue.clone()),
        }
        if let Some(number) = number {
            idx.numbers.insert(issue.task.id.clone(), number);
        }
        Ok((Some(idx), ()))
    })
}

/// Drop an issue from the published index — the write-through for a mutation
/// that takes a card off the *open* board (a cancel, or a move into a terminal
/// `done`/`canceled` column, which the open index deliberately omits). Preserves
/// the freshness envelope like [`patch_board_index_issue`]. A no-op when no
/// index exists or the id isn't in it.
pub fn remove_board_index_issue(project: &str, id: &str) -> Result<()> {
    with_board_index_lock(project, |current| {
        let Some(mut idx) = current else {
            return Ok((None, ()));
        };
        let before = idx.board.len();
        idx.board.retain(|f| f.task.id != id);
        let had_number = idx.numbers.remove(id).is_some();
        if idx.board.len() == before && !had_number {
            return Ok((None, ()));
        }
        Ok((Some(idx), ()))
    })
}

/// Record a remote backend's native issue `number` for `id` in the published
/// index's id→number map, so a later single-issue `get(id)` resolves the number
/// locally and fetches that one issue in a single request instead of a label
/// search. Used by the write path the moment it learns a number: a create
/// returns the new issue's number (so an immediate `get` after `add` resolves
/// without the eventually-consistent search), and a fresh single-issue fetch
/// re-confirms it.
///
/// The freshness envelope (`fetched_at`, `stale`, budget) is left untouched —
/// only the daemon advances that. A no-op when no index has been published yet
/// (the first tick will carry the number) or when the map already maps `id` to
/// the same number.
pub fn record_board_index_number(project: &str, id: &str, number: i64) -> Result<()> {
    with_board_index_lock(project, |current| {
        let Some(mut idx) = current else {
            return Ok((None, ()));
        };
        if idx.numbers.get(id) == Some(&number) {
            return Ok((None, ()));
        }
        idx.numbers.insert(id.to_string(), number);
        Ok((Some(idx), ()))
    })
}

/// How many issues differ between an old and a new board — the `changed=<n>`
/// the daemon reports (and its zero/non-zero decides whether a tick is worth an
/// events.log line at all).
///
/// An issue counts as changed when it is added, removed, or a **board-semantic**
/// field of its stored form differs (title, column, priority, assignment,
/// metadata block, body, …). Keyed by task id; order-only churn does **not**
/// count, since the store returns a canonical column-then-priority order and a
/// pure reorder still moves an issue's `priority`, which the per-issue comparison
/// already catches. A `None` old board (first tick, or a torn prior file) makes
/// every issue count as new.
///
/// The comparison deliberately ignores `created_at`/`updated_at`
/// ([`issue_files_board_eq`]): an open issue's `updatedAt` bumps on *any* GitHub
/// touch that leaves the card where it is — a comment, a non-status label edit, a
/// reaction — and the incremental delta re-returns that issue on the next tick.
/// Counting the bare timestamp bump made a `board refreshed … changed=1` line
/// fire on nearly every tick while an issue was being worked, waking every events
/// tail and orchestrator though nothing on the board had moved. The file is still
/// rewritten each tick (so `fetched_at`/mtime and the persisted `updated_at`
/// advance as a freshness signal); only the *event* is gated on a real change.
pub fn board_diff_count(old: Option<&[IssueFile]>, new: &[IssueFile]) -> usize {
    use std::collections::HashMap;
    let Some(old) = old else {
        return new.len();
    };
    let old_by_id: HashMap<&str, &IssueFile> =
        old.iter().map(|f| (f.task.id.as_str(), f)).collect();
    let new_by_id: HashMap<&str, &IssueFile> =
        new.iter().map(|f| (f.task.id.as_str(), f)).collect();

    let mut changed = 0usize;
    // Added or content-changed.
    for f in new {
        match old_by_id.get(f.task.id.as_str()) {
            None => changed += 1,
            Some(prev) => {
                if !issue_files_board_eq(prev, f) {
                    changed += 1;
                }
            }
        }
    }
    // Removed (present in old, gone from new).
    for f in old {
        if !new_by_id.contains_key(f.task.id.as_str()) {
            changed += 1;
        }
    }
    changed
}

/// Structural equality of two [`IssueFile`]s. Compares the serialized JSON so
/// every field the index persists — typed [`Issue`] fields and the body —
/// participates without hand-maintaining a field list that would silently rot as
/// `Issue` grows. A serialize failure (practically unreachable) conservatively
/// reports "changed" so a real edit is never missed.
///
/// This is the *exact* equality the daemon's three-way merge uses to spot a CLI
/// write-through (an issue whose on-disk form drifted from the merge base). The
/// change **count** that gates the events.log line uses the timestamp-insensitive
/// [`issue_files_board_eq`] instead — see [`board_diff_count`].
///
/// [`Issue`]: shelbi_core::Issue
pub fn issue_files_eq(a: &IssueFile, b: &IssueFile) -> bool {
    match (serde_json::to_vec(a), serde_json::to_vec(b)) {
        (Ok(ja), Ok(jb)) => ja == jb,
        _ => false,
    }
}

/// Board-semantic equality: like [`issue_files_eq`] but ignoring the
/// `created_at`/`updated_at` timestamps.
///
/// An open issue's `updatedAt` advances on any GitHub-side touch — a comment, a
/// non-status label edit, a reaction, a tool re-save — none of which move the card
/// on the board or change any field the board renders. `createdAt` never changes
/// but is normalized alongside it for symmetry. Every other persisted field still
/// participates through [`issue_files_eq`]'s serialize-compare, so this stays
/// forward-compatible as `Issue` grows and never misses a real edit. This is the
/// comparison [`board_diff_count`] gates the `board refreshed` event on.
fn issue_files_board_eq(a: &IssueFile, b: &IssueFile) -> bool {
    fn without_timestamps(f: &IssueFile) -> IssueFile {
        let epoch = DateTime::<Utc>::from_timestamp(0, 0).unwrap_or_default();
        let mut f = f.clone();
        f.task.created_at = epoch;
        f.task.updated_at = epoch;
        f
    }
    issue_files_eq(&without_timestamps(a), &without_timestamps(b))
}

#[cfg(test)]
mod tests {
    use super::*;
    use shelbi_core::Issue;

    fn issue(id: &str, column: &str, priority: u32) -> IssueFile {
        let task: Issue = yaml_serde::from_str(&format!(
            "id: {id}\ntitle: {id}\ncolumn: {column}\npriority: {priority}\n\
             created_at: 2026-01-01T00:00:00Z\nupdated_at: 2026-01-01T00:00:00Z\n"
        ))
        .expect("issue fixture parses");
        IssueFile {
            task,
            body: String::new(),
            tracker_assignees: Vec::new(),
            home: crate::IssueHome::Local,
        }
    }

    /// `BoardReport` is a remote-window wire type: pin its JSON shape, decode
    /// it back equal, and decode `{}` (every field defaults; a missing board
    /// is cold, never an empty warm one).
    #[test]
    fn board_report_json_shape_is_pinned() {
        let report = BoardReport {
            state: BoardState::Stale(vec![issue("t-1", "review", 0)]),
            freshness: BoardFreshness {
                source: BoardSource::CacheFallback,
                stale: true,
                age_secs: Some(240),
                remaining: Some(4000),
                reset: Some(1_793_000_000),
                read_path: ReadPath::RestFallback,
                rules_notice: None,
            },
            membership: None,
        };
        let expected = serde_json::json!({
            "state": { "stale": [{
                "task": {
                    "id": "t-1",
                    "title": "t-1",
                    "column": "review",
                    "priority": 0,
                    "created_at": "2026-01-01T00:00:00Z",
                    "updated_at": "2026-01-01T00:00:00Z"
                },
                "body": ""
            }] },
            "freshness": {
                "source": "cache_fallback",
                "stale": true,
                "age_secs": 240,
                "remaining": 4000,
                "reset": 1_793_000_000,
                "read_path": "rest_fallback"
            }
        });
        assert_eq!(serde_json::to_value(&report).unwrap(), expected);
        let back: BoardReport = serde_json::from_value(expected).unwrap();
        assert_eq!(back, report);

        for state in [BoardState::Warm(vec![]), BoardState::Cold] {
            let json = serde_json::to_string(&state).unwrap();
            assert_eq!(serde_json::from_str::<BoardState>(&json).unwrap(), state);
        }
        assert_eq!(serde_json::to_value(BoardState::Cold).unwrap(), "cold");

        let empty: BoardReport = serde_json::from_str("{}").unwrap();
        assert_eq!(empty, BoardReport::default());
        assert_eq!(empty.state, BoardState::Cold);
        assert_eq!(empty.freshness.source, BoardSource::None);
        assert_eq!(empty.freshness.read_path, ReadPath::Unknown);
    }

    fn temp_index_path(tag: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "shelbi-board-index-{}-{}.json",
            std::process::id(),
            tag
        ))
    }

    #[test]
    fn write_then_read_round_trips_through_disk() {
        // The atomic write + read round-trip: what the daemon publishes is
        // exactly what a consumer reads back.
        let path = temp_index_path("round-trip");
        let _ = std::fs::remove_file(&path);
        let index = BoardIndex::fresh(vec![issue("a", "todo", 0), issue("b", "review", 1)]);
        let bytes = serde_json::to_vec_pretty(&index).unwrap();
        crate::atomic_write(&path, &bytes).unwrap();

        let back = read_board_index_at(&path).expect("index round-trips");
        assert_eq!(back.board.len(), 2);
        assert_eq!(back.board[0].task.id, "a");
        assert_eq!(back.board[1].task.column.as_str(), "review");
        assert_eq!(back.fetched_at, index.fetched_at);
        assert!(!back.stale);
        assert_eq!(back.remaining, None);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn a_torn_index_reads_as_absent_not_an_error() {
        // A file truncated mid-write (invalid JSON) must read as `None` — a
        // recoverable "no prior index", never a parse error surfaced upward.
        let path = temp_index_path("torn");
        std::fs::write(&path, b"{\"board\": [ {\"task\": {\"id\": \"a\", tru").unwrap();
        assert!(read_board_index_at(&path).is_none());
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn fresh_index_is_not_stale_and_has_a_timestamp() {
        let index = BoardIndex::fresh(vec![issue("a", "todo", 0)]);
        assert!(!index.stale);
        assert!(
            chrono::DateTime::parse_from_rfc3339(&index.fetched_at).is_ok(),
            "fetched_at is RFC3339: {}",
            index.fetched_at
        );
    }

    #[test]
    fn diff_counts_a_first_tick_as_all_new() {
        let new = vec![issue("a", "todo", 0), issue("b", "todo", 1)];
        assert_eq!(board_diff_count(None, &new), 2, "no prior index ⇒ all new");
    }

    #[test]
    fn diff_is_zero_for_an_identical_board() {
        let board = vec![issue("a", "todo", 0), issue("b", "review", 0)];
        assert_eq!(
            board_diff_count(Some(&board.clone()), &board),
            0,
            "a quiet tick reports no change"
        );
    }

    #[test]
    fn diff_counts_added_removed_and_edited() {
        let old = vec![issue("a", "todo", 0), issue("b", "review", 0)];
        // `a` moved column (edited), `b` removed, `c` added.
        let new = vec![issue("a", "in_progress", 0), issue("c", "todo", 0)];
        // a edited (1) + c added (1) + b removed (1) = 3.
        assert_eq!(board_diff_count(Some(&old), &new), 3);
    }

    #[test]
    fn diff_catches_a_move_that_only_changes_priority() {
        // A reprioritize keeps the same ids and columns but changes priority;
        // the per-issue comparison must catch it so the sidebar's ordering
        // update earns its `board refreshed` line.
        let old = vec![issue("a", "todo", 0), issue("b", "todo", 1)];
        let new = vec![issue("a", "todo", 1), issue("b", "todo", 0)];
        assert_eq!(board_diff_count(Some(&old), &new), 2);
    }

    /// Bump an issue's `updated_at` (leaving every board-semantic field alone),
    /// the way any GitHub touch that doesn't move the card does.
    fn touch(mut f: IssueFile) -> IssueFile {
        f.task.updated_at += chrono::Duration::seconds(37);
        f
    }

    #[test]
    fn diff_ignores_an_updated_at_only_bump() {
        // The regression: an open issue re-read after a comment / non-status
        // label edit carries a newer `updatedAt` but the same board-semantic
        // state. A quiet re-read must report `changed == 0` so no `board
        // refreshed` line fires and no orchestrator is woken for nothing.
        let old = vec![issue("a", "todo", 0), issue("b", "review", 1)];
        let new = vec![touch(old[0].clone()), touch(old[1].clone())];
        assert_eq!(
            board_diff_count(Some(&old), &new),
            0,
            "a bare updated_at bump is not a board change"
        );
    }

    #[test]
    fn diff_still_catches_a_real_change_alongside_a_timestamp_bump() {
        // A genuine move (or edit) that also bumps `updatedAt` still counts
        // exactly once — the timestamp is ignored, the real field is not.
        let old = vec![issue("a", "todo", 0), issue("b", "review", 1)];
        let mut moved = touch(old[0].clone());
        moved.task.column = shelbi_core::Column::from_status_id("in_progress");
        let new = vec![moved, touch(old[1].clone())];
        assert_eq!(board_diff_count(Some(&old), &new), 1);
    }

    #[test]
    fn issue_files_board_eq_ignores_timestamps_but_not_fields() {
        let base = issue("a", "todo", 0);
        assert!(
            issue_files_board_eq(&base, &touch(base.clone())),
            "timestamp-only drift is board-equal"
        );
        let mut reprioritized = base.clone();
        reprioritized.task.priority = 3;
        assert!(
            !issue_files_board_eq(&base, &reprioritized),
            "a real field change is not board-equal"
        );
        // And the full equality the merge relies on still sees the timestamp.
        assert!(!issue_files_eq(&base, &touch(base.clone())));
    }

    // --- consumer read helper + write-through -------------------------------

    use shelbi_core::{GithubConnection, IssueTrackerBackend, IssueTrackerConfig};

    /// An isolated `SHELBI_HOME` so a test's board-index writes land in a temp
    /// dir, never the developer's real `~/.shelbi`. Holds the crate-wide test
    /// lock because `set_var` is process-global.
    struct IsolatedHome {
        _lock: std::sync::MutexGuard<'static, ()>,
        prev: Option<String>,
        home: PathBuf,
    }
    impl IsolatedHome {
        fn new(tag: &str) -> Self {
            let lock = crate::test_lock::LOCK
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            let home = std::env::temp_dir().join(format!(
                "shelbi-board-index-home-{tag}-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            std::fs::create_dir_all(&home).unwrap();
            let prev = std::env::var("SHELBI_HOME").ok();
            std::env::set_var("SHELBI_HOME", &home);
            Self {
                _lock: lock,
                prev,
                home,
            }
        }
    }
    impl Drop for IsolatedHome {
        fn drop(&mut self) {
            match self.prev.take() {
                Some(v) => std::env::set_var("SHELBI_HOME", v),
                None => std::env::remove_var("SHELBI_HOME"),
            }
            let _ = std::fs::remove_dir_all(&self.home);
        }
    }

    /// A `github` tracker config — a remote backend, so `read_board_with_cfg`
    /// must read the published index file rather than sweep the backend.
    fn github_cfg() -> IssueTrackerConfig {
        IssueTrackerConfig {
            backend: IssueTrackerBackend::Github,
            github: Some(GithubConnection {
                repo: "owner/repo".into(),
                rules: Vec::new(),
            }),
            ..Default::default()
        }
    }

    /// Build an index with an explicit `fetched_at` age and `stale` flag, so the
    /// Warm/Stale mapping can be exercised without waiting real time.
    fn index_aged(board: Vec<IssueFile>, secs_ago: i64, stale: bool) -> BoardIndex {
        let fetched_at = (Utc::now() - chrono::Duration::seconds(secs_ago)).to_rfc3339();
        BoardIndex {
            settings: Default::default(),
            board,
            numbers: std::collections::BTreeMap::new(),
            last_cold_read: Some(fetched_at.clone()),
            fetched_at,
            stale,
            remaining: None,
            reset: None,
            rest_fallback: false,
            // No recorded cadence by default, so the Warm/Stale mapping runs
            // through the configured-cadence fallback exactly as a pre-change index
            // does; tests that exercise the recorded-cadence path set it explicitly.
            interval_secs: None,
            // Stamp the identity `github_cfg()` expects so the Warm/Stale mapping
            // is exercised, not short-circuited by the identity gate.
            repo: Some(github_board_repo("owner/repo")),
            schema_version: BOARD_INDEX_SCHEMA_VERSION,
            viewer_login: None,
            rules_fingerprint: None,
            matched: Default::default(),
            held: Default::default(),
            left: Default::default(),
            rule_notices: Vec::new(),
            rules: Vec::new(),
            rules_resolution: None,
            facts: Default::default(),
            read_strategy: None,
            shared_ids: Default::default(),
        }
    }

    #[test]
    fn read_board_serves_a_fresh_remote_index_as_warm_without_touching_the_backend() {
        // The core §5 guarantee: for a remote project `read_board` reads the
        // published file — it never builds a store, so it can issue no `gh` list.
        // A sentinel id that exists on no backend proves the file was the source.
        let _iso = IsolatedHome::new("warm");
        let idx = index_aged(vec![issue("sentinel-only-in-index", "todo", 0)], 0, false);
        write_board_index("proj", &idx).unwrap();

        match read_board_with_cfg("proj", &github_cfg()).unwrap() {
            BoardState::Warm(board) => {
                assert_eq!(board.len(), 1);
                assert_eq!(board[0].task.id, "sentinel-only-in-index");
            }
            other => panic!("expected Warm from a fresh index, got {other:?}"),
        }
    }

    #[test]
    fn fold_assignment_overlay_resolves_owners_from_the_overlay_on_a_remote_board() {
        // A fresh review load writes the review slot to the overlay, but the
        // published index still names the dev slot that handed the card off.
        // The fold must report the overlay owner, and an id with no overlay
        // marker (accepted / bounced) resolves to no owner.
        let _iso = IsolatedHome::new("fold");
        let mut loaded = tracked(issue("loaded", "review", 0));
        loaded.task.assigned_to = Some("alpha".into());
        let mut cleared = tracked(issue("cleared", "review", 0));
        cleared.task.assigned_to = Some("review".into());
        crate::set_task_assignment("proj", "loaded", Some("review")).unwrap();
        // A tracker project's local issue: its frontmatter owner is the
        // record, which the overlay never holds.
        let mut local = issue("local", "todo", 0);
        local.task.assigned_to = Some("beta".into());
        crate::save_task("proj", &local.task, "").unwrap();

        let mut board = vec![loaded.clone(), cleared.clone(), local];
        fold_assignment_overlay("proj", &github_cfg(), &mut board);
        assert_eq!(board[0].task.assigned_to.as_deref(), Some("review"));
        assert_eq!(board[1].task.assigned_to, None);
        assert_eq!(board[2].task.assigned_to.as_deref(), Some("beta"), "a local owner survives");

        // A file_system board keeps its frontmatter owners untouched.
        let mut board = vec![loaded, cleared];
        fold_assignment_overlay("proj", &IssueTrackerConfig::default(), &mut board);
        assert_eq!(board[0].task.assigned_to.as_deref(), Some("alpha"));
        assert_eq!(board[1].task.assigned_to.as_deref(), Some("review"));
    }

    #[test]
    fn read_board_reports_an_aged_index_as_stale() {
        // No `stale` flag, but `fetched_at` is older than the stale threshold
        // (3 × the 30s default interval, floored at 90s): a lagging daemon.
        let _iso = IsolatedHome::new("aged");
        let idx = index_aged(vec![issue("a", "review", 0)], 600, false);
        write_board_index("proj", &idx).unwrap();

        match read_board_with_cfg("proj", &github_cfg()).unwrap() {
            BoardState::Stale(board) => assert_eq!(board.len(), 1),
            other => panic!("expected Stale from an aged index, got {other:?}"),
        }
    }

    #[test]
    fn read_board_reports_a_flagged_index_as_stale_even_when_fresh() {
        // The daemon can flag an index stale (a failed refresh carrying the
        // previous board forward); that wins regardless of `fetched_at` age.
        let _iso = IsolatedHome::new("flagged");
        let idx = index_aged(vec![issue("a", "todo", 0)], 0, true);
        write_board_index("proj", &idx).unwrap();

        assert!(matches!(
            read_board_with_cfg("proj", &github_cfg()).unwrap(),
            BoardState::Stale(_)
        ));
    }

    #[test]
    fn a_recorded_interval_widens_the_threshold_past_the_configured_cadence() {
        // A governor-throttled hub ticks at 120s while the project is *configured*
        // for the 30s default. An index 100s old is well inside 3 × 120s = 360s,
        // but crosses the configured 90s floor. It must read Warm — the whole point
        // of recording the cadence — from both reader entry points. Before this
        // change the same file, judged against the configured 30s, read Stale.
        let _iso = IsolatedHome::new("recorded-interval-warm");
        let mut idx = index_aged(vec![issue("a", "todo", 0)], 100, false);
        idx.interval_secs = Some(120);
        write_board_index("proj", &idx).unwrap();

        match read_board_with_cfg("proj", &github_cfg()).unwrap() {
            BoardState::Warm(board) => assert_eq!(board.len(), 1),
            other => panic!("expected Warm from a throttled-but-fresh index, got {other:?}"),
        }
        // The richer report path agrees.
        let report = read_board_report_with_cfg("proj", &github_cfg()).unwrap();
        assert!(
            matches!(report.state, BoardState::Warm(_)) && !report.freshness.stale,
            "the report path must also read a throttled-but-fresh index as Warm"
        );
    }

    #[test]
    fn a_recorded_interval_still_reads_stale_once_it_genuinely_lags() {
        // Recording the cadence widens the window; it does not disable staleness.
        // An index older than 3 × its own recorded interval (400s > 3 × 120s) is a
        // daemon that has missed several of its *own* ticks, so it still reads Stale
        // from both entry points.
        let _iso = IsolatedHome::new("recorded-interval-stale");
        let mut idx = index_aged(vec![issue("a", "todo", 0)], 400, false);
        idx.interval_secs = Some(120);
        write_board_index("proj", &idx).unwrap();

        assert!(matches!(
            read_board_with_cfg("proj", &github_cfg()).unwrap(),
            BoardState::Stale(_)
        ));
        let report = read_board_report_with_cfg("proj", &github_cfg()).unwrap();
        assert!(matches!(report.state, BoardState::Stale(_)) && report.freshness.stale);
    }

    #[test]
    fn a_flagged_index_reads_stale_even_with_a_forgiving_recorded_interval() {
        // The explicit `stale` flag wins over any age computation, recorded cadence
        // or not: a fresh, throttled index the daemon flagged stale stays Stale.
        let _iso = IsolatedHome::new("recorded-interval-flagged");
        let mut idx = index_aged(vec![issue("a", "todo", 0)], 0, true);
        idx.interval_secs = Some(120);
        write_board_index("proj", &idx).unwrap();

        assert!(matches!(
            read_board_with_cfg("proj", &github_cfg()).unwrap(),
            BoardState::Stale(_)
        ));
        let report = read_board_report_with_cfg("proj", &github_cfg()).unwrap();
        assert!(matches!(report.state, BoardState::Stale(_)) && report.freshness.stale);
    }

    #[test]
    fn read_board_is_cold_when_no_index_has_been_published() {
        // A remote project on a hub whose daemon hasn't written the file yet:
        // Cold, and still no backend touch (no `gh` on PATH is required).
        let _iso = IsolatedHome::new("cold");
        assert!(matches!(
            read_board_with_cfg("proj", &github_cfg()).unwrap(),
            BoardState::Cold
        ));
    }

    #[test]
    fn read_board_is_cold_for_an_index_stamped_for_another_repository() {
        // Retarget: the file on disk describes `github.com/other/repo`, but the
        // project is now configured for `owner/repo`. The old repository's cards
        // must not be served — the read is Cold, exactly as with no file, until a
        // daemon tick refills the board for the new repository.
        let _iso = IsolatedHome::new("retarget");
        let mut idx = index_aged(vec![issue("stale-other-repo-card", "todo", 0)], 0, false);
        idx.repo = Some(github_board_repo("other/repo"));
        write_board_index("proj", &idx).unwrap();

        assert!(
            matches!(
                read_board_with_cfg("proj", &github_cfg()).unwrap(),
                BoardState::Cold
            ),
            "a mismatched-repo index must read Cold, never serve the other repo's rows"
        );
        // The richer report path agrees: it takes the no-index branch, not a
        // Warm/Stale board of the other repository's cards.
        let report = read_board_report_with_cfg("proj", &github_cfg()).unwrap();
        assert!(matches!(report.state, BoardState::Cold));
    }

    #[test]
    fn read_board_is_cold_for_a_mismatched_schema_version() {
        // A file whose repo matches but whose on-disk shape is a version this
        // build does not understand is treated as absent, so an older reader never
        // parses a changed struct field-by-field against serde defaults.
        let _iso = IsolatedHome::new("schema");
        let mut idx = index_aged(vec![issue("a", "todo", 0)], 0, false);
        idx.schema_version = BOARD_INDEX_SCHEMA_VERSION + 99;
        write_board_index("proj", &idx).unwrap();

        assert!(matches!(
            read_board_with_cfg("proj", &github_cfg()).unwrap(),
            BoardState::Cold
        ));
    }

    #[test]
    fn read_board_is_cold_for_a_pre_identity_index_carrying_neither_field() {
        // Every index published before this change carries neither `repo` nor
        // `schema_version`. Deserializing fills them with defaults (`None`, `0`),
        // both of which fail the identity check, so the file does not serve and
        // the next daemon refresh replaces it.
        let _iso = IsolatedHome::new("preidentity");
        let path = board_index_path("proj").unwrap();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        // A hand-written legacy file: valid JSON, no identity fields at all.
        std::fs::write(
            &path,
            br#"{"board":[{"task":{"id":"legacy","title":"legacy","column":"todo","priority":0,"created_at":"2026-01-01T00:00:00Z","updated_at":"2026-01-01T00:00:00Z"},"body":""}],"fetched_at":"2026-01-01T00:00:00Z"}"#,
        )
        .unwrap();

        // It still deserializes (so it is not merely "torn"), but its identity is
        // unset, so it does not serve.
        let raw = read_board_index("proj").expect("a pre-identity file still parses");
        assert_eq!(raw.repo, None);
        assert_eq!(raw.schema_version, 0);
        assert!(matches!(
            read_board_with_cfg("proj", &github_cfg()).unwrap(),
            BoardState::Cold
        ));
    }

    #[test]
    fn a_v2_index_from_before_issues_knew_their_home_reads_cold() {
        // A v2 index carries no `home`, so every tracker issue in it would read
        // back as local. The bump to v3 makes it serve nothing until the daemon
        // refills it.
        let _iso = IsolatedHome::new("pre-home");
        let mut idx = index_aged(vec![issue("a", "todo", 0)], 0, false);
        idx.schema_version = 2;
        write_board_index("proj", &idx).unwrap();
        assert_eq!(read_board_index("proj").unwrap().board[0].home, crate::IssueHome::Local);
        assert!(matches!(
            read_board_with_cfg("proj", &github_cfg()).unwrap(),
            BoardState::Cold
        ));
    }

    #[test]
    fn an_issues_home_round_trips_through_the_index() {
        let _iso = IsolatedHome::new("home-round-trip");
        let home = crate::IssueHome::Tracker {
            backend: shelbi_core::IssueTrackerBackend::Github,
            identifier: Some("#7".into()),
            url: Some("https://github.com/owner/repo/issues/7".into()),
            rank: None,
        };
        let mut tracked = issue("a", "todo", 0);
        tracked.home = home.clone();
        write_board_index("proj", &index_aged(vec![tracked, issue("b", "todo", 1)], 0, false)).unwrap();
        let raw: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(board_index_path("proj").unwrap()).unwrap())
                .unwrap();
        assert_eq!(
            raw["board"][0]["home"],
            serde_json::json!({
                "kind": "tracker",
                "backend": "github",
                "identifier": "#7",
                "url": "https://github.com/owner/repo/issues/7",
            })
        );
        assert!(raw["board"][1].get("home").is_none(), "a local issue writes no home");
        let board = read_board_with_cfg("proj", &github_cfg()).unwrap().into_issues();
        assert_eq!(board[0].home, home);
        assert_eq!(board[1].home, crate::IssueHome::Local);
    }

    #[test]
    fn a_matching_repo_and_schema_reads_warm() {
        // The positive case bracketing the mismatch tests: identity stamped to
        // match the config reads Warm, so the gate is not simply refusing
        // everything.
        let _iso = IsolatedHome::new("match");
        write_board_index("proj", &index_aged(vec![issue("a", "todo", 0)], 0, false)).unwrap();
        assert!(matches!(
            read_board_with_cfg("proj", &github_cfg()).unwrap(),
            BoardState::Warm(_)
        ));
    }

    #[test]
    fn read_write_mutators_preserve_the_stamped_identity() {
        // The read-modify-write helpers must not drop or reset `repo` /
        // `schema_version`; an index they touch still reads as valid.
        let _iso = IsolatedHome::new("mutators-identity");
        let mut seed = index_aged(vec![issue("a", "todo", 0)], 0, false);
        seed.numbers.insert("a".into(), 1);
        write_board_index("proj", &seed).unwrap();

        patch_board_index_issue("proj", &issue("b", "review", 0)).unwrap();
        patch_board_index_issue_with_number("proj", &issue("c", "todo", 0), Some(3)).unwrap();
        record_board_index_number("proj", "a", 7).unwrap();
        mark_board_index_stale("proj", Some(9), Some(1_800_000_000)).unwrap();
        remove_board_index_issue("proj", "b").unwrap();

        let back = read_board_index("proj").unwrap();
        assert_eq!(
            back.repo.as_deref(),
            Some(github_board_repo("owner/repo").as_str()),
            "repo survives every mutator"
        );
        assert_eq!(back.schema_version, BOARD_INDEX_SCHEMA_VERSION);
        // And the index still validates against the configured repository.
        assert!(back.identity_matches(expected_board_repo(&github_cfg()).as_deref()));
    }

    #[test]
    fn read_board_index_viewer_login_returns_the_stamped_login_when_identity_matches() {
        let _iso = IsolatedHome::new("viewer-login");
        let mut idx = index_aged(vec![issue("a", "todo", 0)], 0, false);
        idx.viewer_login = Some("octocat".into());
        write_board_index("proj", &idx).unwrap();
        assert_eq!(
            read_board_index_viewer_login("proj", &github_cfg())
                .unwrap()
                .as_deref(),
            Some("octocat"),
        );
    }

    #[test]
    fn read_board_index_viewer_login_is_none_for_a_mismatched_identity() {
        let _iso = IsolatedHome::new("viewer-login-mismatch");
        let mut idx = index_aged(vec![issue("a", "todo", 0)], 0, false);
        idx.viewer_login = Some("octocat".into());
        // Stamp a *different* repository's identity: the Zen gate must not read
        // another repo's (or a retargeted project's) login.
        idx.repo = Some(github_board_repo("other/repo"));
        write_board_index("proj", &idx).unwrap();
        assert_eq!(
            read_board_index_viewer_login("proj", &github_cfg()).unwrap(),
            None,
        );
    }

    #[test]
    fn read_board_index_numbers_maps_ids_on_a_matching_remote_index_only() {
        let _iso = IsolatedHome::new("index-numbers");
        let mut idx = index_aged(vec![issue("a", "review", 0)], 0, false);
        idx.numbers.insert("a".into(), 401);
        write_board_index("proj", &idx).unwrap();
        assert_eq!(read_board_index_numbers("proj", &github_cfg()).get("a"), Some(&401));
        // A local backend has no tracker numbers, whatever is on disk.
        assert!(read_board_index_numbers("proj", &IssueTrackerConfig::default()).is_empty());
        // Another repository's index is not this project's.
        idx.repo = Some(github_board_repo("other/repo"));
        write_board_index("proj", &idx).unwrap();
        assert!(read_board_index_numbers("proj", &github_cfg()).is_empty());
    }

    #[test]
    fn patch_replaces_in_place_and_appends_and_preserves_freshness() {
        let _iso = IsolatedHome::new("patch");
        let original = index_aged(vec![issue("a", "todo", 0), issue("b", "todo", 1)], 0, false);
        write_board_index("proj", &original).unwrap();

        // Replace `a` in place (moved to review) — same id, new column.
        patch_board_index_issue("proj", &issue("a", "review", 0)).unwrap();
        // Append a brand-new card.
        patch_board_index_issue("proj", &issue("c", "todo", 2)).unwrap();

        let back = read_board_index("proj").unwrap();
        assert_eq!(back.board.len(), 3, "one replaced in place, one appended");
        let a = back.board.iter().find(|f| f.task.id == "a").unwrap();
        assert_eq!(a.task.column.as_str(), "review", "the move was written through");
        assert!(back.board.iter().any(|f| f.task.id == "c"));
        // The freshness envelope is the daemon's to advance, not the patch's.
        assert_eq!(back.fetched_at, original.fetched_at);
    }

    #[test]
    fn remove_drops_a_card_and_is_a_noop_for_an_unknown_id() {
        let _iso = IsolatedHome::new("remove");
        write_board_index(
            "proj",
            &index_aged(vec![issue("a", "todo", 0), issue("b", "todo", 1)], 0, false),
        )
        .unwrap();

        remove_board_index_issue("proj", "a").unwrap();
        let back = read_board_index("proj").unwrap();
        assert_eq!(back.board.len(), 1);
        assert_eq!(back.board[0].task.id, "b");

        // Removing an id that isn't there leaves the file unchanged.
        remove_board_index_issue("proj", "ghost").unwrap();
        assert_eq!(read_board_index("proj").unwrap().board.len(), 1);
    }

    #[test]
    fn patch_with_number_and_record_number_maintain_the_id_to_number_map() {
        let _iso = IsolatedHome::new("numbers");
        let mut idx = index_aged(vec![issue("a", "todo", 0)], 0, false);
        idx.numbers.insert("a".into(), 1);
        write_board_index("proj", &idx).unwrap();

        // A single-issue fetch write-through carries the number in.
        patch_board_index_issue_with_number("proj", &issue("b", "review", 0), Some(2)).unwrap();
        // A create records a number without touching the board.
        record_board_index_number("proj", "c", 3).unwrap();

        let back = read_board_index("proj").unwrap();
        assert_eq!(back.numbers.get("a"), Some(&1), "existing mapping preserved");
        assert_eq!(back.numbers.get("b"), Some(&2), "patched issue's number recorded");
        assert_eq!(back.numbers.get("c"), Some(&3), "create-recorded number present");

        // Removing an issue drops its number too.
        remove_board_index_issue("proj", "b").unwrap();
        assert_eq!(read_board_index("proj").unwrap().numbers.get("b"), None);
    }

    #[test]
    fn fresh_at_carries_the_numbers_and_survives_a_round_trip() {
        let idx = BoardIndex::fresh_at(
            vec![issue("a", "todo", 0)],
            vec![("a".to_string(), 7)],
            Utc::now().to_rfc3339(),
            Some(4999),
            None,
        );
        assert_eq!(idx.numbers.get("a"), Some(&7));
        // The map round-trips through the on-disk (de)serialization.
        let bytes = serde_json::to_vec(&idx).unwrap();
        let back: BoardIndex = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(back.numbers.get("a"), Some(&7));
    }

    #[test]
    fn concurrent_patches_from_two_threads_both_survive() {
        // Two writers each patch a *different* issue into one seeded index. With
        // the read + publish serialized under the sibling lock, both survive; the
        // pre-fix read-modify-replace loses whichever renamed second. Two flock
        // descriptors in one process exclude each other exactly as two processes
        // do, so two threads faithfully stand in for two `shelbi issue move`s.
        //
        // The spawned threads call the state helper only — never build their own
        // `IsolatedHome`, which would deadlock on the process-global test lock the
        // guard holds for its whole lifetime.
        let _iso = IsolatedHome::new("concurrent-patch");
        write_board_index("proj", &index_aged(vec![issue("base", "todo", 0)], 0, false)).unwrap();

        let t1 = std::thread::spawn(|| {
            for _ in 0..100 {
                patch_board_index_issue("proj", &issue("x", "review", 0)).unwrap();
            }
        });
        let t2 = std::thread::spawn(|| {
            for _ in 0..100 {
                patch_board_index_issue("proj", &issue("y", "review", 0)).unwrap();
            }
        });
        t1.join().unwrap();
        t2.join().unwrap();

        let back = read_board_index("proj").unwrap();
        let ids: std::collections::HashSet<&str> =
            back.board.iter().map(|f| f.task.id.as_str()).collect();
        assert!(ids.contains("base"), "the seeded card is untouched");
        assert!(ids.contains("x"), "thread 1's patch survived the race");
        assert!(ids.contains("y"), "thread 2's patch survived the race");
    }

    #[test]
    fn read_board_index_is_lock_free_while_the_write_lock_is_held() {
        // A reader must acquire nothing: holding the sibling board-index lock (as a
        // concurrent writer would) does not block `read_board_index`. If the read
        // took the lock, this same-thread acquire-then-read would deadlock (flock
        // is not reentrant across two descriptors).
        let _iso = IsolatedHome::new("reader-lockfree");
        write_board_index("proj", &index_aged(vec![issue("a", "todo", 0)], 0, false)).unwrap();

        let path = board_index_path("proj").unwrap();
        let _held = crate::acquire_file_lock(&crate::sibling_lock_path(&path)).unwrap();

        let back = read_board_index("proj").expect("read returns while the write lock is held");
        assert_eq!(back.board.len(), 1);
        assert_eq!(back.board[0].task.id, "a");
    }

    #[test]
    fn patch_and_remove_are_noops_when_no_index_exists() {
        // Before the daemon's first tick there is no file to patch; the write
        // still landed on the backend, and the first tick will include it.
        let _iso = IsolatedHome::new("noindex");
        patch_board_index_issue("proj", &issue("a", "todo", 0)).unwrap();
        remove_board_index_issue("proj", "a").unwrap();
        assert!(read_board_index("proj").is_none());
    }

    // --- staleness UI: freshness / report / banner (Phase 3 §6) --------------

    #[test]
    fn mark_stale_flags_the_index_and_carries_the_budget() {
        // A failed tick rewrites the last good index as stale, keeping the board
        // and its `fetched_at`, and folds in the token's reset so the banner has
        // an HH:MM to show.
        let _iso = IsolatedHome::new("markstale");
        let original = index_aged(vec![issue("a", "review", 0)], 30, false);
        write_board_index("proj", &original).unwrap();

        mark_board_index_stale("proj", Some(42), Some(1_800_000_000)).unwrap();

        let back = read_board_index("proj").unwrap();
        assert!(back.stale, "the index is flagged stale");
        assert_eq!(back.board.len(), 1, "the last good board is kept");
        assert_eq!(back.fetched_at, original.fetched_at, "fetched_at (data age) is untouched");
        assert_eq!(back.remaining, Some(42));
        assert_eq!(back.reset, Some(1_800_000_000));
    }

    #[test]
    fn mark_stale_is_a_noop_with_no_index() {
        let _iso = IsolatedHome::new("markstale-none");
        mark_board_index_stale("proj", Some(1), Some(2)).unwrap();
        assert!(read_board_index("proj").is_none(), "nothing to mark before the first tick");
    }

    /// `tf` as a GitHub issue (the home every GitHub read stamps).
    fn tracked(mut tf: IssueFile) -> IssueFile {
        tf.home = crate::IssueHome::Tracker {
            backend: IssueTrackerBackend::Github,
            identifier: Some("#1".into()),
            url: None,
            rank: None,
        };
        tf
    }

    #[test]
    fn a_tracker_projects_board_read_adds_its_local_issues_from_disk() {
        // The published index is the tracker's board alone; the local half is
        // read from `tasks/` on every read, so a local card's move shows on the
        // next read with no index republish (and no daemon restart).
        let _iso = IsolatedHome::new("split-read");
        write_board_index("proj", &index_aged(vec![tracked(issue("gh-a", "todo", 0))], 0, false))
            .unwrap();
        let mut mine = issue("mine", "todo", 0).task;
        mine.assigned_to = Some("beta".into());
        crate::save_task("proj", &mine, "").unwrap();
        crate::save_task("proj", &issue("shipped", "done", 0).task, "").unwrap();

        let read = |status: &str| -> Vec<String> {
            let report = read_board_report_with_cfg("proj", &github_cfg()).unwrap();
            let BoardState::Warm(mut board) = report.state else {
                panic!("a fresh index reads warm");
            };
            fold_assignment_overlay("proj", &github_cfg(), &mut board);
            board
                .into_iter()
                .filter(|tf| tf.task.column.as_str() == status)
                .map(|tf| format!("{}:{}", tf.task.id, tf.task.assigned_to.unwrap_or_default()))
                .collect()
        };
        assert_eq!(read("todo"), ["gh-a:", "mine:beta"], "the local card follows the tracker's");
        assert!(read("done").is_empty(), "history is not on the open board");

        let mut moved = crate::load_task("proj", "mine").unwrap().task;
        moved.column = shelbi_core::Column::in_progress();
        crate::save_task("proj", &moved, "").unwrap();
        assert_eq!(read("todo"), ["gh-a:"]);
        assert_eq!(read("in-progress"), ["mine:beta"]);
        assert_eq!(read_board_index("proj").unwrap().board.len(), 1, "index untouched");
    }

    #[test]
    fn report_carries_index_freshness_and_read_path() {
        // A warm remote index reports source=Index, path=graphql, and a plain
        // (non-stale) banner.
        let _iso = IsolatedHome::new("report-warm");
        let mut idx = index_aged(vec![issue("a", "todo", 0)], 12, false);
        idx.remaining = Some(4_989);
        idx.reset = Some(1_800_000_000);
        write_board_index("proj", &idx).unwrap();

        let report = read_board_report_with_cfg("proj", &github_cfg()).unwrap();
        assert!(matches!(report.state, BoardState::Warm(_)));
        assert_eq!(report.freshness.source, BoardSource::Index);
        assert_eq!(report.freshness.read_path, ReadPath::Graphql);
        assert_eq!(report.freshness.remaining, Some(4_989));
        let banner = report.freshness.banner().unwrap();
        assert!(banner.starts_with("board "), "{banner}");
        assert!(!banner.contains("stale"), "{banner}");
    }

    #[test]
    fn report_flags_a_stale_index_with_the_reset_in_the_banner() {
        let _iso = IsolatedHome::new("report-stale");
        let mut idx = index_aged(vec![issue("a", "review", 0)], 240, true);
        idx.reset = Some(1_800_000_000);
        write_board_index("proj", &idx).unwrap();

        let report = read_board_report_with_cfg("proj", &github_cfg()).unwrap();
        assert!(matches!(report.state, BoardState::Stale(_)));
        let banner = report.freshness.banner().unwrap();
        assert!(banner.contains("stale"), "{banner}");
        assert!(banner.contains("quota resets"), "{banner}");
    }

    #[test]
    fn report_reports_the_rest_fallback_read_path() {
        let _iso = IsolatedHome::new("report-rest");
        let mut idx = index_aged(vec![issue("a", "todo", 0)], 5, false);
        idx.rest_fallback = true;
        write_board_index("proj", &idx).unwrap();

        let report = read_board_report_with_cfg("proj", &github_cfg()).unwrap();
        assert_eq!(report.freshness.read_path, ReadPath::RestFallback);
    }

    #[test]
    fn a_local_board_has_no_banner() {
        let f = BoardFreshness::local();
        assert_eq!(f.banner(), None, "a local board is authoritative — no banner");
    }

    #[test]
    fn banners_format_each_state() {
        // warm
        let warm = BoardFreshness {
            source: BoardSource::Index,
            stale: false,
            age_secs: Some(12),
            remaining: None,
            reset: None,
            read_path: ReadPath::Graphql,
            rules_notice: None,
        };
        assert_eq!(warm.banner().as_deref(), Some("board 12s"));
        // stale + reset → the plan's exact shape (time is local, so just check the shape)
        let stale = BoardFreshness {
            source: BoardSource::Index,
            stale: true,
            age_secs: Some(240),
            remaining: Some(50),
            reset: Some(1_800_000_000),
            read_path: ReadPath::Graphql,
            rules_notice: None,
        };
        let b = stale.banner().unwrap();
        assert!(b.starts_with("board 4m stale · quota resets "), "{b}");
        // cache fallback reads distinctly
        let cache = BoardFreshness {
            source: BoardSource::CacheFallback,
            stale: true,
            age_secs: None,
            remaining: None,
            reset: None,
            read_path: ReadPath::Unknown,
            rules_notice: None,
        };
        assert_eq!(cache.banner().as_deref(), Some("board cached · no daemon"));
    }

    #[test]
    fn refresh_error_records_reads_and_clears() {
        let _iso = IsolatedHome::new("refresh-error");
        assert!(
            read_board_refresh_error("proj").is_none(),
            "no error before any failure"
        );

        // First failure starts an episode.
        assert!(
            record_board_refresh_error("proj", "no auth token found").unwrap(),
            "first record starts a new episode"
        );
        let first = read_board_refresh_error("proj").expect("error recorded");
        assert_eq!(first.error, "no auth token found");

        // A second failure in the same episode is not a new episode, and it keeps
        // the original `at` timestamp (episode start, not latest tick).
        assert!(
            !record_board_refresh_error("proj", "still failing").unwrap(),
            "second record is the same episode"
        );
        let second = read_board_refresh_error("proj").expect("still recorded");
        assert_eq!(second.error, "still failing", "error text updates");
        assert_eq!(second.at, first.at, "episode-start timestamp is preserved");

        // Clearing removes the sidecar; a later failure is a fresh episode.
        clear_board_refresh_error("proj").unwrap();
        assert!(read_board_refresh_error("proj").is_none(), "cleared");
        clear_board_refresh_error("proj").unwrap(); // idempotent
        assert!(
            record_board_refresh_error("proj", "failed again").unwrap(),
            "a failure after a clear is a new episode"
        );
    }

    #[test]
    fn refresh_error_is_single_lined_and_capped() {
        let _iso = IsolatedHome::new("refresh-error-sanitize");
        let messy = format!("line one\n  line two\t\tspaced\n{}", "x".repeat(400));
        record_board_refresh_error("proj", &messy).unwrap();
        let rec = read_board_refresh_error("proj").unwrap();
        assert!(!rec.error.contains('\n'), "no newlines: {:?}", rec.error);
        assert!(!rec.error.contains('\t'), "no tabs: {:?}", rec.error);
        assert!(
            rec.error.starts_with("line one line two spaced"),
            "whitespace collapsed: {:?}",
            rec.error
        );
        assert!(
            rec.error.chars().count() <= 240,
            "length capped: {} chars",
            rec.error.chars().count()
        );
    }

    #[test]
    fn a_shared_id_names_its_issues_and_the_label_to_remove() {
        assert_eq!(
            shared_id_text("fix-login", &[12, 30]),
            "Issues #12 and #30 both have the id `fix-login`, so Shelbi acts on neither. Keep the label \
             `shelbi:id/fix-login` on the one it belongs to and remove it from the other, which then goes by \
             its number"
        );
        assert!(shared_id_text("a", &[1, 2, 3]).starts_with("Issues #1, #2 and #3 all have the id `a`"));
        assert!(shared_id_text("12", &[12, 30]).contains("Remove the label `shelbi:id/12` from every issue but #12"));
    }
}
