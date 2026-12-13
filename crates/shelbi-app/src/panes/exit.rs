//! What a session pane does when its program ends (`Plans/split-panes.md`
//! open question 13, catalog rows 1, 2, 3 and 8), shared by both clients.
//!
//! - **While shown**: a clean exit (status 0, no signal) closes a Shell or
//!   Editor pane, unless it came within [`QUICK_EXIT`] of the start. Any
//!   failure, and any exit that quick, keeps the pane with its ended card. A
//!   Runner or Agent pane keeps its card on every exit, so the user sees how
//!   the conversation ended.
//! - **Found ended on restore** (the tab was hidden, or Shelbi was closed):
//!   only a Shell's clean exit closes it quietly. An editor or anything else
//!   that ended while nobody watched keeps its card, so a pane never
//!   disappears without anyone having seen it go.

use std::time::Duration;

use shelbi_proto::Exited;

use super::LaunchKind;
use crate::session::PaneEnded;

/// A program that exits this soon after starting keeps its pane, whatever
/// its status, so a bad flag or a missing login shows its error instead of a
/// pane that blinks away (plan 4.5, open question 13).
pub const QUICK_EXIT: Duration = Duration::from_secs(2);

/// The exit rule, with the quick-exit window a test can shorten.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExitRule {
    /// An exit within this long of the start keeps the pane.
    pub quick: Duration,
}

impl Default for ExitRule {
    fn default() -> Self {
        Self { quick: QUICK_EXIT }
    }
}

impl ExitRule {
    /// Whether a shown pane running `kind` closes now that its program ended
    /// with `exited` (`None`: the session went away without one), having run
    /// for `ran_for`. `false` means it keeps its ended card.
    pub fn closes(&self, kind: &LaunchKind, exited: Option<&Exited>, ran_for: Duration) -> bool {
        let clean = exited.is_some_and(|e| e.code == Some(0) && e.signal.is_none());
        clean && matches!(kind, LaunchKind::Shell | LaunchKind::Editor) && ran_for >= self.quick
    }
}

/// Whether a pane running `kind`, whose session a restore found `ended`,
/// closes quietly instead of showing its card: only a Shell that exited by
/// itself with status 0 (row 8).
pub fn closes_when_found_ended(kind: &LaunchKind, ended: &PaneEnded) -> bool {
    *kind == LaunchKind::Shell && ended.exited_cleanly()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::panes::RunnerKey;
    use shelbi_client::ExitRecord;
    use shelbi_core::RunnerKind;

    fn exited(code: Option<i32>, signal: Option<i32>) -> Exited {
        Exited { code, signal, reason: None }
    }

    fn found(code: Option<i32>, signal: Option<i32>, kill_reason: Option<&str>) -> PaneEnded {
        PaneEnded {
            exit: Some(ExitRecord {
                code,
                signal,
                exited_at: "2026-12-12T00:00:00Z".into(),
                reason: None,
                sender_pid: None,
                sender: None,
            }),
            kill_reason: kill_reason.map(str::to_string),
            found: true,
            ..PaneEnded::default()
        }
    }

    const LONG: Duration = Duration::from_secs(60);

    #[test]
    fn a_shell_pane_that_exits_cleanly_closes() {
        let rule = ExitRule::default();
        let clean = exited(Some(0), None);
        assert!(rule.closes(&LaunchKind::Shell, Some(&clean), LONG), "`exit` closes a shell pane");
        assert!(rule.closes(&LaunchKind::Editor, Some(&clean), LONG), ":q closes an editor pane");

        // Within the quick-exit window the pane stays, so an error shows.
        assert!(!rule.closes(&LaunchKind::Shell, Some(&clean), Duration::from_millis(1500)));
        assert!(rule.closes(&LaunchKind::Shell, Some(&clean), QUICK_EXIT), "exactly 2s is no longer quick");
        let instant = ExitRule { quick: Duration::ZERO };
        assert!(instant.closes(&LaunchKind::Shell, Some(&clean), Duration::ZERO), "a test can shorten the window");
    }

    #[test]
    fn a_failed_or_killed_pane_keeps_its_card() {
        let rule = ExitRule::default();
        for how in [exited(Some(1), None), exited(None, Some(9)), exited(Some(0), Some(15))] {
            assert!(!rule.closes(&LaunchKind::Shell, Some(&how), LONG), "{how:?}");
            assert!(!rule.closes(&LaunchKind::Editor, Some(&how), LONG), "{how:?}");
        }
        assert!(!rule.closes(&LaunchKind::Shell, None, LONG), "a session that went away keeps the card");
    }

    #[test]
    fn a_runner_or_agent_keeps_its_card_on_every_exit() {
        let rule = ExitRule::default();
        let clean = exited(Some(0), None);
        let runner = LaunchKind::Runner(RunnerKey::Cli(RunnerKind::Claude));
        let agent = LaunchKind::Agent("developer".into());
        assert!(!rule.closes(&runner, Some(&clean), LONG));
        assert!(!rule.closes(&agent, Some(&clean), LONG));
    }

    #[test]
    fn only_a_shell_found_ended_cleanly_closes_on_restore() {
        let clean = found(Some(0), None, None);
        assert!(closes_when_found_ended(&LaunchKind::Shell, &clean));
        assert!(!closes_when_found_ended(&LaunchKind::Editor, &clean), "an editor that ended unseen keeps its card");
        let quit = found(None, Some(1), Some("quit"));
        assert!(!closes_when_found_ended(&LaunchKind::Shell, &quit), "Quit Project's SIGHUP keeps the card");
        let failed = found(Some(2), None, None);
        assert!(!closes_when_found_ended(&LaunchKind::Shell, &failed));
        let unknown = PaneEnded { found: true, ..PaneEnded::default() };
        assert!(!closes_when_found_ended(&LaunchKind::Shell, &unknown), "no exit record: killed before writing one");
    }
}
