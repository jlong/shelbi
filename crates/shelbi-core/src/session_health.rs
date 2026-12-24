//! Detect that a long-lived process (the hub daemon) isn't in the macOS login
//! session at the screen.
//!
//! There are three ways to be outside it, and they need different words and
//! different fixes:
//!
//! * **Lost.** The user logged out and back in, or the window server restarted
//!   after a crash or update, and a daemon started in the *old* session kept
//!   running as an orphan. Every process it spawns inherits a dead per-user
//!   bootstrap context: DNS stops resolving ("No DNS configuration available"),
//!   user lookups fail ("No user exists for uid 501"), and the launchd
//!   `ssh-agent` has moved to a new socket.
//! * **Started outside.** The daemon was started over SSH, so it runs in
//!   launchd's `Background` session. That one is live, DNS and user lookups
//!   work, but the login keychain and the login session's `ssh-agent` are out of
//!   reach. Nobody logged out.
//! * **Nobody at the screen.** Either of the above, on a Mac this user isn't
//!   logged in to at the screen: there is no login session to move to yet.
//!
//! ## Signals, and why this combination
//!
//! The **decisive** signal is `launchctl managername`: in a live GUI login
//! session it prints `Aqua`, over SSH `Background`, and an orphaned process's
//! query fails (its bootstrap domain is gone). This is a cheap, *local* query:
//! it never depends on the network, so a brief network outage can't flip it.
//! That is exactly the property we need: the acceptance bar is "no false
//! positives on a healthy session (don't treat a brief network outage as session
//! loss)."
//!
//! DNS resolution and the `SSH_AUTH_SOCK` path are only **corroborating**: we
//! record them in the reason string so an operator sees *why* we concluded the
//! session was lost, but neither can trip the verdict on its own.
//!
//! On top of that, [`SessionHealthTracker`] requires the decisive signal to
//! read "lost" on [`DEFAULT_LOST_THRESHOLD`] *consecutive* checks before it
//! declares the session lost, so a one-off probe hiccup is ridden out. A daemon
//! that was never in the login session and is told so by launchd needs no such
//! wait ([`SessionHealthTracker::observe_certain`]).
//!
//! The probe itself is a seam ([`SessionProbe`]): production uses
//! [`RealSessionProbe`] (macOS); the daemon's monitor and the unit tests inject
//! their own readings. On non-macOS platforms the real probe always reports a
//! healthy, in-session reading, so the whole feature is a no-op there.

use crate::login_session::{self, SessionManager};

/// One reading of the process's session context.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionReading {
    /// The session launchd says we are in. The **decisive** signal: anything but
    /// `Aqua` means the process isn't in the login session at the screen.
    /// Always `Aqua` on non-macOS platforms (the feature is a no-op there).
    pub manager: SessionManager,
    /// This user is logged in at the screen, so there is a login session to be
    /// in. Says what can be done, never whether anything is wrong.
    pub user_at_screen: bool,
    /// A system-resolver name lookup succeeded. **Corroborating only** — a
    /// transient network outage flips this without any session loss, so it
    /// never decides the verdict on its own.
    pub dns_ok: bool,
    /// The `SSH_AUTH_SOCK` the process inherited still exists on disk.
    /// **Corroborating only**; `true` when the process never had one to lose.
    pub ssh_auth_sock_ok: bool,
}

impl SessionReading {
    /// A healthy, in-session reading — the value non-macOS builds always report
    /// and a convenient base for tests.
    pub fn healthy() -> Self {
        Self {
            manager: SessionManager::Aqua,
            user_at_screen: true,
            dns_ok: true,
            ssh_auth_sock_ok: true,
        }
    }
}

/// The health verdict for a single probe reading.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TickVerdict {
    /// The process is in a live GUI login session.
    Healthy,
    /// The decisive signal says we are no longer in a live GUI session. The
    /// reason records the corroborating detail (DNS / SSH) for disclosure.
    Lost { reason: String },
}

/// Classify a single reading. Only the decisive signal (`manager`) can make the
/// verdict `Lost`; the rest only enriches the reason string.
pub fn classify(reading: &SessionReading) -> TickVerdict {
    let mut parts = vec!["launchctl-managername-not-aqua".to_string()];
    match &reading.manager {
        SessionManager::Aqua => return TickVerdict::Healthy,
        SessionManager::Other(name) => parts.push(format!("manager-{}", name.to_lowercase())),
        SessionManager::Unreadable => {}
    }
    if !reading.user_at_screen {
        parts.push("nobody-at-the-screen".to_string());
    }
    if !reading.dns_ok {
        parts.push("dns-unresolved".to_string());
    }
    if !reading.ssh_auth_sock_ok {
        parts.push("ssh-auth-sock-missing".to_string());
    }
    TickVerdict::Lost {
        reason: parts.join(","),
    }
}

/// Set to keep Shelbi out of the business of login sessions altogether: no
/// monitor, and a daemon starts wherever its launcher is.
pub const DISABLE_ENV: &str = "SHELBI_DISABLE_SESSION_HEALTH";
/// `warn` (only warn, never move a daemon by itself) vs the default `reexec`.
pub const RECOVERY_MODE_ENV: &str = "SHELBI_SESSION_RECOVERY";

/// Whether the user asked for the warning only ([`RECOVERY_MODE_ENV`]).
pub fn warn_only() -> bool {
    matches!(
        std::env::var(RECOVERY_MODE_ENV).ok().as_deref(),
        Some("warn" | "warn-only" | "off")
    )
}

/// Default number of consecutive `Lost` readings before the session is declared
/// lost. Three readings on the monitor's cadence rides out any one-off probe
/// hiccup while still reacting within a few minutes.
pub const DEFAULT_LOST_THRESHOLD: u32 = 3;

/// A transition the monitor should act on, from [`SessionHealthTracker::observe`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HealthTransition {
    /// Nothing to do this tick (steady state, or still debouncing).
    None,
    /// The session has just been declared lost (crossed the threshold).
    BecameLost { reason: String },
    /// A previously-lost session is healthy again.
    Recovered,
}

/// Debounce + edge-detect the per-tick verdicts into [`HealthTransition`]s.
///
/// A `Lost` verdict only becomes a `BecameLost` transition after
/// `threshold` consecutive `Lost` readings, and only once (further losses are
/// `None` until a recovery resets it). A `Healthy` reading resets the counter
/// and, if we had declared loss, yields `Recovered`.
///
/// A tracker [seeded](Self::seed_declared_lost) from a predecessor's marker runs
/// the same debounce once more: `BecameLost` then means "this daemon confirmed
/// what the predecessor reported".
#[derive(Debug, Clone)]
pub struct SessionHealthTracker {
    threshold: u32,
    consecutive_lost: u32,
    declared_lost: bool,
    /// Declared by a predecessor and not yet confirmed by this tracker's own
    /// readings.
    awaiting_confirmation: bool,
}

impl SessionHealthTracker {
    /// A tracker that declares loss after `threshold` consecutive `Lost`
    /// readings (clamped to at least 1).
    pub fn new(threshold: u32) -> Self {
        Self {
            threshold: threshold.max(1),
            consecutive_lost: 0,
            declared_lost: false,
            awaiting_confirmation: false,
        }
    }

    /// Seed the tracker as already having declared loss. The daemon's monitor
    /// calls this at startup when a session-lost marker is already on disk, so
    /// the first *healthy* reading yields [`HealthTransition::Recovered`]
    /// (clearing the marker), and `threshold` consecutive lost readings yield one
    /// [`HealthTransition::BecameLost`], which lets the monitor act on the
    /// marker's recovery state (a re-exec that didn't take escalates to gave-up).
    pub fn seed_declared_lost(&mut self) {
        self.declared_lost = true;
        self.awaiting_confirmation = true;
        self.consecutive_lost = 0;
    }

    /// Whether loss is currently declared (past the threshold, not yet
    /// recovered).
    pub fn is_declared_lost(&self) -> bool {
        self.declared_lost
    }

    /// [`Self::observe`] for a `Lost` verdict that can't be a hiccup, so there is
    /// nothing to debounce: launchd named the session this process is in, and it
    /// was never in the one at the screen.
    pub fn observe_certain(&mut self, verdict: TickVerdict) -> HealthTransition {
        self.consecutive_lost = self.consecutive_lost.max(self.threshold - 1);
        self.observe(verdict)
    }

    /// Whether loss is declared and this tracker's own readings agree, rather
    /// than only a predecessor's marker.
    pub fn is_confirmed_lost(&self) -> bool {
        self.declared_lost && !self.awaiting_confirmation
    }

    /// Fold one verdict into the tracker and report any transition to act on.
    pub fn observe(&mut self, verdict: TickVerdict) -> HealthTransition {
        match verdict {
            TickVerdict::Healthy => {
                self.consecutive_lost = 0;
                self.awaiting_confirmation = false;
                if self.declared_lost {
                    self.declared_lost = false;
                    HealthTransition::Recovered
                } else {
                    HealthTransition::None
                }
            }
            TickVerdict::Lost { reason } => {
                self.consecutive_lost = self.consecutive_lost.saturating_add(1);
                let unannounced = !self.declared_lost || self.awaiting_confirmation;
                if unannounced && self.consecutive_lost >= self.threshold {
                    self.declared_lost = true;
                    self.awaiting_confirmation = false;
                    HealthTransition::BecameLost { reason }
                } else {
                    HealthTransition::None
                }
            }
        }
    }
}

/// The probe seam: produce a live [`SessionReading`]. Production uses
/// [`RealSessionProbe`]; tests inject their own.
pub trait SessionProbe {
    fn read(&self) -> SessionReading;
}

/// The real session probe.
///
/// On macOS it asks launchd which session this is and, outside the login
/// session, whether anyone is at the screen, whether a hostname resolves, and
/// whether the inherited `SSH_AUTH_SOCK` still exists. On
/// every other platform it reports a healthy, in-session reading so the feature
/// is a no-op.
pub struct RealSessionProbe {
    /// A hostname whose resolution stands in for "the system resolver works".
    /// Corroborating only.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    dns_host: String,
    /// The `SSH_AUTH_SOCK` path the process holds, if any.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    ssh_auth_sock: Option<std::path::PathBuf>,
}

impl RealSessionProbe {
    /// Build a probe. `dns_host` is the hostname to resolve for the
    /// corroborating DNS signal; `ssh_auth_sock` is the agent socket path the
    /// process inherited (typically `$SSH_AUTH_SOCK`), or `None` if it had none.
    pub fn new(dns_host: impl Into<String>, ssh_auth_sock: Option<std::path::PathBuf>) -> Self {
        Self {
            dns_host: dns_host.into(),
            ssh_auth_sock,
        }
    }
}

impl SessionProbe for RealSessionProbe {
    #[cfg(target_os = "macos")]
    fn read(&self) -> SessionReading {
        match login_session::session_manager() {
            // Nothing to explain, so nothing else to look up.
            SessionManager::Aqua => SessionReading::healthy(),
            manager => SessionReading {
                manager,
                user_at_screen: login_session::user_at_screen(),
                dns_ok: resolver_resolves(&self.dns_host),
                ssh_auth_sock_ok: ssh_auth_sock_ok(self.ssh_auth_sock.as_deref()),
            },
        }
    }

    #[cfg(not(target_os = "macos"))]
    fn read(&self) -> SessionReading {
        // Not a macOS GUI session concern on other platforms: always healthy.
        SessionReading {
            manager: login_session::session_manager(),
            ..SessionReading::healthy()
        }
    }
}

/// Whether the system resolver can resolve `host`. Corroborating only. A
/// config-level failure ("No DNS configuration available") returns promptly;
/// a genuinely-offline-but-healthy machine may block for the resolver's own
/// timeout, but since this never decides the verdict that is harmless.
#[cfg(target_os = "macos")]
fn resolver_resolves(host: &str) -> bool {
    use std::net::ToSocketAddrs;
    // Port 0 is irrelevant — we only need name resolution to run.
    (host, 0u16)
        .to_socket_addrs()
        .map(|mut addrs| addrs.next().is_some())
        .unwrap_or(false)
}

/// Whether the inherited `SSH_AUTH_SOCK` still exists. `None` (no socket to
/// lose) counts as fine.
#[cfg(target_os = "macos")]
fn ssh_auth_sock_ok(sock: Option<&std::path::Path>) -> bool {
    match sock {
        Some(p) => p.exists(),
        None => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classify_healthy_when_manager_is_aqua_even_if_dns_down() {
        // A brief network outage flips dns_ok but must NOT be read as a session
        // loss while we are still in the GUI (Aqua) session.
        let reading = SessionReading {
            manager: SessionManager::Aqua,
            user_at_screen: true,
            dns_ok: false,
            ssh_auth_sock_ok: false,
        };
        assert_eq!(classify(&reading), TickVerdict::Healthy);
    }

    #[test]
    fn classify_lost_names_the_corroborating_detail() {
        let reading = SessionReading {
            manager: SessionManager::Unreadable,
            user_at_screen: true,
            dns_ok: false,
            ssh_auth_sock_ok: false,
        };
        match classify(&reading) {
            TickVerdict::Lost { reason } => {
                assert!(reason.contains("launchctl-managername-not-aqua"), "{reason}");
                assert!(reason.contains("dns-unresolved"), "{reason}");
                assert!(reason.contains("ssh-auth-sock-missing"), "{reason}");
            }
            other => panic!("expected Lost, got {other:?}"),
        }
    }

    #[test]
    fn classify_lost_decisive_signal_alone_is_enough() {
        // managername failed but DNS/SSH are fine: still Lost (decisive signal),
        // and the reason carries only the decisive token.
        let reading = SessionReading {
            manager: SessionManager::Unreadable,
            user_at_screen: true,
            dns_ok: true,
            ssh_auth_sock_ok: true,
        };
        assert_eq!(
            classify(&reading),
            TickVerdict::Lost {
                reason: "launchctl-managername-not-aqua".to_string()
            }
        );
    }

    #[test]
    fn classify_says_which_session_and_that_nobody_is_at_the_screen() {
        let mut reading = SessionReading {
            manager: SessionManager::Other("Background".into()),
            ..SessionReading::healthy()
        };
        let reason = |r: &SessionReading| match classify(r) {
            TickVerdict::Lost { reason } => reason,
            TickVerdict::Healthy => panic!("outside the login session"),
        };
        assert_eq!(reason(&reading), "launchctl-managername-not-aqua,manager-background");
        reading.user_at_screen = false;
        assert!(reason(&reading).ends_with(",nobody-at-the-screen"));
    }

    #[test]
    fn a_certain_reading_is_declared_at_once_and_only_once() {
        let lost = || TickVerdict::Lost { reason: "x".into() };
        let mut t = SessionHealthTracker::new(3);
        assert_eq!(t.observe_certain(lost()), HealthTransition::BecameLost { reason: "x".into() });
        assert!(t.is_confirmed_lost());
        assert_eq!(t.observe_certain(lost()), HealthTransition::None);
    }

    #[test]
    fn a_predecessors_marker_is_not_a_confirmation() {
        let mut t = SessionHealthTracker::new(1);
        t.seed_declared_lost();
        assert!(t.is_declared_lost() && !t.is_confirmed_lost());
        t.observe(TickVerdict::Lost { reason: "x".into() });
        assert!(t.is_confirmed_lost());
    }

    #[test]
    fn tracker_debounces_a_transient_blip_below_threshold() {
        let mut t = SessionHealthTracker::new(3);
        let lost = || TickVerdict::Lost {
            reason: "x".into(),
        };
        // Two losses then a recovery: never crosses the threshold, so no
        // BecameLost and no spurious Recovered.
        assert_eq!(t.observe(lost()), HealthTransition::None);
        assert_eq!(t.observe(lost()), HealthTransition::None);
        assert_eq!(t.observe(TickVerdict::Healthy), HealthTransition::None);
        assert!(!t.is_declared_lost());
    }

    #[test]
    fn tracker_declares_lost_after_threshold_then_recovers_once() {
        let mut t = SessionHealthTracker::new(3);
        let lost = || TickVerdict::Lost {
            reason: "launchctl-managername-not-aqua".into(),
        };
        assert_eq!(t.observe(lost()), HealthTransition::None);
        assert_eq!(t.observe(lost()), HealthTransition::None);
        assert_eq!(
            t.observe(lost()),
            HealthTransition::BecameLost {
                reason: "launchctl-managername-not-aqua".into()
            }
        );
        // Further losses while already declared are silent.
        assert_eq!(t.observe(lost()), HealthTransition::None);
        assert!(t.is_declared_lost());
        // Recovery fires exactly once.
        assert_eq!(t.observe(TickVerdict::Healthy), HealthTransition::Recovered);
        assert_eq!(t.observe(TickVerdict::Healthy), HealthTransition::None);
        assert!(!t.is_declared_lost());
    }

    #[test]
    fn seed_declared_lost_recovers_on_first_healthy_reading() {
        // The daemon-startup case: a marker already on disk seeds the tracker so
        // a healthy first reading clears it.
        let mut t = SessionHealthTracker::new(3);
        t.seed_declared_lost();
        assert!(t.is_declared_lost());
        assert_eq!(
            t.observe(TickVerdict::Lost { reason: "x".into() }),
            HealthTransition::None,
            "one lost reading is below the debounce"
        );
        assert_eq!(t.observe(TickVerdict::Healthy), HealthTransition::Recovered);
    }

    #[test]
    fn seed_declared_lost_confirms_once_after_a_full_debounce() {
        // The re-exec'd successor that is still lost: its own debounced readings
        // must surface, once, so the monitor can escalate the marker.
        let lost = || TickVerdict::Lost { reason: "x".into() };
        let mut t = SessionHealthTracker::new(2);
        t.seed_declared_lost();
        assert_eq!(t.observe(lost()), HealthTransition::None);
        assert_eq!(
            t.observe(lost()),
            HealthTransition::BecameLost { reason: "x".into() }
        );
        assert_eq!(t.observe(lost()), HealthTransition::None, "only once");
        assert!(t.is_declared_lost());
        assert_eq!(t.observe(TickVerdict::Healthy), HealthTransition::Recovered);
    }

    #[test]
    fn non_macos_real_probe_always_reports_healthy() {
        // On non-macOS platforms the real probe is a no-op; on macOS this hits
        // the live `launchctl`, so only assert the invariant off-macOS.
        #[cfg(not(target_os = "macos"))]
        {
            let probe = RealSessionProbe::new("example.invalid", None);
            assert_eq!(classify(&probe.read()), TickVerdict::Healthy);
        }
    }
}
