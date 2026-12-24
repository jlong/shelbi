//! Whether a live agent session is out of usage: its provider has stopped it
//! at a usage limit, so it can't answer anything, a handoff request included
//! ([`crate::switch`]).
//!
//! Each runner is read from what it really shows or reports, never from a
//! mention of limits somewhere in a pane:
//!
//! - **Claude Code**: its limit menu, or the notice under its input box
//!   ([`crate::ready::detect_usage_limit`]).
//! - **Codex**: the error it prints as the last thing above its composer
//!   ([`detect_codex_limit`]). The orchestrator's TUI is attached to its
//!   native thread and shows the same error.
//! - **OpenCode**: a worker's `runner-state` report through Shelbi's plugin.
//!   Its orchestrator reports no state.
//!
//! The other runners give no signal Shelbi has seen, so their sessions read as
//! "can't tell" (`None`), and a switch offers to go on without the handoff
//! instead.

use chrono::{DateTime, NaiveDateTime, NaiveTime, Utc};
use shelbi_core::{Host, RunnerKind};
use shelbi_state::{RunnerState, RunnerStateReport};

use crate::session_backend::{backend, SessionBackend, SessionTarget};

/// A session stopped at a usage limit.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SessionLimit {
    /// The limit's own word (`weekly`), when the runner names it.
    pub limit: Option<String>,
    /// When it resets, as the runner wrote it (`11pm (America/New_York)`,
    /// `1:41 PM`).
    pub resets: Option<String>,
}

/// Whether the session at `target`, launched on `runner`, is out of usage, read
/// off its live screen. `since` is when it last changed state, when known.
/// `None` when it isn't, or when there's no telling.
pub fn on_screen(
    runner: RunnerKind,
    host: &Host,
    target: &SessionTarget,
    since: Option<DateTime<Utc>>,
) -> Option<SessionLimit> {
    if !matches!(runner, RunnerKind::Claude | RunnerKind::Codex) {
        return None;
    }
    let screen = backend().snapshot(host, target).ok()?;
    in_screen(runner, &screen, since, Utc::now())
}

fn in_screen(
    runner: RunnerKind,
    screen: &str,
    since: Option<DateTime<Utc>>,
    now: DateTime<Utc>,
) -> Option<SessionLimit> {
    match runner {
        RunnerKind::Claude => crate::ready::detect_usage_limit(screen)
            .map(|stall| SessionLimit { limit: stall.limit, resets: stall.reset }),
        RunnerKind::Codex => {
            let found = detect_codex_limit(screen)?;
            let local = |at: DateTime<Utc>| at.with_timezone(&chrono::Local).naive_local();
            let lifted = found
                .resets
                .as_deref()
                .is_some_and(|resets| codex_limit_lifted(resets, since.map(local), local(now)));
            (!lifted).then_some(found)
        }
        _ => None,
    }
}

/// OpenCode's own report that a limit stopped it. A rate limit or an
/// overloaded provider, and anything it has scheduled a retry for, passes by
/// itself, so it isn't out of usage.
pub fn in_report(report: &RunnerStateReport, task: &str) -> Option<SessionLimit> {
    if report.state != RunnerState::Paused || report.until.is_some() || !report.is_for_task(Some(task)) {
        return None;
    }
    let reason = report.reason.as_deref()?.strip_prefix("provider.")?;
    let exhausted = reason != "rate-limit" && (reason.contains("limit") || reason.contains("quota"));
    exhausted.then(SessionLimit::default)
}

/// How Codex's out-of-usage errors begin: the plan's limit, a workspace's
/// credits, a workspace's spend cap.
const CODEX_LIMITS: [&str; 3] =
    ["you've hit your usage limit", "your workspace is out of credits", "you hit your spend cap"];

/// How far up from the bottom of the screen Codex's composer can start: its
/// footer rows, and a few lines of draft.
const CODEX_COMPOSER_TAIL: usize = 12;

/// Codex stopped at a usage limit: its error (`■ You’ve hit your usage limit.
/// …`) is the last thing in the transcript, directly above the composer.
///
/// `■` in the first column is how Codex draws its own errors. A reply, a
/// command's output, a diff and a user's message are all drawn behind another
/// marker or indented, so the same words there never match, and neither does
/// an error the session has since moved on from.
pub fn detect_codex_limit(screen: &str) -> Option<SessionLimit> {
    let lower = screen.to_ascii_lowercase();
    if lower.contains("esc to interrupt") || lower.contains("ctrl+c to stop") {
        return None;
    }
    let lines: Vec<&str> = screen.trim_end().lines().map(str::trim_end).collect();
    let tail = lines.len().saturating_sub(CODEX_COMPOSER_TAIL);
    let composer = tail + lines[tail..].iter().rposition(|line| line.starts_with('›'))?;
    let end = lines[..composer].iter().rposition(|line| !line.is_empty())?;
    let start = lines[..end].iter().rposition(|line| line.is_empty()).map_or(0, |blank| blank + 1);
    let message = lines[start].strip_prefix("■ ")?;
    // The terminal wraps the message, so read its rows as one line.
    let message = std::iter::once(message)
        .chain(lines[start + 1..=end].iter().copied())
        .map(str::trim)
        .collect::<Vec<_>>()
        .join(" ")
        .replace('’', "'");
    let lower = message.to_ascii_lowercase();
    if !CODEX_LIMITS.iter().any(|lead| lower.starts_with(lead)) {
        return None;
    }
    const RESETS: &str = "try again at ";
    let resets = lower
        .rfind(RESETS)
        .map(|at| message[at + RESETS.len()..].trim().trim_end_matches('.').to_string())
        .filter(|resets| !resets.is_empty());
    Some(SessionLimit { limit: None, resets })
}

/// Whether the time in a Codex error has passed, so the session may well
/// answer again: the error stays on screen until the next turn. All times are
/// this machine's own.
///
/// Codex gives only the time (`1:41 PM`) for a reset on the day it printed the
/// error, and the date as well (`Dec 22nd, 2026 12:48 AM`) for a later one.
/// `since`, about when the error was printed, places a bare time on its day;
/// without it that day is taken to be today. A time that doesn't parse hasn't
/// passed.
fn codex_limit_lifted(resets: &str, since: Option<NaiveDateTime>, now: NaiveDateTime) -> bool {
    if let Ok(time) = NaiveTime::parse_from_str(resets, "%I:%M %p") {
        return now >= since.unwrap_or(now).date().and_time(time);
    }
    let Some((month_day, rest)) = resets.split_once(',') else {
        return false;
    };
    let month_day = month_day.trim_end_matches(|c: char| c.is_ascii_alphabetic());
    NaiveDateTime::parse_from_str(&format!("{month_day},{rest}"), "%b %d, %Y %I:%M %p").is_ok_and(|at| now >= at)
}

#[cfg(test)]
#[path = "session_limit_tests.rs"]
mod tests;
