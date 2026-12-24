//! `shelbi status` — bootstrap snapshot for the orchestrator agent (and
//! a human-friendly summary for interactive use).
//!
//! Three shapes:
//!
//! - `shelbi status` — one-line-per-section human summary
//!   (`board:`, `workspaces:`, `zen:`, `handoff:`). Read-only, side-effect free.
//! - `shelbi status --full` — the full orchestrator bootstrap payload:
//!   board (all columns), workspaces (idle vs busy), zen (mode +
//!   crash flag), and a handoff-presence line. Idempotent — safe to
//!   re-run. Does NOT print `handoff.md` contents and does NOT delete
//!   anything.
//! - `shelbi status --handoff` — print the contents of the project's
//!   `handoff.md` (`~/.shelbi/projects/<name>/handoff.md`, the one handoff
//!   file) and then delete it. Write-then-delete so a crash between the two
//!   doesn't lose the note. No-op when the file is absent. A launch normally
//!   claims the file and injects it into the new orchestrator's prompt
//!   before the orchestrator gets here, so this only finds one written
//!   since.
//!
//! Both flags compose: `shelbi status --full --handoff` prints the full
//! snapshot followed by the handoff-consume block in a single call.
//!
//! The legacy `shelbi status list` subcommand — which prints the
//! project's status catalogue from `workflows/statuses.yaml` — is kept
//! for backwards compatibility. It's disjoint from the flag-driven
//! snapshot path.

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

use anyhow::{anyhow, Result};
use chrono::{DateTime, Duration, Utc};
use clap::Subcommand;
use shelbi_core::{IntegrationMode, MachineKind, StatusCategory};
use shelbi_state::tailnet::Offline;
use shelbi_state::{read_state, ZenModeState};

use super::require_project;

/// How many bytes off the tail of `~/.shelbi/events.log` to scan for a
/// `project=<name> zen=off reason=crash-recovery` line. The log is
/// append-only and grows without bound between rotations, so we seek to
/// the last chunk rather than reading the whole file on every `status`
/// bootstrap (F9). 64 KiB is hundreds of event lines — far more than a
/// single crash-to-`status` window — and a crash line older than that is
/// also older than [`CRASH_EVENT_MAX_AGE_SECS`] and wouldn't be flagged
/// anyway.
const CRASH_EVENT_TAIL_BYTES: u64 = 64 * 1024;

/// Wall-clock window (seconds) a crash-recovery line must fall within to
/// be flagged (F20). A line-count heuristic alone re-fires a three-week-
/// old crash forever on a quiet hub and scrolls a real one out of view on
/// a busy one; keying off the line's own RFC3339 timestamp makes "recent"
/// mean recent. Six hours comfortably spans a work session's bootstraps
/// without resurfacing yesterday's already-dismissed recovery.
const CRASH_EVENT_MAX_AGE_SECS: i64 = 6 * 60 * 60;

#[derive(Debug, Subcommand)]
pub enum StatusCmd {
    /// Print the canonical status list — order, id, name, category —
    /// from `workflows/statuses.yaml`. Order here is the left-to-right
    /// column order used by every view in the project.
    List,
}

/// Entry point for `shelbi status [--full] [--handoff] [list]`. `cmd` is
/// the legacy subcommand path (currently just `list`); when it's `None`
/// we run the snapshot with whatever combination of flags the user
/// passed.
pub fn run(
    project: Option<String>,
    cmd: Option<StatusCmd>,
    full: bool,
    handoff: bool,
) -> Result<()> {
    let project = require_project(project)?;
    if handoff {
        // Consuming handoff.md deletes it, so this is the mutating status
        // shape and must not run against a stale daemon.
        super::hub_version::ensure_daemon_matches_for_mutation()?;
    } else {
        super::hub_version::warn_on_mismatch();
    }
    match cmd {
        Some(StatusCmd::List) => list(&project),
        None => snapshot(&project, full, handoff),
    }
}

fn list(project: &str) -> Result<()> {
    let statuses = shelbi_state::load_project_statuses(project).map_err(|e| anyhow!(e))?;
    println!("{:<7} {:<13} {:<15} CATEGORY", "ORDER", "ID", "NAME");
    for (idx, st) in statuses.statuses.iter().enumerate() {
        println!(
            "{:<7} {:<13} {:<15} {}",
            idx + 1,
            st.id,
            st.name,
            st.category,
        );
    }
    Ok(())
}

/// Drive the snapshot path. `full=false, handoff=false` emits the
/// concise summary; `full=true` emits the full sectioned payload;
/// `handoff=true` consumes `handoff.md`. Both flags compose — `--full`
/// runs first (safe/idempotent), then `--handoff` writes and deletes.
fn snapshot(project: &str, full: bool, handoff: bool) -> Result<()> {
    if full {
        print_full(project)?;
    } else if !handoff {
        print_summary(project)?;
    }
    if handoff {
        if full {
            // Blank line so the handoff block reads separately from the
            // full snapshot above it.
            println!();
        }
        consume_handoff(project)?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Summary (default, no flags)

fn print_summary(project: &str) -> Result<()> {
    let counts = category_counts(project)?;
    println!(
        "board: {} backlog / {} ready / {} active / {} handoff / {} done",
        counts.backlog, counts.ready, counts.active, counts.handoff, counts.done,
    );

    println!("workspaces: {}", workspace_counts(project)?.summary_line());
    for line in session_lines(project) {
        println!("  {line}");
    }

    let zen = zen_snapshot(project)?;
    println!("zen: {}", zen.summary_line());

    let hp = handoff_present(project)?;
    println!(
        "handoff: {}",
        if hp {
            "present (run `shelbi status --handoff` to consume)"
        } else {
            "none"
        }
    );

    println!("daemon: {}", super::hub_version::status_line());
    if let Some(line) = session_lost_line() {
        println!("{line}");
    }
    if let Some(line) = super::codex_server::stale_line() {
        println!("{line}");
    }
    if let Some(line) = tracker_summary_line(project) {
        println!("github: {line}");
    }
    if let Some(line) = disk_warning_line(project) {
        println!("disk: {line}");
    }
    for task in review_tasks_missing_pr(project) {
        println!("review: {task} — no PR");
    }
    Ok(())
}

/// A visible low-disk warning line for `shelbi status`, or `None` when free
/// space on the hub volume is healthy (the status stays quiet above the
/// threshold) or can't be probed.
///
/// Best-effort and side-effect free, like [`review_tasks_missing_pr`]: any
/// failure (project unreadable, no local machine, `statvfs` unavailable) drops
/// the check rather than the whole `status` output. The hub machine's
/// `work_dir` is the volume that fills with build output, so it is the one
/// probed.
/// A one-line warning when the daemon has recorded that it isn't in the macOS
/// login session. `None` in the healthy (marker-absent) case.
fn session_lost_line() -> Option<String> {
    shelbi_state::read_session_lost()
        .map(|r| format!("session: ⚠ {}", r.banner()))
}

/// The session each slot at work runs, and whether its next relaunch brings it
/// back: `alpha: fix-login, Claude Code 7d2c6c1e-… · resumes on relaunch`. In
/// the project's order of workspaces; best-effort, like the other lines here.
fn session_lines(project: &str) -> Vec<String> {
    let Ok(p) = shelbi_state::load_project(project) else {
        return Vec::new();
    };
    let Ok(occupancy) = shelbi_state::BoardOccupancy::read(&p) else {
        return Vec::new();
    };
    let mut sessions = shelbi_orchestrator::workspace::working_sessions(&p, &occupancy);
    sessions.sort_by_key(|s| p.workspaces.iter().position(|w| w.name == s.workspace));
    sessions.iter().map(|s| format!("{}: {}, {}", s.workspace, s.task_id, s.label())).collect()
}

fn disk_warning_line(project: &str) -> Option<String> {
    let p = shelbi_state::load_project(project).ok()?;
    let work_dir = p
        .machines
        .iter()
        .find(|m| matches!(m.kind, MachineKind::Local))
        .map(|m| m.work_dir.clone())?;
    let free = shelbi_state::disk::free_space_bytes(&work_dir)?;
    disk_warning_from(&work_dir, p.disk.low_free_bytes(), free)
}

/// Pure decision + rendering for the low-disk `status` line: `Some(line)` when
/// `free` is below `threshold`, `None` otherwise. Split out so the
/// threshold/formatting is unit-testable without a project on disk or a live
/// `statvfs`.
fn disk_warning_from(work_dir: &std::path::Path, threshold: u64, free: u64) -> Option<String> {
    if free >= threshold {
        return None;
    }
    Some(format!(
        "LOW — {} GiB free on {} (warns below {} GiB)",
        shelbi_state::format_gib(free),
        work_dir.display(),
        shelbi_state::format_gib(threshold),
    ))
}

/// Ids of review-column (handoff-category) tasks whose PR-opening workflow
/// declares `open_pr` yet have no open GitHub PR for their branch — the
/// review-with-no-PR state the ready-handoff gate is meant to prevent, surfaced
/// here so any that slip through (a manual move, an out-of-band PR close) are
/// visible instead of silent.
///
/// Best-effort and side-effect free: every failure (project unreadable, no hub
/// machine, a `gh` error) drops the check rather than the whole `status`
/// output, and a task is flagged only when its workflow actually opens PRs — so
/// a subtask / research flow that never opens one is never mislabeled.
fn review_tasks_missing_pr(project: &str) -> Vec<String> {
    let Ok(p) = shelbi_state::load_project(project) else {
        return Vec::new();
    };
    // A project that isn't on GitHub reviews and merges without PRs, so none
    // of its cards is missing one. On GitHub the `gh pr list --head <branch>`
    // probe runs from the hub's checkout, which names the right repository.
    if !shelbi_state::git_host::for_project(&p).on_github() {
        return Vec::new();
    }
    let Ok(board) = shelbi_state::read_board(project) else {
        return Vec::new();
    };
    let mut missing = Vec::new();
    for tf in board.into_issues() {
        if tf.task.column.category() != StatusCategory::Handoff {
            continue;
        }
        let Some(branch) = tf.task.branch.as_deref() else {
            continue;
        };
        // Only a workflow that opens PRs can be "missing" one.
        let Ok(workflow) = shelbi_state::load_task_workflow(project, &p, &tf.task) else {
            continue;
        };
        if !workflow_opens_pr(&workflow) {
            continue;
        }
        // Ok(None) is a clean "no open PR"; a real gh error (auth/network)
        // propagates as Err and we skip rather than cry wolf.
        if let Ok(None) = shelbi_orchestrator::actions::detect_open_pr(&p, branch) {
            missing.push(tf.task.id.clone());
        }
    }
    missing
}

/// Whether any transition in `workflow` declares the `open_pr` action — i.e.
/// the workflow's review stage is PR-backed. Used to avoid flagging a review
/// task in a PR-less flow (subtask/research) as "no PR".
fn workflow_opens_pr(workflow: &shelbi_core::Workflow) -> bool {
    workflow
        .transitions
        .iter()
        .flatten()
        .any(|t| t.actions.contains(&shelbi_core::TransitionAction::OpenPr))
}

// ---------------------------------------------------------------------------
// Full snapshot (--full)

fn print_full(project: &str) -> Result<()> {
    println!("## Board");
    println!();
    super::issue::print_board(project)?;

    println!();
    println!("## Workspaces");
    println!();
    super::workspace::print_workspaces(project)?;
    let sessions = session_lines(project);
    if !sessions.is_empty() {
        println!("\nsessions:");
        for line in sessions {
            println!("  {line}");
        }
    }
    print_orchestrator_integration(project)?;

    println!();
    println!("## Zen");
    println!();
    let zen = zen_snapshot(project)?;
    print_zen_full(&zen);

    println!();
    println!("## Handoff");
    println!();
    let present = handoff_present(project)?;
    if present {
        println!("handoff.md present — run `shelbi status --handoff` to read and consume it.");
    } else {
        println!("no handoff.md present");
    }

    println!();
    println!("## Daemon");
    println!();
    println!("daemon: {}", super::hub_version::status_line());
    if let Some(line) = session_lost_line() {
        println!("{line}");
    }
    if let Some(line) = super::codex_server::stale_line() {
        println!("{line}");
    }

    if let Some(line) = disk_warning_line(project) {
        println!();
        println!("## Disk");
        println!();
        println!("{line}");
    }

    // The remote tracker's budget block: Linear's own section for a Linear
    // board, the GitHub section otherwise.
    if let Some(section) = linear_section(project) {
        println!();
        println!("## Linear");
        println!();
        print!("{section}");
    } else if let Some(section) = github_section(project) {
        println!();
        println!("## GitHub");
        println!();
        print!("{section}");
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// GitHub section (--full) + summary line (Phase 3 §6)

/// The `## Linear` section for a Linear project (account, filters, the key's
/// two buckets, the last refresh and the request rate); `None` for any other
/// backend. See [`super::linear_health`].
fn linear_section(project: &str) -> Option<String> {
    let now = Utc::now();
    let health = super::linear_health::LinearHealth::read(project, now)?;
    let freshness = shelbi_state::read_board_report(project).ok().map(|r| r.freshness);
    Some(super::linear_health::status_section(&health, freshness.as_ref(), now))
}

/// The rate-limit / freshness snapshot for a remote (github) project's board:
/// remaining + reset per budget, requests observed in the last hour, the index
/// age, and which read path is active. `None` for a `file_system` project, which
/// has no API budget or read path. All reads are best-effort and side-effect free.
fn github_section(project: &str) -> Option<String> {
    let cfg = shelbi_state::load_project(project).ok()?.issue_tracker;
    if !cfg.backend.is_remote() || cfg.backend == shelbi_core::IssueTrackerBackend::Linear {
        return None;
    }
    let now = Utc::now();
    let freshness = shelbi_state::read_board_report_with_cfg(project, &cfg)
        .ok()
        .map(|r| r.freshness);
    let budget = github_budget_snapshot(project);
    let rates = shelbi_state::gh_requests::rates_in_window(
        std::time::Duration::from_secs(3600),
        now,
    );

    // The daemon's last refresh failure for this project, if the most recent tick
    // failed and no fresh index landed. Surfaced on the board-index line so a cold
    // or aging board explains itself ("last error: no auth token found …").
    let refresh_error = shelbi_state::read_board_refresh_error(project);

    // Whether the daemon has published an index this project can serve. An
    // aged/stale index still counts as published; its absence — or an index that
    // cannot serve because it describes a different repository or a pre-identity
    // shape — is "never published", the state a failing token probe or a retarget
    // leaves the board in.
    let index_published =
        shelbi_state::read_valid_board_index(project, shelbi_state::expected_board_repo(&cfg).as_deref())
            .is_some();

    let mut out = String::new();
    // Read path + index age.
    match (&freshness, index_published) {
        (Some(f), true) => {
            out.push_str(&format!("read path: {}\n", f.read_path.as_str()));
            let age = f
                .age_secs
                .map(|s| format!("{s}s old"))
                .unwrap_or_else(|| "age unknown".to_string());
            let freshness_word = match f.source {
                shelbi_state::BoardSource::CacheFallback => "cache fallback (no daemon)",
                _ if f.stale => "stale",
                _ => "warm",
            };
            out.push_str(&format!("board index: {age} ({freshness_word})\n"));
        }
        // No index on disk. If the daemon recorded why (a failing refresh), say
        // "never published" and let the last-error line below explain it;
        // otherwise the daemon simply hasn't published its first index yet.
        (_, false) if refresh_error.is_some() => {
            out.push_str("read path: unknown\nboard index: never published\n");
        }
        _ => {
            out.push_str("read path: unknown\nboard index: (no index published)\n");
        }
    }
    if let Some(err) = &refresh_error {
        out.push_str(&format!("last error: {} (at {})\n", err.error, err.at));
    }
    // The connection-level circuit breaker is per token, shared across both
    // budgets — a dead network parks all board reads. Surface it once (not per
    // budget) so an operator sees "unreachable" as the reason the board stalled.
    if let Some(until) = budget.as_ref().and_then(|s| {
        shelbi_state::gh_budget::unreachable_verdict(&s.unreachable, now.timestamp())
    }) {
        let until_str = format_epoch_local(until)
            .map(|hm| format!(", retrying after {hm}"))
            .unwrap_or_default();
        out.push_str(&format!("network: unreachable (board reads parked{until_str})\n"));
    }
    // Per-budget: remaining, reset, requests in the last hour.
    for (label, budget_kind) in [
        ("graphql", shelbi_state::gh_budget::Budget::Graphql),
        ("rest", shelbi_state::gh_budget::Budget::Rest),
    ] {
        let tier = budget.as_ref().map(|s| s.tier(budget_kind));
        let remaining = tier
            .and_then(|t| t.remaining)
            // Fall back to the index's last-seen remaining for the graphql budget.
            .or_else(|| {
                if matches!(budget_kind, shelbi_state::gh_budget::Budget::Graphql) {
                    freshness.as_ref().and_then(|f| f.remaining.map(|r| r as i64))
                } else {
                    None
                }
            });
        let reset = tier
            .and_then(|t| t.reset_at)
            .or_else(|| {
                if matches!(budget_kind, shelbi_state::gh_budget::Budget::Graphql) {
                    freshness.as_ref().and_then(|f| f.reset)
                } else {
                    None
                }
            });
        let rate = rates.iter().find(|r| r.budget == budget_kind);
        // `count` is spent requests; failed attempts (a dead network) and 304
        // conditional-GET reads are shown separately so neither reads as spend.
        let count = rate.map(|r| r.count).unwrap_or(0);
        let failed = rate.map(|r| r.failed).unwrap_or(0);
        let not_modified = rate.map(|r| r.not_modified).unwrap_or(0);
        let failed_str = if failed > 0 {
            format!(" ({failed} failed)")
        } else {
            String::new()
        };
        let not_modified_str = if not_modified > 0 {
            format!(" ({not_modified} not-modified)")
        } else {
            String::new()
        };
        let remaining_str = remaining
            .map(|r| format!("{r} remaining"))
            .unwrap_or_else(|| "remaining unknown".to_string());
        let reset_str = reset
            .and_then(format_epoch_local)
            .map(|hm| format!(", resets {hm}"))
            .unwrap_or_default();
        let parked = tier
            .and_then(|t| t.parked_until)
            .filter(|until| *until > now.timestamp())
            .is_some();
        let parked_str = if parked { " · parked" } else { "" };
        out.push_str(&format!(
            "{label} budget: {remaining_str}{reset_str} · {count} request{} in the last hour{failed_str}{not_modified_str}{parked_str}\n",
            if count == 1 { "" } else { "s" },
        ));
    }
    Some(out)
}

/// The concise one-liner for bare `shelbi status`: board age plus the tracker's
/// remaining budget (GitHub's GraphQL points, or the Linear key's tighter
/// bucket). `None` for a non-remote backend.
fn tracker_summary_line(project: &str) -> Option<String> {
    let cfg = shelbi_state::load_project(project).ok()?.issue_tracker;
    if !cfg.backend.is_remote() {
        return None;
    }
    let freshness = shelbi_state::read_board_report_with_cfg(project, &cfg)
        .ok()
        .map(|r| r.freshness)?;
    let board = freshness.banner().unwrap_or_else(|| "board (no index)".to_string());
    if cfg.backend == shelbi_core::IssueTrackerBackend::Linear {
        let suffix = super::linear_health::LinearHealth::read(project, Utc::now())
            .and_then(|h| super::linear_health::summary_suffix(&h));
        return Some(match suffix {
            Some(s) => format!("{board} · {s}"),
            None => board,
        });
    }
    let budget = github_budget_snapshot(project);
    let remaining = budget
        .as_ref()
        .and_then(|s| s.tier(shelbi_state::gh_budget::Budget::Graphql).remaining)
        .or_else(|| freshness.remaining.map(|r| r as i64));
    match remaining {
        Some(r) => Some(format!("{board} · graphql {r} left")),
        None => Some(board),
    }
}

/// Read the token's persisted rate-limit budget for `project`, or `None` when the
/// token can't be resolved (then the section falls back to the index's numbers).
fn github_budget_snapshot(project: &str) -> Option<shelbi_state::gh_budget::RateLimitState> {
    let token = shelbi_state::resolve_github_token_by_name(project).ok()?;
    let key = shelbi_state::gh_budget::token_key(token.expose());
    Some(shelbi_state::gh_budget::read_state(&key))
}

/// Format an epoch (seconds) as a local `HH:MM`, or `None` when unrepresentable.
fn format_epoch_local(epoch: i64) -> Option<String> {
    DateTime::from_timestamp(epoch, 0)
        .map(|dt| dt.with_timezone(&chrono::Local).format("%H:%M").to_string())
}

/// Print the orchestrator's integration-health line for the `## Workspaces`
/// section. The declared workspaces already carry their `INTEG` column; the
/// orchestrator has no workspace slot, so it gets this dedicated line — the
/// one place a disengaged native Codex bridge (and any stuck delivery queue)
/// becomes visible without hand-reading `codex-thread.json`.
fn print_orchestrator_integration(project: &str) -> Result<()> {
    let health =
        shelbi_orchestrator::wake::codex_integration_health(project).map_err(|e| anyhow!(e))?;
    println!("{}", orchestrator_integration_line(health.as_ref()));
    Ok(())
}

/// Format the orchestrator integration line. `None` means the orchestrator
/// runner isn't the native Codex bridge, so it reports the ordinary
/// verified-submission tier (`conventional`). A disengaged bridge reports
/// `degraded` with its recorded `reason=`; an undelivered queue appends
/// `pending_batches=` and the `oldest=` event timestamp so a stuck queue is
/// visible at a glance.
fn orchestrator_integration_line(
    health: Option<&shelbi_orchestrator::wake::CodexIntegrationHealth>,
) -> String {
    let Some(health) = health else {
        return format!("orchestrator  integration={}", IntegrationMode::Conventional);
    };
    let mut line = format!("orchestrator  integration={}", health.mode());
    if let Some(injection) = &health.system_skill_injection {
        line.push_str(&format!(" system_skill={injection}"));
    }
    match &health.inactive_reason {
        Some(reason) => line.push_str(&format!(" reason={reason}")),
        // A disengaged bridge with no recorded reason predates reason tracking;
        // still flag it rather than leaving the `degraded` unexplained.
        None if !health.native_active => line.push_str(" reason=unknown"),
        None => {}
    }
    if health.pending_batches > 0 {
        line.push_str(&format!(" pending_batches={}", health.pending_batches));
        if let Some(timestamp) = &health.oldest_pending_timestamp {
            line.push_str(&format!(" oldest={timestamp}"));
        }
    }
    line
}

fn print_zen_full(zen: &ZenSnapshot) {
    println!("mode: {}", zen.mode);
    match zen.last_crashed_at {
        Some(ts) => match &zen.last_crash_record {
            Some(record) => println!("last crash: {}  ({record})", ts.to_rfc3339()),
            None => println!("last crash: {}", ts.to_rfc3339()),
        },
        None => println!("last crash: never"),
    }
    if let Some(alive) = zen.orchestrator_alive_at {
        println!("orchestrator alive: {}", alive.to_rfc3339());
    }
    if zen.crash_recovery_event {
        println!(
            "crash-recovery: recent `zen=off reason=crash-recovery` event in events.log — \
             review in-flight work before re-enabling with `shelbi zen on`",
        );
    }
}

// ---------------------------------------------------------------------------
// Handoff consumption (--handoff)

fn consume_handoff(project: &str) -> Result<()> {
    // A handoff left at a pre-upgrade location is this file's to read.
    if let Err(e) = shelbi_state::migrate_legacy_orchestrator_handoff(project) {
        eprintln!("warning: couldn't migrate a pre-upgrade handoff: {e}");
    }
    let path = handoff_path(project)?;
    let contents = match fs::read_to_string(&path) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            println!("(no handoff.md to consume)");
            return Ok(());
        }
        Err(e) => {
            return Err(anyhow!("reading {}: {e}", path.display()));
        }
    };
    // WRITE first so a crash between print and unlink loses nothing —
    // the note stays on disk and the next `--handoff` invocation
    // re-consumes it.
    println!("--- handoff.md ({}) ---", path.display());
    print!("{contents}");
    if !contents.ends_with('\n') {
        println!();
    }
    println!("--- end handoff.md ---");
    // Best-effort delete: a read that succeeded followed by an unlink
    // failure (permissions, race) is surfaced but not fatal — the
    // caller already got the content and can re-run on the next
    // bootstrap if the file re-appears.
    if let Err(e) = fs::remove_file(&path) {
        eprintln!(
            "warning: consumed handoff.md but failed to delete {}: {e}",
            path.display()
        );
    }
    Ok(())
}

fn handoff_present(project: &str) -> Result<bool> {
    Ok(handoff_path(project)?.exists())
}

/// The project's one handoff file, `~/.shelbi/projects/<name>/handoff.md`:
/// the one the orchestrator writes when asked and the launch claims.
fn handoff_path(project: &str) -> Result<PathBuf> {
    shelbi_state::orchestrator_handoff_path(project).map_err(|e| anyhow!(e))
}

// ---------------------------------------------------------------------------
// Shared shape helpers

#[derive(Debug, Default)]
struct CategoryCounts {
    backlog: usize,
    ready: usize,
    active: usize,
    handoff: usize,
    done: usize,
}

fn category_counts(project: &str) -> Result<CategoryCounts> {
    // Read the board from the daemon-owned `board-index.json` (§5), never a
    // backend sweep. On a remote backend the index is the *open* board, so the
    // terminal `done` history is not in it (it is loaded on demand); the summary
    // therefore counts the done cards present in the read — the full board on a
    // `file_system` project, and the open pipeline on a remote one. The full
    // done history is a `shelbi issue list --status done` away.
    let tasks = shelbi_state::read_board(project)
        .map_err(|e| anyhow!(e))?
        .into_issues();
    let mut c = CategoryCounts::default();
    for tf in &tasks {
        match tf.task.column.category() {
            StatusCategory::Backlog => c.backlog += 1,
            StatusCategory::Ready => c.ready += 1,
            StatusCategory::Active => c.active += 1,
            StatusCategory::Handoff => c.handoff += 1,
            StatusCategory::Done => c.done += 1,
            // No default-workflow status maps to `Archived`; if a
            // custom workflow adds one, it silently drops out of the
            // summary line rather than distorting the shape. The
            // `--full` board dump below still surfaces it.
            StatusCategory::Archived => {}
        }
    }
    Ok(c)
}

/// The project's workspaces by what they can do now.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct WorkspaceCounts {
    idle: usize,
    /// [`shelbi_state::SlotOccupancy::is_busy`], wherever it is.
    pub(crate) busy: usize,
    /// Not busy, on a machine that is offline.
    offline: usize,
    /// Those machines.
    machines: BTreeMap<String, Offline>,
}

impl WorkspaceCounts {
    fn summary_line(&self) -> String {
        let WorkspaceCounts { idle, busy, offline, machines } = self;
        if idle + busy + offline == 0 {
            return "(none declared)".into();
        }
        let mut line = format!("{idle} idle, {busy} busy");
        if *offline > 0 {
            let machines = machines.iter().map(|(name, it)| match it.detail(Utc::now()) {
                Some(detail) => format!("{name}, {detail}"),
                None => name.clone(),
            });
            let machines = machines.collect::<Vec<_>>().join("; ");
            line.push_str(&format!(", {offline} offline ({machines})"));
        }
        line
    }
}

/// Count `project`'s declared workspaces. Also used by the daemon version gate
/// to decide whether an automatic daemon restart is safe.
pub(crate) fn workspace_counts(project: &str) -> Result<WorkspaceCounts> {
    let p = shelbi_state::load_project(project).map_err(|e| anyhow!(e))?;
    let occupancy = shelbi_state::BoardOccupancy::read(&p).map_err(|e| anyhow!(e))?;
    let down = shelbi_state::tailnet::offline_machines(&p);
    let mut counts = WorkspaceCounts::default();
    for w in &p.workspaces {
        if occupancy.of(&w.name).is_busy() {
            counts.busy += 1;
        } else if let Some(it) = down.get(&w.machine) {
            counts.offline += 1;
            counts.machines.insert(w.machine.clone(), *it);
        } else {
            counts.idle += 1;
        }
    }
    Ok(counts)
}

#[derive(Debug)]
struct ZenSnapshot {
    mode: ZenModeState,
    /// The *actual* last-crash time, derived from the crash record (never the
    /// liveness heartbeat) via [`shelbi_state::orchestrator_crash_display_time`].
    /// `None` means no crash has been recorded, which renders as `never`.
    last_crashed_at: Option<DateTime<Utc>>,
    /// Pointer to the most recent orchestrator crash record, when one was
    /// captured. Rendered inline with `last crash` so the post-mortem (exit
    /// code/signal + output tail) is one open away.
    last_crash_record: Option<String>,
    /// Liveness heartbeat ([`State::zen_orchestrator_alive_at`]): when the
    /// orchestrator was last known alive. Shown on its own honestly-labeled
    /// line so it is never mistaken for a crash time.
    orchestrator_alive_at: Option<DateTime<Utc>>,
    /// True when the tail of `events.log` shows a recent
    /// `project=<name> zen=off reason=crash-recovery` line. Surfaced
    /// separately from `mode` because the mode was reset to `off` at
    /// crash time — the event line is what the orchestrator uses to
    /// flag the recovery in its first reply.
    crash_recovery_event: bool,
}

impl ZenSnapshot {
    fn summary_line(&self) -> String {
        let mode = self.mode.as_str();
        if self.crash_recovery_event {
            format!("{mode} (crash-recovery flagged)")
        } else {
            mode.to_string()
        }
    }
}

fn zen_snapshot(project: &str) -> Result<ZenSnapshot> {
    let state = read_state(project).map_err(|e| anyhow!(e))?;
    let crash_recovery_event = has_recent_crash_event(project)?;
    Ok(ZenSnapshot {
        mode: state.zen_mode,
        last_crashed_at: shelbi_state::orchestrator_crash_display_time(&state),
        orchestrator_alive_at: state.zen_orchestrator_alive_at,
        last_crash_record: state.orchestrator_last_crash_record,
        crash_recovery_event,
    })
}

/// Scan the tail of `~/.shelbi/events.log` for a *recent*
/// `project=<name> zen=off reason=crash-recovery` line. "Recent" is a
/// wall-clock window ([`CRASH_EVENT_MAX_AGE_SECS`]) measured off the
/// line's own leading RFC3339 timestamp, not a line count (F20). Only the
/// last [`CRASH_EVENT_TAIL_BYTES`] of the log are read, seeking rather
/// than slurping the whole (unbounded) file (F9).
///
/// Returns `false` on any I/O error or when the log is absent — the
/// summary already prints the mode, so a missing signal degrades to "no
/// crash flag" and the orchestrator's first reply is unaffected.
fn has_recent_crash_event(project: &str) -> Result<bool> {
    let read = match shelbi_state::read_event_log_tail(CRASH_EVENT_TAIL_BYTES) {
        Ok(read) => read,
        Err(_) => return Ok(false),
    };
    let tail = read.text();
    let needle_project = format!(" project={project} ");
    let cutoff = Utc::now() - Duration::seconds(CRASH_EVENT_MAX_AGE_SECS);
    // Newest-first. The first crash line whose timestamp is inside the
    // window wins; a line whose timestamp doesn't parse is skipped rather
    // than trusted. An ancient crash beyond the tail chunk is simply not
    // seen — which is also beyond the age window, so the answer is the same.
    for line in tail.lines().rev() {
        if line.contains(&needle_project)
            && line.contains("zen=off")
            && line.contains("reason=crash-recovery")
        {
            if let Some(ts) = event_line_timestamp(line) {
                if ts >= cutoff {
                    return Ok(true);
                }
            }
        }
    }
    Ok(false)
}

/// Parse the leading RFC3339 timestamp off an `events.log` line. Every
/// writer prefixes `<rfc3339> ` (see the `append_*` family in
/// `shelbi_state`), so the timestamp is the whitespace-delimited first
/// token. Returns `None` when it doesn't parse.
fn event_line_timestamp(line: &str) -> Option<DateTime<Utc>> {
    let token = line.split_whitespace().next()?;
    DateTime::parse_from_rfc3339(token)
        .ok()
        .map(|dt| dt.with_timezone(&Utc))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::test_support::ENV_LOCK as TEST_LOCK;
    use shelbi_core::{default_project_statuses, Column, ProjectStatuses, GIB};
    use std::path::PathBuf;

    /// `status`, `open` and the machines view all answer from
    /// [`shelbi_state::BoardOccupancy`], so they can't disagree about a slot. The
    /// board covers each shape the old per-view predicates drifted on: a running
    /// gate, a dev slot with a queued review, a loaded review, a pre-assignment.
    #[test]
    fn status_open_and_machines_report_the_same_occupancy() {
        let _g = TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        std::fs::write(
            home.join("projects").join("occ.yaml"),
            "name: occ\n\
repo: /tmp/occ\n\
default_branch: main\n\
orchestrator:\n\
\x20 runner: claude\n\
agent_runners:\n\
\x20 claude:\n\
\x20\x20\x20 command: claude\n\
\x20\x20\x20 flags: []\n\
machines:\n\
\x20 - name: local\n\
\x20\x20\x20 kind: local\n\
\x20\x20\x20 work_dir: /tmp/occ\n\
workspaces:\n\
\x20 - { name: gate-slot, machine: local }\n\
\x20 - { name: handed-off, machine: local }\n\
\x20 - { name: preassigned, machine: local }\n\
\x20 - { name: idle, machine: local }\n\
\x20 - { name: review-1, machine: local, tags: [review] }\n",
        )
        .unwrap();
        let workflows = shelbi_state::workflows_dir("occ").unwrap();
        std::fs::create_dir_all(&workflows).unwrap();
        std::fs::write(
            workflows.join("statuses.yaml"),
            "statuses:\n\
\x20 - { id: backlog, name: Backlog, category: backlog }\n\
\x20 - { id: todo, name: Todo, category: ready }\n\
\x20 - { id: in-progress, name: InProgress, category: active }\n\
\x20 - { id: adversarial-review, name: Gate, category: active }\n\
\x20 - { id: review, name: Review, category: handoff }\n\
\x20 - { id: done, name: Done, category: done }\n",
        )
        .unwrap();
        std::fs::write(
            workflows.join("default.yaml"),
            "name: default\n\
statuses:\n\
\x20 - { id: backlog, owner: user }\n\
\x20 - { id: todo, owner: agent, agent: orchestrator }\n\
\x20 - { id: in-progress, owner: agent, agent: developer }\n\
\x20 - { id: adversarial-review, owner: agent, agent: adversarial-review }\n\
\x20 - { id: review, owner: user }\n\
\x20 - { id: done, owner: user }\n",
        )
        .unwrap();
        for (id, column, workspace) in [
            ("t-gate", "adversarial-review", "gate-slot"),
            ("t-queued", "review", "handed-off"),
            ("t-next", "todo", "preassigned"),
            ("t-loaded", "review", "review-1"),
        ] {
            let mut issue = ifile(id, column).task;
            issue.assigned_to = Some(workspace.to_string());
            shelbi_state::save_task("occ", &issue, "").unwrap();
        }

        let project = shelbi_state::load_project("occ").unwrap();
        let open_refuses: Vec<&str> = project
            .workspaces
            .iter()
            .filter(|w| super::super::open::workspace_is_busy(&project, &w.name))
            .map(|w| w.name.as_str())
            .collect();
        assert_eq!(open_refuses, ["gate-slot", "review-1"]);

        let counts = WorkspaceCounts { idle: 3, busy: open_refuses.len(), ..Default::default() };
        assert_eq!(workspace_counts("occ").unwrap(), counts);

        let model = shelbi_orchestrator::machines_model::read_machines_model("occ").unwrap();
        let machines_busy: Vec<String> = model
            .machines
            .iter()
            .flat_map(|m| &m.workspaces)
            .filter(|w| w.assignment.task().is_some())
            .map(|w| w.name.clone())
            .collect();
        assert_eq!(machines_busy, open_refuses);

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn disk_warning_fires_below_threshold_and_is_quiet_above() {
        let dir = std::path::Path::new("/work/dir");
        // Below threshold → a visible LOW line naming the free space + threshold.
        let line = disk_warning_from(dir, 20 * GIB, 7 * GIB + GIB / 10).expect("should warn");
        assert!(line.starts_with("LOW — 7.1 GiB free on /work/dir"), "{line}");
        assert!(line.contains("warns below 20.0 GiB"), "{line}");
        // At or above threshold → quiet.
        assert_eq!(disk_warning_from(dir, 20 * GIB, 20 * GIB), None);
        assert_eq!(disk_warning_from(dir, 20 * GIB, 40 * GIB), None);
    }

    fn fresh_home() -> PathBuf {
        let p = std::env::temp_dir().join(format!(
            "shelbi-cli-status-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&p).unwrap();
        // Register the `p` project these tests seed against, so the board reads
        // (`category_counts`, `workspace_counts`) can resolve an `IssueStore`.
        let projects = p.join("projects");
        std::fs::create_dir_all(&projects).unwrap();
        std::fs::write(
            projects.join("p.yaml"),
            "name: p\n\
repo: /tmp/p\n\
default_branch: main\n\
orchestrator:\n\
\x20 runner: claude\n\
agent_runners:\n\
\x20 claude:\n\
\x20\x20\x20 command: claude\n\
\x20\x20\x20 flags: []\n\
machines:\n\
\x20 - name: local\n\
\x20\x20\x20 kind: local\n\
\x20\x20\x20 work_dir: /tmp/p\n\
workspaces: []\n",
        )
        .unwrap();
        p
    }

    /// Register a `github`-backed project `name` under `home` so a board read
    /// resolves a remote backend whose board the daemon owns (read from
    /// `board-index.json`, never `gh`).
    fn register_github_project(home: &std::path::Path, name: &str) {
        let projects = home.join("projects");
        std::fs::create_dir_all(&projects).unwrap();
        std::fs::write(
            projects.join(format!("{name}.yaml")),
            format!(
                "name: {name}\n\
repo: /tmp/{name}\n\
default_branch: main\n\
orchestrator:\n\
\x20 runner: claude\n\
agent_runners:\n\
\x20 claude:\n\
\x20\x20\x20 command: claude\n\
\x20\x20\x20 flags: []\n\
machines:\n\
\x20 - name: local\n\
\x20\x20\x20 kind: local\n\
\x20\x20\x20 work_dir: /tmp/{name}\n\
workspaces: []\n\
issue_tracker:\n\
\x20 backend: github\n\
\x20 github:\n\
\x20\x20\x20 repo: owner/repo\n"
            ),
        )
        .unwrap();
    }

    fn ifile(id: &str, column: &str) -> shelbi_state::IssueFile {
        let task: shelbi_core::Issue = yaml_serde::from_str(&format!(
            "id: {id}\ntitle: {id}\ncolumn: {column}\npriority: 0\n\
             created_at: 2026-01-01T00:00:00Z\nupdated_at: 2026-01-01T00:00:00Z\n"
        ))
        .unwrap();
        shelbi_state::IssueFile {
            task,
            body: String::new(),
            tracker_assignees: Vec::new(),
            home: shelbi_state::IssueHome::Local,
        }
    }

    #[test]
    fn category_counts_reads_the_daemon_index_for_a_remote_project() {
        // `shelbi status` on a `github` project counts the board from the
        // daemon-owned index (§5), not a `gh` sweep: with a seeded index and no
        // `gh` reachable, the counts still resolve — the open index carries the
        // non-terminal columns, so `done` here reflects only what's in the open
        // board (the full done history is an explicit `issue list --status done`).
        let _guard = TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        register_github_project(&home, "g");

        let mut idx = shelbi_state::BoardIndex::fresh(vec![
            ifile("a", "backlog"),
            ifile("b", "todo"),
            ifile("c", "in-progress"),
            ifile("d", "review"),
        ]);
        idx.repo = Some(shelbi_state::github_board_repo("owner/repo"));
        shelbi_state::write_board_index("g", &idx).unwrap();

        let counts = category_counts("g").unwrap();
        assert_eq!(counts.backlog, 1);
        assert_eq!(counts.ready, 1);
        assert_eq!(counts.active, 1);
        assert_eq!(counts.handoff, 1);

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn github_section_renders_for_a_remote_project_with_live_numbers() {
        // A github project with a seeded index + a couple of logged requests: the
        // section reports the read path, index age, and per-budget numbers.
        let _guard = TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        register_github_project(&home, "g");
        // Short-circuit token resolution at the env step so the budget snapshot
        // never shells out to `gh auth token`; the section then falls back to the
        // index's own remaining/reset, which is what the assertions check.
        let prev_gh = std::env::var("GH_TOKEN").ok();
        std::env::set_var("GH_TOKEN", "test-token");

        let mut idx = shelbi_state::BoardIndex::fresh(vec![ifile("a", "review")]);
        idx.remaining = Some(4_989);
        idx.reset = Some(1_800_000_000);
        idx.repo = Some(shelbi_state::github_board_repo("owner/repo"));
        shelbi_state::write_board_index("g", &idx).unwrap();
        // A logged GraphQL request so the "requests in the last hour" count is live.
        shelbi_state::gh_requests::record_request(
            shelbi_state::gh_budget::Budget::Graphql,
            "board-refresh",
            shelbi_state::gh_requests::Outcome::Ok,
        );

        let section = github_section("g").expect("remote project has a GitHub section");
        assert!(section.contains("read path: graphql"), "{section}");
        assert!(section.contains("board index:"), "{section}");
        assert!(section.contains("graphql budget: 4989 remaining"), "{section}");
        assert!(
            section.contains("1 request in the last hour"),
            "the logged request is counted: {section}"
        );

        match prev_gh {
            Some(v) => std::env::set_var("GH_TOKEN", v),
            None => std::env::remove_var("GH_TOKEN"),
        }
        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn github_section_reports_not_modified_reads_apart_from_spend_and_failures() {
        // A 304 REST read renders on its own `(N not-modified)` suffix and is
        // never folded into the `(N failed)` suffix or the spent count.
        let _guard = TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        register_github_project(&home, "g");
        let prev_gh = std::env::var("GH_TOKEN").ok();
        std::env::set_var("GH_TOKEN", "test-token");

        let mut idx = shelbi_state::BoardIndex::fresh(vec![ifile("a", "review")]);
        idx.repo = Some(shelbi_state::github_board_repo("owner/repo"));
        shelbi_state::write_board_index("g", &idx).unwrap();
        // One spent 200, two 304s, one failed connection attempt — all REST.
        shelbi_state::gh_requests::record_request(
            shelbi_state::gh_budget::Budget::Rest,
            "issue-fetch",
            shelbi_state::gh_requests::Outcome::Ok,
        );
        for _ in 0..2 {
            shelbi_state::gh_requests::record_request(
                shelbi_state::gh_budget::Budget::Rest,
                "issue-fetch",
                shelbi_state::gh_requests::Outcome::NotModified,
            );
        }
        shelbi_state::gh_requests::record_request(
            shelbi_state::gh_budget::Budget::Rest,
            "issue-fetch",
            shelbi_state::gh_requests::Outcome::Err("conn"),
        );

        let section = github_section("g").expect("remote project has a GitHub section");
        let rest_line = section
            .lines()
            .find(|l| l.starts_with("rest budget:"))
            .expect("a rest budget line");
        assert!(rest_line.contains("1 request in the last hour"), "only the 200 spends: {rest_line}");
        assert!(rest_line.contains("(1 failed)"), "only the conn attempt is failed: {rest_line}");
        assert!(rest_line.contains("(2 not-modified)"), "the 304s render on their own: {rest_line}");

        match prev_gh {
            Some(v) => std::env::set_var("GH_TOKEN", v),
            None => std::env::remove_var("GH_TOKEN"),
        }
        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn github_section_is_absent_for_a_local_project() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let home = fresh_home(); // registers a `file_system`-backed project `p`
        std::env::set_var("SHELBI_HOME", &home);
        assert!(
            github_section("p").is_none(),
            "a local backend has no API budget section"
        );
        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn github_section_shows_the_last_refresh_error_when_no_index_published() {
        // The daemon never published an index (its `gh auth token` probe failed),
        // so the board is cold. The GitHub section must say so and name the last
        // error the daemon recorded, rather than a bare "(no index published)".
        let _guard = TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        register_github_project(&home, "g");
        let prev_gh = std::env::var("GH_TOKEN").ok();
        std::env::set_var("GH_TOKEN", "test-token");

        // No board index written; only the recorded refresh error.
        shelbi_state::record_board_refresh_error("g", "no auth token found for project `g`")
            .unwrap();

        let section = github_section("g").expect("remote project has a GitHub section");
        assert!(
            section.contains("board index: never published"),
            "cold board reads as never published: {section}"
        );
        assert!(
            section.contains("last error: no auth token found for project `g`"),
            "the recorded error is surfaced: {section}"
        );

        match prev_gh {
            Some(v) => std::env::set_var("GH_TOKEN", v),
            None => std::env::remove_var("GH_TOKEN"),
        }
        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    /// Register a `linear`-backed project `name` (team ENG, project Shelbi).
    fn register_linear_project(home: &std::path::Path, name: &str) {
        let projects = home.join("projects");
        std::fs::create_dir_all(projects.join(name)).unwrap();
        std::fs::write(
            projects.join(format!("{name}.yaml")),
            format!(
                "name: {name}\nrepo: /tmp/{name}\ndefault_branch: main\n\
orchestrator:\n  runner: claude\nagent_runners:\n  claude:\n    command: claude\n    flags: []\n\
machines:\n  - name: local\n    kind: local\n    work_dir: /tmp/{name}\nworkspaces: []\n\
issue_tracker:\n  backend: linear\n  linear:\n    team: ENG\n    project: Shelbi\n"
            ),
        )
        .unwrap();
    }

    #[test]
    fn a_linear_project_gets_a_linear_section_instead_of_the_github_one() {
        use shelbi_state::linear_client::{fixture, FakeLinear, FakeReply, LinearClient, LinearResponse};
        let _guard = TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        register_linear_project(&home, "lin");
        let fake = FakeLinear::new();
        fake.on_reply(
            "Viewer",
            FakeReply::Response(
                LinearResponse::ok(fixture("Viewer").unwrap())
                    .with_header("X-RateLimit-Requests-Limit", "1500")
                    .with_header("X-RateLimit-Requests-Remaining", "1450")
                    .with_header("X-RateLimit-Complexity-Limit", "250000")
                    .with_header("X-RateLimit-Complexity-Remaining", "200000"),
            ),
        );
        let _fake = fake.install();
        // One real (fake) request: it records the budget and logs a line.
        LinearClient::for_project(Some("lin")).unwrap().caller("daemon").viewer().unwrap();
        let conn = shelbi_core::LinearConnection {
            project: Some("Shelbi".into()),
            ..shelbi_core::LinearConnection::for_team("ENG")
        };
        let mut idx = shelbi_state::BoardIndex::fresh(vec![ifile("eng-1", "todo")]);
        idx.repo = Some(shelbi_state::board_index::linear_board_repo(&conn));
        idx.viewer_login = Some("ada".into());
        shelbi_state::write_board_index("lin", &idx).unwrap();

        assert!(github_section("lin").is_none(), "no GitHub block for a Linear board");
        let section = linear_section("lin").expect("a Linear project has a Linear section");
        for want in [
            "account: ada\n",
            "api key: from the macOS keychain\n",
            "filters: team ENG · project Shelbi\n",
            "board index: 0s old (warm)\n",
            "last refresh: ",
            "requests budget: 1450 of 1500 remaining\n",
            "complexity budget: 200000 of 250000 remaining\n",
            "request rate: 1 request in the last hour",
        ] {
            assert!(section.contains(want), "missing {want:?} in:\n{section}");
        }
        assert!(!section.contains("graphql"), "{section}");
        let line = tracker_summary_line("lin").unwrap();
        // The tighter bucket (complexity at 80% vs requests at 96%), named.
        assert!(line.ends_with(" · linear 200000 complexity left"), "{line}");
        // A GitHub project still has no Linear section.
        register_github_project(&home, "g");
        assert!(linear_section("g").is_none());

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn orchestrator_integration_line_defaults_to_conventional_without_a_codex_thread() {
        // No persisted Codex thread => the orchestrator isn't the native
        // bridge, so it reports the ordinary verified-submission tier.
        let line = orchestrator_integration_line(None);
        assert_eq!(line, "orchestrator  integration=conventional");
    }

    #[test]
    fn orchestrator_integration_line_reports_structured_active_bridge() {
        let health = shelbi_orchestrator::wake::CodexIntegrationHealth {
            native_active: true,
            inactive_reason: None,
            system_skill_injection: Some("codex-native-skill-root".into()),
            pending_batches: 0,
            oldest_pending_timestamp: None,
        };
        assert_eq!(
            orchestrator_integration_line(Some(&health)),
            "orchestrator  integration=structured system_skill=codex-native-skill-root"
        );
    }

    #[test]
    fn orchestrator_integration_line_flags_degraded_reason_and_pending_queue() {
        let health = shelbi_orchestrator::wake::CodexIntegrationHealth {
            native_active: false,
            inactive_reason: Some("protocol-incompatible".into()),
            system_skill_injection: Some("developer-instructions-fallback".into()),
            pending_batches: 2,
            oldest_pending_timestamp: Some("2026-07-15T09:00:00+00:00".into()),
        };
        assert_eq!(
            orchestrator_integration_line(Some(&health)),
            "orchestrator  integration=degraded \
             system_skill=developer-instructions-fallback reason=protocol-incompatible \
             pending_batches=2 oldest=2026-07-15T09:00:00+00:00"
        );
    }

    #[test]
    fn orchestrator_integration_line_flags_reasonless_legacy_disengagement() {
        // A `native_active: false` thread file written before reason tracking
        // still surfaces as degraded rather than an unexplained mode.
        let health = shelbi_orchestrator::wake::CodexIntegrationHealth {
            native_active: false,
            inactive_reason: None,
            system_skill_injection: None,
            pending_batches: 0,
            oldest_pending_timestamp: None,
        };
        assert_eq!(
            orchestrator_integration_line(Some(&health)),
            "orchestrator  integration=degraded reason=unknown"
        );
    }

    #[test]
    fn list_succeeds_against_default_statuses() {
        let _g = TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        // No statuses.yaml on disk — loader falls back to the built-in
        // default and `list` should still print without erroring.
        list("p").unwrap();
        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn list_prints_in_canonical_declared_order() {
        // Sanity-check that the printed order matches the on-disk
        // declared order — the column-ordering contract everything
        // downstream relies on.
        let _g = TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        let custom = ProjectStatuses {
            managed_by: None,
            statuses: vec![
                shelbi_core::ProjectStatus {
                    id: "z-last".into(),
                    name: "Z Last".into(),
                    category: shelbi_core::StatusCategory::Archived,
                    external_id: None,
                },
                shelbi_core::ProjectStatus {
                    id: "a-first".into(),
                    name: "A First".into(),
                    category: shelbi_core::StatusCategory::Ready,
                    external_id: None,
                },
            ],
        };
        shelbi_state::save_project_statuses("p", &custom).unwrap();
        // List drives off the loader, which preserves on-disk order.
        let loaded = shelbi_state::load_project_statuses("p").unwrap();
        assert_eq!(loaded.statuses[0].id, "z-last");
        assert_eq!(loaded.statuses[1].id, "a-first");
        // Sanity: the helper exists and the round-trip preserves order.
        let _ = default_project_statuses();
        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn category_counts_bucket_default_columns() {
        let _g = TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        for (col, id) in [
            (Column::backlog(), "b1"),
            (Column::backlog(), "b2"),
            (Column::todo(), "t1"),
            (Column::in_progress(), "i1"),
            (Column::review(), "r1"),
            (Column::done(), "d1"),
            (Column::done(), "d2"),
            (Column::done(), "d3"),
        ] {
            shelbi_state::save_task("p", &make_task(id, col), "").unwrap();
        }

        let counts = category_counts("p").unwrap();
        assert_eq!(counts.backlog, 2);
        assert_eq!(counts.ready, 1);
        assert_eq!(counts.active, 1);
        assert_eq!(counts.handoff, 1);
        assert_eq!(counts.done, 3);

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn workflow_opens_pr_detects_pr_backed_flows() {
        // The `task` flow opens a PR on `in-progress -> review`; the `subtask`
        // flow merges without one; the bare `default` declares no transitions.
        assert!(workflow_opens_pr(&shelbi_core::task_workflow()));
        assert!(!workflow_opens_pr(&shelbi_core::subtask_workflow()));
        assert!(!workflow_opens_pr(&shelbi_core::default_workflow()));
    }

    #[test]
    fn review_tasks_missing_pr_flags_a_review_card_without_a_pr() {
        // Criterion 4: a review card whose PR-backed workflow has no open PR is
        // visible in `shelbi status`. Provision a real hub repo (scaffolds the
        // PR-opening `task` workflow), put a task in the review column, and stub
        // `gh pr list` to report no PR — the task must be flagged.
        let _g = TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        let repo = crate::commands::test_support::provision_hub_repo_for_project(&home, "p");
        // On GitHub: only a GitHub project's cards can be missing a PR.
        let added = std::process::Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(["remote", "add", "origin", "git@github.com:owner/repo.git"])
            .status()
            .unwrap();
        assert!(added.success());

        let mut task = make_task("r1", Column::review());
        task.branch = Some("shelbi/r1".into());
        shelbi_state::save_task("p", &task, "").unwrap();

        // A `gh` stub that reports no open PR (empty stdout, exit 0), so
        // `detect_open_pr` returns `Ok(None)` deterministically whether or not a
        // real `gh` is installed. `run_in_dir` sources `~/.profile`, so
        // prepending the stub dir there (HOME pinned) shadows `gh`; real `git`
        // still resolves from the system PATH.
        let bin = home.join("stub-bin");
        std::fs::create_dir_all(&bin).unwrap();
        shelbi_state::test_support::write_executable(bin.join("gh"), "#!/bin/sh\nexit 0\n");
        std::fs::write(
            home.join(".profile"),
            format!("export PATH=\"{}:$PATH\"\n", bin.display()),
        )
        .unwrap();
        let prev_home = std::env::var_os("HOME");
        let prev_shell = std::env::var_os("SHELL");
        std::env::set_var("HOME", &home);
        std::env::set_var("SHELL", "/bin/sh");

        let missing = review_tasks_missing_pr("p");

        match prev_home {
            Some(v) => std::env::set_var("HOME", v),
            None => std::env::remove_var("HOME"),
        }
        match prev_shell {
            Some(v) => std::env::set_var("SHELL", v),
            None => std::env::remove_var("SHELL"),
        }

        assert!(
            missing.iter().any(|id| id == "r1"),
            "a review card with no PR must be flagged; got {missing:?}"
        );

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn review_tasks_missing_pr_skips_a_project_that_is_not_on_github() {
        // The hub repo has no remote, so the project reviews and merges
        // locally: no card is missing a PR, and `gh` is never asked.
        let _g = TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        let _repo = crate::commands::test_support::provision_hub_repo_for_project(&home, "p");
        let mut task = make_task("r1", Column::review());
        task.branch = Some("shelbi/r1".into());
        shelbi_state::save_task("p", &task, "").unwrap();

        assert!(review_tasks_missing_pr("p").is_empty());

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn consume_handoff_writes_then_deletes() {
        let _g = TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        let _work_dir = crate::commands::test_support::provision_hub_repo_for_project(&home, "p");
        let handoff = shelbi_state::orchestrator_handoff_path("p").unwrap();
        assert_eq!(handoff, home.join("projects/p/handoff.md"), "the one handoff file");
        std::fs::write(&handoff, "note body\nmore lines\n").unwrap();

        // Presence check is true before the read.
        assert!(handoff_present("p").unwrap());
        consume_handoff("p").unwrap();
        // File is gone after a successful consume — one-shot semantics.
        assert!(!handoff.exists());
        assert!(!handoff_present("p").unwrap());

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn consume_handoff_reads_a_pre_upgrade_handoff_md_in_capitals() {
        let _g = TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        let _work_dir = crate::commands::test_support::provision_hub_repo_for_project(&home, "p");
        let legacy = home.join("projects/p/HANDOFF.md");
        std::fs::write(&legacy, "old name\n").unwrap();

        consume_handoff("p").unwrap();
        let names: Vec<String> = std::fs::read_dir(home.join("projects/p"))
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert!(
            !names.iter().any(|n| n.eq_ignore_ascii_case("handoff.md")),
            "consumed and deleted: {names:?}"
        );

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn consume_handoff_is_noop_when_absent() {
        let _g = TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        let _work_dir = crate::commands::test_support::provision_hub_repo_for_project(&home, "p");
        // No file staged — read exits with Ok and prints the "(no
        // handoff.md to consume)" line.
        consume_handoff("p").unwrap();
        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn snapshot_full_alone_is_idempotent_even_when_handoff_exists() {
        // The `--full` flag is meant to be safe to re-run: a handoff.md
        // that exists on disk must stay put after `--full` returns.
        // Consumption only happens under `--handoff`.
        let _g = TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        let _work_dir = crate::commands::test_support::provision_hub_repo_for_project(&home, "p");
        let handoff = shelbi_state::orchestrator_handoff_path("p").unwrap();
        std::fs::write(&handoff, "stay put\n").unwrap();

        snapshot("p", true, false).unwrap();
        assert!(handoff.exists(), "--full alone must not delete handoff.md");
        // A second `--full` still leaves it in place — this is the
        // acceptance-criterion "safe to re-run" test.
        snapshot("p", true, false).unwrap();
        assert!(
            handoff.exists(),
            "second --full still must not delete handoff.md"
        );

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn snapshot_full_and_handoff_compose_without_side_effects_when_absent() {
        // `--full --handoff` on a project with no handoff.md should print
        // both sections in one call and NOT error just because the note
        // isn't there — that's the orchestrator's every-bootstrap shape.
        let _g = TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        let _work_dir = crate::commands::test_support::provision_hub_repo_for_project(&home, "p");
        snapshot("p", true, true).unwrap();
        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn zen_snapshot_flags_recent_crash_recovery_event() {
        let _g = TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        let _work_dir = crate::commands::test_support::provision_hub_repo_for_project(&home, "p");

        // A crash-recovery line for *another* project must NOT flip the
        // flag on `p` — the events log is hub-global, so `project=<name>`
        // filtering has to be exact.
        shelbi_state::append_project_event("other", "zen=off", "crash-recovery").unwrap();
        assert!(!zen_snapshot("p").unwrap().crash_recovery_event);

        // Same line but for `p` DOES flip it — the needle scan honors
        // the project name in the token.
        shelbi_state::append_project_event("p", "zen=off", "crash-recovery").unwrap();
        assert!(zen_snapshot("p").unwrap().crash_recovery_event);

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn stale_crash_recovery_event_is_not_flagged() {
        let _g = TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        let path = shelbi_state::events_log_path().unwrap();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();

        // A crash-recovery line dated well outside the wall-clock window.
        // The old line-count heuristic would flag this forever; the
        // timestamp check must not (F20).
        let old = (Utc::now() - Duration::days(3)).to_rfc3339();
        std::fs::write(
            &path,
            format!("{old} project=p zen=off reason=crash-recovery\n"),
        )
        .unwrap();
        assert!(!has_recent_crash_event("p").unwrap());

        // A fresh line for the same project IS flagged.
        let fresh = Utc::now().to_rfc3339();
        std::fs::write(
            &path,
            format!("{fresh} project=p zen=off reason=crash-recovery\n"),
        )
        .unwrap();
        assert!(has_recent_crash_event("p").unwrap());

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn crash_scan_reads_only_the_tail_not_the_whole_log() {
        let _g = TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        let path = shelbi_state::events_log_path().unwrap();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();

        // A recent crash line at the very START of the log, followed by
        // more than CRASH_EVENT_TAIL_BYTES of unrelated churn. Because the
        // scan seeks to the tail, the leading crash line is never read —
        // proving `status` no longer slurps the whole file (F9).
        let recent = Utc::now().to_rfc3339();
        let mut log = format!("{recent} project=p zen=off reason=crash-recovery\n");
        let filler_line = format!("{recent} workspace=alpha status=idle\n");
        while (log.len() as u64) < CRASH_EVENT_TAIL_BYTES + 8192 {
            log.push_str(&filler_line);
        }
        std::fs::write(&path, &log).unwrap();
        assert!(
            !has_recent_crash_event("p").unwrap(),
            "a crash line beyond the tail window must not be seen",
        );

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    fn make_task(id: &str, column: Column) -> shelbi_core::Issue {
        let now = Utc::now();
        shelbi_core::Issue {
            id: id.to_string(),
            title: id.to_string(),
            column,
            priority: 0,
            assigned_to: None,
            workflow: None,
            branch: None,
            pr: None,
            depends_on: Vec::new(),
            prefers_machine: None,
            zen: None,
            launch: None,
            created_at: now,
            updated_at: now,
            params: std::collections::BTreeMap::new(),
        }
    }
}
