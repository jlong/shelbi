//! Whether a client can trust the live state on its workspace rows.
//!
//! A workspace's badge (Working, Idle, ...) is what the hub daemon last
//! recorded. While the daemon is unreachable nothing updates it, so the rows
//! would claim a state the client doesn't know (`sidebar-unreachable-not-idle`:
//! every row read Idle while the daemon kept dying). Both clients follow the
//! project's change subscription through a [`LinkWatch`]:
//!
//! - the subscription down for [`UNREACHABLE_GRACE`] shows
//!   [`DaemonLink::Polling`]: the rows draw
//!   [`WorkspaceBadge::Unknown`](crate::view::WorkspaceBadge::Unknown)
//!   ([`SidebarModel::with_statuses_unknown`](crate::view::SidebarModel::with_statuses_unknown)),
//!   and opening one says why it can't ([`unreachable_open_note`]). A shorter
//!   blip (a daemon restart) changes nothing on screen;
//! - the subscription back keeps [`DaemonLink::Polling`] until a read begun
//!   after the reconnect lands ([`LinkWatch::read_landed`]), so the rows go
//!   from unknown straight to their live state, never through the stale one.

use std::time::{Duration, Instant};

use crate::refresh::ReadCount;

/// Whether the daemon is pushing changes or the client is polling for them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DaemonLink {
    /// The change subscription is open: updates arrive as they happen.
    Live,
    /// The daemon is unreachable: the client polls, and reconnects on its own.
    /// The workspaces' live state is unknown.
    Polling,
}

/// How long the subscription must stay down before the client says so: a
/// daemon restart drops it for about half a second (the subscriber's
/// reconnect pause), which mustn't flicker every row.
pub const UNREACHABLE_GRACE: Duration = Duration::from_secs(1);

/// The footer's line while the link is [`DaemonLink::Polling`].
pub const UNREACHABLE_NOTE: &str = "Daemon unreachable · polling";

/// What a workspace row says, on hover, while its live state is unknown.
pub const UNKNOWN_STATUS_TIP: &str = "The daemon is unreachable, so its live status is unknown";

/// The right label an unknown workspace row draws in place of its state.
pub const UNKNOWN_MARK: &str = "—";

/// Why opening workspace `workspace` did nothing while the daemon is
/// unreachable: the toast both clients show.
pub fn unreachable_open_note(workspace: &str) -> String {
    format!("Can't open {workspace}: the daemon is unreachable")
}

/// What a [`LinkWatch`] observation asks of its client.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkStep {
    /// Nothing the client shows changed.
    Same,
    /// Show this link from now on.
    Show(DaemonLink),
    /// The subscription is back after an outage the client showed: request
    /// a read now. The link stays [`DaemonLink::Polling`] until that read
    /// lands ([`LinkWatch::read_landed`]).
    Reconnected,
}

/// Follows a project's change subscription and decides which
/// [`DaemonLink`] its client shows. Toolkit-free: the desktop's feed thread
/// and the TUI's loop each hold one and feed it the subscription's state and
/// their refresher's [`ReadCount`].
#[derive(Debug, Clone)]
pub struct LinkWatch {
    grace: Duration,
    shown: Option<DaemonLink>,
    /// When the subscription was last seen going down, while it stays down.
    down_since: Option<Instant>,
    /// Reconnected while [`DaemonLink::Polling`] showed: the reads begun by
    /// then. The first result past it was read with the daemon back.
    awaiting: Option<u64>,
}

impl Default for LinkWatch {
    fn default() -> Self {
        LinkWatch::new(UNREACHABLE_GRACE)
    }
}

impl LinkWatch {
    pub fn new(grace: Duration) -> Self {
        LinkWatch {
            grace,
            shown: None,
            down_since: None,
            awaiting: None,
        }
    }

    /// The link the client shows: `None` until the subscription first
    /// connects or the grace runs out without it.
    pub fn shown(&self) -> Option<DaemonLink> {
        self.shown
    }

    /// Whether workspace rows must draw their live state as unknown.
    pub fn statuses_unknown(&self) -> bool {
        self.shown == Some(DaemonLink::Polling)
    }

    /// The subscription is `connected` (or not) at `now`; `reads` is the
    /// client's refresher's. Call it on every tick.
    pub fn observe(&mut self, connected: bool, now: Instant, reads: &ReadCount) -> LinkStep {
        if connected {
            self.down_since = None;
            match self.shown {
                None => {
                    self.shown = Some(DaemonLink::Live);
                    LinkStep::Show(DaemonLink::Live)
                }
                Some(DaemonLink::Live) => LinkStep::Same,
                Some(DaemonLink::Polling) if self.awaiting.is_some() => LinkStep::Same,
                Some(DaemonLink::Polling) => {
                    self.awaiting = Some(reads.started());
                    LinkStep::Reconnected
                }
            }
        } else {
            // Down again before the fresh read landed: keep waiting for the
            // next reconnect.
            self.awaiting = None;
            let since = *self.down_since.get_or_insert(now);
            if self.shown != Some(DaemonLink::Polling) && now.saturating_duration_since(since) >= self.grace {
                self.shown = Some(DaemonLink::Polling);
                LinkStep::Show(DaemonLink::Polling)
            } else {
                LinkStep::Same
            }
        }
    }

    /// The client took a read from its refresher. Once one begun after the
    /// reconnect is in, the link shows [`DaemonLink::Live`] again: show the
    /// read first, then the link, and the rows never draw the stale state.
    pub fn read_landed(&mut self, reads: &ReadCount) -> LinkStep {
        match self.awaiting {
            Some(mark) if reads.taken() > mark => {
                self.awaiting = None;
                self.shown = Some(DaemonLink::Live);
                LinkStep::Show(DaemonLink::Live)
            }
            _ => LinkStep::Same,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: Duration = Duration::from_millis(1);

    fn watch() -> (LinkWatch, ReadCount, Instant) {
        (LinkWatch::default(), ReadCount::default(), Instant::now())
    }

    /// Down long enough to show Polling.
    fn outage(w: &mut LinkWatch, reads: &ReadCount, t0: Instant) -> Instant {
        assert_eq!(w.observe(false, t0, reads), LinkStep::Same);
        let t = t0 + UNREACHABLE_GRACE;
        assert_eq!(w.observe(false, t, reads), LinkStep::Show(DaemonLink::Polling));
        assert!(w.statuses_unknown());
        t
    }

    #[test]
    fn first_connect_shows_live_at_once() {
        let (mut w, reads, t0) = watch();
        assert_eq!(w.shown(), None);
        assert_eq!(w.observe(true, t0, &reads), LinkStep::Show(DaemonLink::Live));
        assert_eq!(w.observe(true, t0 + MS, &reads), LinkStep::Same);
        assert!(!w.statuses_unknown());
    }

    #[test]
    fn a_blip_under_the_grace_changes_nothing() {
        let (mut w, reads, t0) = watch();
        w.observe(true, t0, &reads);
        assert_eq!(w.observe(false, t0 + MS, &reads), LinkStep::Same);
        assert_eq!(w.observe(false, t0 + 900 * MS, &reads), LinkStep::Same);
        assert_eq!(w.observe(true, t0 + 950 * MS, &reads), LinkStep::Same);
        assert_eq!(w.shown(), Some(DaemonLink::Live));
        // The grace restarts with the next outage.
        assert_eq!(w.observe(false, t0 + 1500 * MS, &reads), LinkStep::Same);
        assert_eq!(w.observe(false, t0 + 2400 * MS, &reads), LinkStep::Same);
        assert!(!w.statuses_unknown());
    }

    #[test]
    fn down_past_the_grace_shows_polling_once() {
        let (mut w, reads, t0) = watch();
        w.observe(true, t0, &reads);
        let t = outage(&mut w, &reads, t0);
        assert_eq!(w.observe(false, t + 5 * UNREACHABLE_GRACE, &reads), LinkStep::Same);
    }

    #[test]
    fn a_cold_start_without_a_daemon_shows_polling_after_the_grace() {
        let (mut w, reads, t0) = watch();
        assert_eq!(w.observe(false, t0, &reads), LinkStep::Same);
        assert_eq!(w.shown(), None, "nothing claimed while the subscriber may still be connecting");
        assert_eq!(w.observe(false, t0 + UNREACHABLE_GRACE, &reads), LinkStep::Show(DaemonLink::Polling));
    }

    #[test]
    fn reconnect_waits_for_a_read_begun_after_it() {
        let (mut w, reads, t0) = watch();
        w.observe(true, t0, &reads);
        let t = outage(&mut w, &reads, t0);
        // A read is in flight from the outage when the daemon comes back.
        reads.begin();
        assert_eq!(w.observe(true, t + MS, &reads), LinkStep::Reconnected);
        assert_eq!(w.observe(true, t + 2 * MS, &reads), LinkStep::Same, "asks for one read");
        assert!(w.statuses_unknown(), "still unknown until fresh data is in");
        // The client requests; the in-flight (stale) read lands first.
        reads.take(Some(()));
        assert_eq!(w.read_landed(&reads), LinkStep::Same);
        assert!(w.statuses_unknown(), "a read from the outage doesn't count");
        // Then the read begun after the reconnect.
        reads.begin();
        reads.take(Some(()));
        assert_eq!(w.read_landed(&reads), LinkStep::Show(DaemonLink::Live));
        assert!(!w.statuses_unknown());
        assert_eq!(w.read_landed(&reads), LinkStep::Same);
    }

    #[test]
    fn dropping_again_before_the_fresh_read_keeps_polling() {
        let (mut w, reads, t0) = watch();
        w.observe(true, t0, &reads);
        let t = outage(&mut w, &reads, t0);
        assert_eq!(w.observe(true, t + MS, &reads), LinkStep::Reconnected);
        assert_eq!(w.observe(false, t + 2 * MS, &reads), LinkStep::Same);
        reads.begin();
        reads.take(Some(()));
        assert_eq!(w.read_landed(&reads), LinkStep::Same, "the read raced a second outage");
        assert!(w.statuses_unknown());
        // Back for good.
        assert_eq!(w.observe(true, t + 3 * MS, &reads), LinkStep::Reconnected);
        reads.begin();
        reads.take(Some(()));
        assert_eq!(w.read_landed(&reads), LinkStep::Show(DaemonLink::Live));
    }

    #[test]
    fn the_open_note_names_the_workspace() {
        assert_eq!(unreachable_open_note("alpha"), "Can't open alpha: the daemon is unreachable");
    }
}
