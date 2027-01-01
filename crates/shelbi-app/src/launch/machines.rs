//! The machines a desktop window can be on: this Mac and the remote hosts
//! Shelbi connects to (the machine switcher, `Plans/desktop-machine-switcher.md`).
//!
//! Toolkit-free and pure: the app-wide registry (`desktop/src/machine_registry.rs`)
//! drives a [`MachineLife`] per remote machine with what its connects and
//! its watch see, and draws what it says. Time comes in as arguments (or a
//! [`Clock`]), never from the system inside a decision, so every rule here is
//! tested with an injected clock.
//!
//! # The states and the dot
//!
//! | [`MachineStatus`] | [`Dot`] | When |
//! |---|---|---|
//! | This Mac | green, always ([`LOCAL_DOT`]) | |
//! | `Recent` | hollow | not held: picking it connects |
//! | `Connecting` | yellow | the first connect of a hold is in flight |
//! | `Connected` | green | the link is up and native |
//! | `Reconnecting` | yellow | it was up, the link dropped, retrying, under [`RECONNECT_GRACE`] |
//! | `Error(_)` | red | see [`MachineError`] |
//!
//! # A failure, by [`RemoteError`] ([`MachineError::from_remote`])
//!
//! | `RemoteError` | `MachineError` | Needs the user? |
//! |---|---|---|
//! | `InvalidHost` | `Failed` | no |
//! | `Unreachable` | `Unreachable { retrying }` | no |
//! | `AuthFailed { asked: true }` | `SignIn { asked: true }` | yes: nothing asks again until Sign In |
//! | `AuthFailed { asked: false }` | `SignIn { asked: false }` | no |
//! | `HostKey` | `HostKey` | yes: Shelbi never accepts a key |
//! | `NoShelbi` | `NoShelbi` | yes |
//! | `VersionMismatch` | `NotNative` | yes |
//! | `DaemonStopped` | `DaemonStopped` | yes: started only on Start Shelbi |
//! | `NoLongerNative` | `Changed` | yes: Reopen decides again |
//! | `Failed` | `Failed` | no |
//!
//! What a failure does depends on whether the machine was up in this hold
//! ([`MachineLife::failed`]):
//!
//! - **A first connect** (never up since the hold began) turns red at once
//!   with whatever failed, `Unreachable { retrying: false }` for an
//!   unreachable host, and nothing retries on its own.
//! - **A machine that was up**: one that needs the user turns red at once and
//!   waits for its button. Any other is the link coming and going: yellow
//!   (`Reconnecting`) for up to [`RECONNECT_GRACE`] from when the link
//!   dropped, then red while it keeps retrying (an unreachable host reads
//!   `Unreachable { retrying: true }`, "Still trying"), backing off from
//!   [`RETRY_FIRST`] to [`RETRY_MAX`].
//!
//! A wake from sleep ([`WakeWatch`]) probes every held link at once and gives
//! a dropped one a fresh grace ([`MachineLife::woke`]), so a laptop opened on
//! a new network is yellow, not red, while the link comes back.
//!
//! # Tailscale ([`MachineLife::tailnet_says`])
//!
//! When Tailscale says the machine is offline, an unreachable one is
//! [`MachineError::Offline`] instead, at once: waiting out the grace would
//! only put off what is known. It isn't retried every few seconds either
//! ([`MachineLife::retry_delay`]): the moment Tailscale stops saying so it is
//! tried again, a machine that was up with a fresh grace and back-off, and a
//! first connect once. A link that is up stays green whatever Tailscale says,
//! and any failure other than unreachable means the machine answered. Without
//! Tailscale nothing here differs.

use std::time::{Duration, Instant, SystemTime};

use chrono::{DateTime, Utc};
use shelbi_state::tailnet::ssh::ApprovalLink;
use shelbi_state::tailnet::Offline;

use super::remote::RemoteError;
use super::ssh::WindowDecision;
use crate::remote_window::bare_host;

/// How long a held machine whose link dropped stays yellow before it reads
/// red (while still retrying): a short Wi-Fi drop or a wake never flashes red.
pub const RECONNECT_GRACE: Duration = Duration::from_secs(60);

/// The first retry after a dropped link, and the watch's cadence.
pub const RETRY_FIRST: Duration = Duration::from_secs(3);

/// The longest a dropped link waits between retries.
pub const RETRY_MAX: Duration = Duration::from_secs(30);

/// How often an offline machine is tried anyway when no daemon runs to do it
/// (the daemon tries one this often), in case Tailscale is wrong.
pub const RETRY_OFFLINE: Duration = Duration::from_secs(300);

/// How far the wall clock must run ahead of (or behind) the monotonic one
/// between two watch ticks to count as a wake from sleep (or a clock change).
pub const CLOCK_JUMP: Duration = Duration::from_secs(10);

/// This Mac's dot: always green. Local daemon trouble has its own screens.
pub const LOCAL_DOT: Dot = Dot::Green;

/// A machine a window can be on.
///
/// A host is keyed by the ssh destination exactly as the link is
/// ([`super::HostLink::shared`]): two aliases for one box, or `devbox` and
/// `jlong@devbox`, are two machines with two links.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum MachineId {
    /// This Mac (this computer, on Linux).
    Local,
    /// A remote host, as the user gave it: an SSH alias or `user@hostname`.
    Host(String),
}

impl MachineId {
    /// The machine a saved `Option<String>` names: `None` is this Mac.
    pub fn from_host(host: Option<&str>) -> MachineId {
        match host {
            None => MachineId::Local,
            Some(host) => MachineId::Host(host.to_string()),
        }
    }

    /// The host, or `None` for this Mac (how a window saves its machine).
    pub fn host(&self) -> Option<&str> {
        match self {
            MachineId::Local => None,
            MachineId::Host(host) => Some(host),
        }
    }

    pub fn is_local(&self) -> bool {
        matches!(self, MachineId::Local)
    }
}

/// The status dot beside a machine's name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Dot {
    /// Connected, and This Mac always: a `icon_green` disc.
    Green,
    /// Connecting, or reconnecting within the grace: an `icon_yellow` disc.
    Yellow,
    /// An error: an `icon_red` disc.
    Red,
    /// A recent machine that isn't connected: a gray ring (menu and New tab
    /// only; the switcher button never shows it).
    Hollow,
}

/// Where a remote machine is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MachineStatus {
    /// Not held: a recent machine. Picking it connects.
    Recent,
    /// The first connect of a hold is in flight.
    Connecting,
    /// The link is up and the host opens natively.
    Connected,
    /// It was up, the link dropped and is retrying, within
    /// [`RECONNECT_GRACE`].
    Reconnecting,
    /// It failed; see [`MachineError`].
    Error(MachineError),
}

impl MachineStatus {
    pub fn dot(&self) -> Dot {
        match self {
            MachineStatus::Recent => Dot::Hollow,
            MachineStatus::Connecting | MachineStatus::Reconnecting => Dot::Yellow,
            MachineStatus::Connected => Dot::Green,
            MachineStatus::Error(_) => Dot::Red,
        }
    }

    /// The status in a few words, for an accessibility label ("devbox,
    /// reconnecting").
    pub fn spoken(&self) -> &'static str {
        match self {
            MachineStatus::Recent => "not connected",
            MachineStatus::Connecting => "connecting",
            MachineStatus::Connected => "connected",
            MachineStatus::Reconnecting => "reconnecting",
            MachineStatus::Error(MachineError::Offline(_)) => "offline",
            MachineStatus::Error(_) => "can't connect",
        }
    }

    /// Since when Tailscale says it's offline, while that is what is wrong.
    pub fn offline(&self) -> Option<Offline> {
        match self {
            MachineStatus::Error(MachineError::Offline(offline)) => Some(*offline),
            _ => None,
        }
    }

    /// [`spoken`](Self::spoken) with what is known about an offline machine:
    /// "offline, last seen 2h ago". `offline` is what Tailscale says about one
    /// that isn't held.
    pub fn spoken_at(&self, offline: Option<Offline>, now: DateTime<Utc>) -> String {
        match self.offline_or(offline) {
            Some(offline) => offline.short(now).replace(" · ", ", "),
            None => self.spoken().to_string(),
        }
    }

    /// The offline machine a list shows: one that is red for it, or one that
    /// isn't held and Tailscale says is `offline`. Any other status says more
    /// than that.
    pub fn offline_or(&self, offline: Option<Offline>) -> Option<Offline> {
        match self {
            MachineStatus::Recent => offline,
            status => status.offline(),
        }
    }

    /// Whether the machine is held (anything but [`MachineStatus::Recent`]).
    pub fn is_held(&self) -> bool {
        !matches!(self, MachineStatus::Recent)
    }

    pub fn error(&self) -> Option<&MachineError> {
        match self {
            MachineStatus::Error(error) => Some(error),
            _ => None,
        }
    }
}

/// Why a remote machine is red. The full [`RemoteError`] it came from (with
/// ssh's reason) is [`MachineLife::cause`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MachineError {
    /// The host can't be reached. `retrying`: it was up in this hold and the
    /// link has been down past the grace, and Shelbi is still trying (Try
    /// Now); otherwise the first connect failed (Try Again).
    Unreachable { retrying: bool },
    /// The host can't be reached, and Tailscale says it's offline.
    Offline(Offline),
    /// The host wouldn't let the user in. `asked`: ssh asked and the answer
    /// was refused or cancelled, so nothing asks again until Sign In.
    SignIn { asked: bool },
    /// Tailscale holds the sign-in until someone opens this link.
    NeedsApproval { link: ApprovalLink },
    /// SSH doesn't trust the host's key.
    HostKey,
    /// The host has no Shelbi.
    NoShelbi,
    /// The host's Shelbi doesn't open natively here (another version, or
    /// other protocols): the line saying so.
    NotNative { notice: String },
    /// The host's Shelbi changed while it was open natively: the line saying
    /// so. Reopen decides again.
    Changed { notice: String },
    /// Shelbi is installed there but its daemon isn't running.
    DaemonStopped,
    /// Anything else, worded already.
    Failed(String),
}

impl MachineError {
    /// The machine error a remote step's failure is. Every variant maps
    /// (no wildcard), so a new [`RemoteError`] must be placed here.
    /// `Unreachable` comes out as a first connect's (`retrying: false`);
    /// [`MachineLife::failed`] marks a retrying one.
    pub fn from_remote(error: &RemoteError) -> MachineError {
        match error {
            // Never reaches a connect (the host is validated first), but a
            // stored host could be anything.
            RemoteError::InvalidHost(message) => MachineError::Failed(message.clone()),
            RemoteError::Unreachable { .. } => MachineError::Unreachable { retrying: false },
            RemoteError::AuthFailed { asked, .. } => MachineError::SignIn { asked: *asked },
            RemoteError::NeedsApproval { link, .. } => MachineError::NeedsApproval { link: link.clone() },
            RemoteError::HostKey { .. } => MachineError::HostKey,
            RemoteError::NoShelbi { .. } => MachineError::NoShelbi,
            RemoteError::VersionMismatch { .. } => MachineError::NotNative {
                notice: error.to_string(),
            },
            RemoteError::DaemonStopped { .. } => MachineError::DaemonStopped,
            RemoteError::NoLongerNative { message, .. } => MachineError::Changed {
                notice: message.clone(),
            },
            RemoteError::Failed(message) => MachineError::Failed(message.clone()),
        }
    }

    /// The error a host's window decision is, when it isn't native: its
    /// listing reads fine but the host can't have the full window here.
    pub fn from_decision(decision: &WindowDecision, host: &str) -> Option<MachineError> {
        decision.notice(bare_host(host)).map(|notice| MachineError::NotNative { notice })
    }

    /// Whether only the user can clear it (its button: Sign In, Start
    /// Shelbi, Reopen, Try Again after fixing the host), so nothing retries
    /// on its own and a machine that was up turns red at once. The others
    /// are a link coming and going.
    pub fn needs_user(&self) -> bool {
        match self {
            MachineError::SignIn { asked } => *asked,
            MachineError::HostKey
            | MachineError::NoShelbi
            | MachineError::NotNative { .. }
            | MachineError::Changed { .. }
            | MachineError::DaemonStopped => true,
            // Approving it is all there is to do: the next try finds it open.
            MachineError::NeedsApproval { .. }
            | MachineError::Unreachable { .. }
            | MachineError::Offline(_)
            | MachineError::Failed(_) => false,
        }
    }

    /// This error as it reads once the grace is over and Shelbi is still
    /// retrying: an unreachable host says "Still trying".
    fn still_retrying(self) -> MachineError {
        match self {
            MachineError::Unreachable { .. } => MachineError::Unreachable { retrying: true },
            other => other,
        }
    }
}

/// One connect attempt's ticket ([`MachineLife::begin_connect`]). A result
/// carrying a ticket from before a [`MachineLife::release`] is stale and
/// changes nothing, so a connect that lands after a Disconnect never holds
/// the machine again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Attempt(u64);

/// One remote machine's connection state over time: the pure state machine
/// the registry drives. Every call takes `now` from the registry's
/// [`Clock`].
#[derive(Debug, Clone)]
pub struct MachineLife {
    status: MachineStatus,
    since: Instant,
    /// Reached [`MachineStatus::Connected`] since this hold began.
    was_up: bool,
    /// When the link was first seen down since it was last up.
    down_since: Option<Instant>,
    /// The transient error to show once the grace runs out.
    pending: Option<MachineError>,
    /// The failure behind the current error, with ssh's reason.
    cause: Option<RemoteError>,
    /// Failures since the link was last up (the retry back-off).
    failures: u32,
    /// What Tailscale says, while that is that the machine is offline.
    offline: Option<Offline>,
    /// The connect in flight, if any.
    in_flight: Option<Attempt>,
    /// Bumped by every release, so earlier attempts go stale.
    generation: u64,
    next_attempt: u64,
}

impl MachineLife {
    /// A machine not held: [`MachineStatus::Recent`].
    pub fn new(now: Instant) -> MachineLife {
        MachineLife {
            status: MachineStatus::Recent,
            since: now,
            was_up: false,
            down_since: None,
            pending: None,
            cause: None,
            failures: 0,
            offline: None,
            in_flight: None,
            generation: 0,
            next_attempt: 0,
        }
    }

    pub fn status(&self) -> &MachineStatus {
        &self.status
    }

    /// When the status last changed.
    pub fn since(&self) -> Instant {
        self.since
    }

    pub fn dot(&self) -> Dot {
        self.status.dot()
    }

    /// When the link was first seen down since it was last up (kept while
    /// it stays down, past the grace too): a machine screen's "lost its
    /// connection 2 minutes ago". `None` while up, or before it ever was.
    pub fn down_since(&self) -> Option<Instant> {
        self.down_since
    }

    /// Whether it reached Connected since this hold began. A machine that
    /// never did stops being held as soon as no window is on it.
    pub fn was_up(&self) -> bool {
        self.was_up
    }

    /// The failure behind the current error (ssh's reason, the sign-in
    /// line), while the status is an error.
    pub fn cause(&self) -> Option<&RemoteError> {
        self.cause.as_ref().filter(|_| matches!(self.status, MachineStatus::Error(_)))
    }

    /// Whether a connect is in flight (a second ask joins it).
    pub fn connecting(&self) -> bool {
        self.in_flight.is_some()
    }

    /// Start a connect (holding the machine) unless one is in flight:
    /// `None` then, and the asker joins that one (single flight). A recent
    /// machine turns [`MachineStatus::Connecting`]; any other keeps its
    /// status while the attempt runs (a red machine shows its error until the
    /// retry lands).
    pub fn begin_connect(&mut self, now: Instant) -> Option<Attempt> {
        if self.in_flight.is_some() {
            return None;
        }
        let attempt = Attempt((self.generation << 32) | self.next_attempt);
        self.next_attempt += 1;
        self.in_flight = Some(attempt);
        if self.status == MachineStatus::Recent {
            self.set(MachineStatus::Connecting, now);
        }
        Some(attempt)
    }

    /// The link is up and native. `false` (and nothing changes) for a stale
    /// attempt: the caller drops the link it got.
    pub fn connected(&mut self, attempt: Attempt, now: Instant) -> bool {
        if !self.take(attempt) {
            return false;
        }
        self.was_up = true;
        self.down_since = None;
        self.pending = None;
        self.cause = None;
        self.failures = 0;
        self.set(MachineStatus::Connected, now);
        true
    }

    /// The attempt failed with `error`. `false` (and nothing changes) for a
    /// stale attempt. See the module docs for what it turns into.
    pub fn failed(&mut self, attempt: Attempt, error: &RemoteError, now: Instant) -> bool {
        if !self.take(attempt) {
            return false;
        }
        self.fail(MachineError::from_remote(error), error.clone(), now);
        true
    }

    /// The listing read fine, but the host doesn't open natively here
    /// (`notice` says why): red with [`MachineError::NotNative`].
    pub fn not_native(&mut self, attempt: Attempt, notice: String, now: Instant) -> bool {
        if !self.take(attempt) {
            return false;
        }
        let error = MachineError::NotNative { notice: notice.clone() };
        self.fail(error, RemoteError::Failed(notice), now);
        true
    }

    /// The watch saw the link down without an attempt of its own (the relay
    /// went silent): a connected machine turns [`MachineStatus::Reconnecting`]
    /// and its grace starts, or [`MachineError::Offline`] when Tailscale
    /// already says so. Anything else is unchanged. Returns whether the status
    /// changed.
    pub fn lost(&mut self, now: Instant) -> bool {
        if self.status != MachineStatus::Connected {
            return false;
        }
        self.down_since = Some(now);
        self.set(MachineStatus::Reconnecting, now);
        self.show_offline(now);
        true
    }

    /// What Tailscale says about the machine now: since when it's offline, or
    /// `None` when it doesn't say that (it's online, it answered since, or
    /// there's no Tailscale). Returns whether to try the machine at once: it
    /// was [`MachineError::Offline`] and no longer is.
    ///
    /// While a connect is in flight a machine that came back stays as it is,
    /// so the next call gives it its try if that one fails.
    pub fn tailnet_says(&mut self, offline: Option<Offline>, now: Instant) -> bool {
        let was_offline = self.status.offline().is_some();
        if offline.is_none() && was_offline && self.in_flight.is_some() {
            return false;
        }
        self.offline = offline;
        if offline.is_some() {
            self.show_offline(now);
            return false;
        }
        if !was_offline {
            return false;
        }
        self.failures = 0;
        self.pending = None;
        if self.was_up {
            self.down_since = Some(now);
            self.set(MachineStatus::Reconnecting, now);
        } else {
            self.set(MachineStatus::Connecting, now);
        }
        true
    }

    /// Turn an unreachable machine [`MachineError::Offline`] if Tailscale says
    /// it is.
    fn show_offline(&mut self, now: Instant) {
        let Some(offline) = self.offline else { return };
        let unreachable = match &self.status {
            MachineStatus::Reconnecting => {
                matches!(self.pending, None | Some(MachineError::Unreachable { .. }))
            }
            MachineStatus::Error(MachineError::Unreachable { .. } | MachineError::Offline(_)) => true,
            MachineStatus::Error(_)
            | MachineStatus::Recent
            | MachineStatus::Connecting
            | MachineStatus::Connected => false,
        };
        if unreachable {
            self.pending = None;
            self.set(MachineStatus::Error(MachineError::Offline(offline)), now);
        }
    }

    /// Re-read the grace at `now`: a machine reconnecting past
    /// [`RECONNECT_GRACE`] turns red with the last failure (unreachable,
    /// still retrying, when there was none). Returns whether the status
    /// changed. The registry calls it at [`turns_red_at`](Self::turns_red_at).
    pub fn tick(&mut self, now: Instant) -> bool {
        if self.status != MachineStatus::Reconnecting || !self.grace_over(now) {
            return false;
        }
        let error = self
            .pending
            .take()
            .unwrap_or(MachineError::Unreachable { retrying: false })
            .still_retrying();
        self.set(MachineStatus::Error(error), now);
        true
    }

    /// When a reconnecting machine turns red if nothing changes before.
    pub fn turns_red_at(&self) -> Option<Instant> {
        match self.status {
            MachineStatus::Reconnecting => self.down_since.map(|down| down + RECONNECT_GRACE),
            _ => None,
        }
    }

    /// Whether the registry retries on its own: the machine was up in this
    /// hold, its link is down, and only time (not the user) can fix it.
    pub fn retries_on_its_own(&self) -> bool {
        self.was_up
            && match &self.status {
                MachineStatus::Reconnecting => true,
                MachineStatus::Error(error) => !error.needs_user(),
                MachineStatus::Recent | MachineStatus::Connecting | MachineStatus::Connected => false,
            }
    }

    /// How long to wait before the next retry: [`RETRY_FIRST`], doubling
    /// with each failure since the link was up, at most [`RETRY_MAX`]. A
    /// machine that is offline waits [`RETRY_OFFLINE`].
    pub fn retry_delay(&self) -> Duration {
        if self.status.offline().is_some() {
            return RETRY_OFFLINE;
        }
        let doublings = self.failures.saturating_sub(1).min(16);
        RETRY_FIRST.saturating_mul(1 << doublings).min(RETRY_MAX)
    }

    /// The machine woke from sleep (a [`WakeWatch`] jump, or the OS said so).
    /// Returns whether to probe its link now: a held machine that isn't
    /// already connecting and doesn't wait on the user. One that was
    /// retrying gets a fresh grace and back-off: the network after a wake is
    /// a new one, so it is yellow again while the probe runs.
    pub fn woke(&mut self, now: Instant) -> bool {
        if self.in_flight.is_some() {
            return false;
        }
        match &self.status {
            MachineStatus::Connected => true,
            // Tailscale was asked before the sleep, so it's worth a try, but
            // nothing says yet that it will work.
            MachineStatus::Error(MachineError::Offline(_)) => {
                self.failures = 0;
                self.was_up
            }
            MachineStatus::Reconnecting | MachineStatus::Error(_) if self.retries_on_its_own() => {
                self.down_since = Some(now);
                self.failures = 0;
                self.set(MachineStatus::Reconnecting, now);
                true
            }
            MachineStatus::Recent
            | MachineStatus::Connecting
            | MachineStatus::Reconnecting
            | MachineStatus::Error(_) => false,
        }
    }

    /// Let go of the machine (Disconnect, quit, or a first connect no window
    /// is on any more): back to [`MachineStatus::Recent`]. An attempt in
    /// flight goes stale. Returns whether the status changed.
    pub fn release(&mut self, now: Instant) -> bool {
        let was_held = self.status.is_held();
        *self = MachineLife {
            generation: self.generation + 1,
            since: if was_held { now } else { self.since },
            ..MachineLife::new(now)
        };
        was_held
    }

    fn take(&mut self, attempt: Attempt) -> bool {
        if self.in_flight != Some(attempt) {
            return false;
        }
        self.in_flight = None;
        true
    }

    fn fail(&mut self, error: MachineError, cause: RemoteError, now: Instant) {
        self.failures = self.failures.saturating_add(1);
        self.cause = Some(cause);
        if !self.was_up {
            self.set(MachineStatus::Error(error), now);
            self.show_offline(now);
            return;
        }
        self.down_since.get_or_insert(now);
        if error.needs_user() {
            self.pending = None;
            self.set(MachineStatus::Error(error), now);
        } else if self.grace_over(now) || matches!(error, MachineError::NeedsApproval { .. }) {
            // An approval shows its link at once, and the retries find it given.
            self.pending = None;
            self.set(MachineStatus::Error(error.still_retrying()), now);
        } else {
            self.pending = Some(error);
            self.set(MachineStatus::Reconnecting, now);
        }
        self.show_offline(now);
    }

    fn grace_over(&self, now: Instant) -> bool {
        self.down_since
            .is_some_and(|down| now.saturating_duration_since(down) >= RECONNECT_GRACE)
    }

    fn set(&mut self, status: MachineStatus, now: Instant) {
        if self.status != status {
            self.status = status;
            self.since = now;
        }
    }
}

/// Notices a wake from sleep (or a clock change) between two watch ticks:
/// the wall clock moved more than [`CLOCK_JUMP`] further (or less far) than
/// the monotonic one, which stops while the machine sleeps. Works on macOS
/// and Linux with no OS hook; a tick that's merely late moves both alike.
#[derive(Debug, Clone, Default)]
pub struct WakeWatch {
    last: Option<(Instant, SystemTime)>,
}

impl WakeWatch {
    pub fn new() -> WakeWatch {
        WakeWatch::default()
    }

    /// Record a tick; `true` when the clocks drifted apart since the last
    /// one. The first tick never is.
    pub fn tick(&mut self, now: Instant, wall: SystemTime) -> bool {
        let Some((last_now, last_wall)) = self.last.replace((now, wall)) else {
            return false;
        };
        let mono = now.saturating_duration_since(last_now);
        match wall.duration_since(last_wall) {
            Ok(ahead) => ahead.abs_diff(mono) > CLOCK_JUMP,
            // The wall clock went back: it is that far plus the monotonic
            // time behind.
            Err(back) => back.duration() + mono > CLOCK_JUMP,
        }
    }
}

/// Where the registry reads time: the monotonic clock its grace runs on,
/// and the wall clock [`WakeWatch`] compares it with.
pub trait Clock: Send + Sync {
    fn now(&self) -> Instant;
    fn wall(&self) -> SystemTime;
}

/// The system's clocks.
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> Instant {
        Instant::now()
    }

    fn wall(&self) -> SystemTime {
        SystemTime::now()
    }
}

/// A clock tests move by hand.
#[cfg(any(test, feature = "test-support"))]
#[derive(Debug)]
pub struct ManualClock {
    start: Instant,
    start_wall: SystemTime,
    /// (monotonic, wall) since the start.
    moved: std::sync::Mutex<(Duration, Duration)>,
}

#[cfg(any(test, feature = "test-support"))]
impl Default for ManualClock {
    fn default() -> ManualClock {
        ManualClock::new()
    }
}

#[cfg(any(test, feature = "test-support"))]
impl ManualClock {
    pub fn new() -> ManualClock {
        ManualClock::at(SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000))
    }

    /// One whose wall clock starts at `start_wall`.
    pub fn at(start_wall: SystemTime) -> ManualClock {
        ManualClock {
            start: Instant::now(),
            start_wall,
            moved: std::sync::Mutex::new((Duration::ZERO, Duration::ZERO)),
        }
    }

    /// Time passes while the machine is awake: both clocks move.
    pub fn advance(&self, by: Duration) {
        let mut moved = self.moved.lock().unwrap();
        moved.0 += by;
        moved.1 += by;
    }

    /// The machine sleeps for `by`: only the wall clock moves.
    pub fn sleep(&self, by: Duration) {
        self.moved.lock().unwrap().1 += by;
    }
}

#[cfg(any(test, feature = "test-support"))]
impl Clock for ManualClock {
    fn now(&self) -> Instant {
        self.start + self.moved.lock().unwrap().0
    }

    fn wall(&self) -> SystemTime {
        self.start_wall + self.moved.lock().unwrap().1
    }
}

/// This machine's short host name (`mac1` for `mac1.local`), what the
/// switcher calls This Mac.
pub fn local_name() -> String {
    short_host_name(&shelbi_client::hostname())
}

/// A host name's first label (`hostname -s`): `mac1.local` and
/// `mac1.example.com` are `mac1`. An IP address is kept whole.
pub fn short_host_name(full: &str) -> String {
    let full = full.trim().trim_end_matches('.');
    if full.parse::<std::net::IpAddr>().is_ok() {
        return full.to_string();
    }
    match full.split('.').next() {
        Some(first) if !first.is_empty() => first.to_string(),
        _ => full.to_string(),
    }
}

/// The names of the machines one list shows (the switcher's menu, the New
/// tab): This Mac by its short host name, a host without its `user@`
/// (`devbox`), unless another host in the list has the same bare name
/// (`jlong@devbox`, `root@devbox`), and then each of those in full.
#[derive(Debug, Clone)]
pub struct MachineNames {
    local: String,
    hosts: Vec<String>,
}

impl MachineNames {
    /// Names for `hosts` (the remote machines listed together), with This
    /// Mac called `local` ([`local_name`]).
    pub fn new<'a>(local: impl Into<String>, hosts: impl IntoIterator<Item = &'a str>) -> MachineNames {
        let mut list: Vec<String> = Vec::new();
        for host in hosts {
            if !list.iter().any(|h| h == host) {
                list.push(host.to_string());
            }
        }
        MachineNames {
            local: local.into(),
            hosts: list,
        }
    }

    /// `id`'s name in this list. A host that isn't in it is still named
    /// against the ones that are.
    pub fn name(&self, id: &MachineId) -> String {
        let host = match id {
            MachineId::Local => return self.local.clone(),
            MachineId::Host(host) => host,
        };
        let bare = bare_host(host);
        let clashes = self
            .hosts
            .iter()
            .any(|other| other != host && bare_host(other).eq_ignore_ascii_case(bare));
        if clashes {
            host.clone()
        } else {
            bare.to_string()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::launch::test_support::approve_at;

    fn host(h: &str) -> MachineId {
        MachineId::Host(h.into())
    }

    fn unreachable() -> RemoteError {
        RemoteError::Unreachable {
            host: "devbox".into(),
            reason: "Connection refused".into(),
        }
    }

    /// Every `RemoteError`, one of each variant.
    fn every_remote_error() -> Vec<RemoteError> {
        let h = || "devbox".to_string();
        vec![
            RemoteError::InvalidHost("Enter an SSH host.".into()),
            unreachable(),
            RemoteError::AuthFailed { host: h(), reason: "Permission denied".into(), asked: true },
            RemoteError::AuthFailed { host: h(), reason: "Permission denied".into(), asked: false },
            RemoteError::NeedsApproval { host: h(), link: approve_at("https://login.tailscale.com/a/1") },
            RemoteError::HostKey { host: h() },
            RemoteError::NoShelbi { host: h() },
            RemoteError::VersionMismatch { host: h(), local: "0.13.0".into(), remote: "0.12.1".into(), update: false },
            RemoteError::DaemonStopped { host: h() },
            RemoteError::NoLongerNative { host: h(), message: "Shelbi on devbox changed.".into() },
            RemoteError::Failed("devbox has no Shelbi project named web.".into()),
        ]
    }

    /// A machine connected once at `clock`'s now.
    fn up(clock: &ManualClock) -> MachineLife {
        let mut life = MachineLife::new(clock.now());
        let a = life.begin_connect(clock.now()).unwrap();
        assert!(life.connected(a, clock.now()));
        life
    }

    /// A failed retry at `clock`'s now.
    fn retry_fails(life: &mut MachineLife, clock: &ManualClock, error: &RemoteError) {
        let a = life.begin_connect(clock.now()).expect("no retry in flight");
        assert!(life.failed(a, error, clock.now()));
    }

    #[test]
    fn every_remote_error_maps_to_a_status_and_a_red_dot() {
        let expected = [
            MachineError::Failed("Enter an SSH host.".into()),
            MachineError::Unreachable { retrying: false },
            MachineError::SignIn { asked: true },
            MachineError::SignIn { asked: false },
            MachineError::NeedsApproval { link: approve_at("https://login.tailscale.com/a/1") },
            MachineError::HostKey,
            MachineError::NoShelbi,
            MachineError::NotNative {
                notice: "Shelbi on devbox is 0.12.1, and this machine has 0.13.0. Update Shelbi on devbox."
                    .into(),
            },
            MachineError::DaemonStopped,
            MachineError::Changed { notice: "Shelbi on devbox changed.".into() },
            MachineError::Failed("devbox has no Shelbi project named web.".into()),
        ];
        let errors = every_remote_error();
        assert_eq!(errors.len(), expected.len());
        for (error, want) in errors.iter().zip(expected) {
            assert_eq!(MachineError::from_remote(error), want, "{error:?}");
            // A first connect that fails this way is red at once.
            let mut life = MachineLife::new(Instant::now());
            let a = life.begin_connect(Instant::now()).unwrap();
            assert!(life.failed(a, error, Instant::now()));
            assert_eq!(life.status(), &MachineStatus::Error(want.clone()), "{error:?}");
            assert_eq!(life.dot(), Dot::Red);
            assert_eq!(life.status().spoken(), "can't connect");
            assert_eq!(life.cause(), Some(error), "the full error stays for the screen");
            assert!(!life.retries_on_its_own(), "a first connect never loops: {error:?}");
        }
    }

    #[test]
    fn the_dot_per_status() {
        assert_eq!(MachineStatus::Recent.dot(), Dot::Hollow);
        assert_eq!(MachineStatus::Connecting.dot(), Dot::Yellow);
        assert_eq!(MachineStatus::Connected.dot(), Dot::Green);
        assert_eq!(MachineStatus::Reconnecting.dot(), Dot::Yellow);
        assert_eq!(MachineStatus::Error(MachineError::HostKey).dot(), Dot::Red);
        assert_eq!(LOCAL_DOT, Dot::Green);
        assert!(!MachineStatus::Recent.is_held());
        assert!(MachineStatus::Connecting.is_held());
    }

    #[test]
    fn which_errors_wait_for_the_user() {
        let waits: Vec<bool> = every_remote_error()
            .iter()
            .map(|e| MachineError::from_remote(e).needs_user())
            .collect();
        assert_eq!(
            waits,
            [false, false, true, false, false, true, true, true, true, true, false],
            "InvalidHost, Unreachable, AuthFailed{{asked}}, AuthFailed{{!asked}}, NeedsApproval, HostKey, NoShelbi, \
             VersionMismatch, DaemonStopped, NoLongerNative, Failed"
        );
    }

    #[test]
    fn a_host_that_is_not_native_reads_its_decision() {
        use crate::launch::window::Refusal;
        let fallback = WindowDecision::Fallback {
            local: "0.13.0".into(),
            remote: "0.12.1".into(),
            why: Refusal::TooOld,
        };
        let Some(MachineError::NotNative { notice }) = MachineError::from_decision(&fallback, "jlong@devbox") else {
            panic!("a fallback is NotNative");
        };
        assert!(notice.starts_with("Shelbi on devbox is 0.12.1"), "{notice}");
        use crate::launch::{FakeRemote, RemoteConnector};
        let same = FakeRemote::new().with_host("devbox", "jlong", &[]).listing("devbox").unwrap();
        assert_eq!(MachineError::from_decision(&same.window_decision("devbox"), "devbox"), None);

        let clock = ManualClock::new();
        let mut life = MachineLife::new(clock.now());
        let a = life.begin_connect(clock.now()).unwrap();
        assert!(life.not_native(a, notice.clone(), clock.now()));
        assert_eq!(life.status(), &MachineStatus::Error(MachineError::NotNative { notice }));
    }

    #[test]
    fn a_first_connect_goes_yellow_then_green() {
        let clock = ManualClock::new();
        let mut life = MachineLife::new(clock.now());
        assert_eq!(life.status(), &MachineStatus::Recent);
        let a = life.begin_connect(clock.now()).unwrap();
        assert_eq!(life.status(), &MachineStatus::Connecting);
        assert_eq!(life.dot(), Dot::Yellow);
        assert!(life.connecting());
        clock.advance(Duration::from_secs(2));
        assert!(life.connected(a, clock.now()));
        assert_eq!(life.status(), &MachineStatus::Connected);
        assert_eq!(life.since(), clock.now());
        assert!(life.was_up());
        assert!(!life.connecting());
    }

    #[test]
    fn a_second_connect_joins_the_one_in_flight() {
        let clock = ManualClock::new();
        let mut life = MachineLife::new(clock.now());
        let a = life.begin_connect(clock.now()).unwrap();
        assert_eq!(life.begin_connect(clock.now()), None, "single flight");
        assert!(life.connected(a, clock.now()));
        assert!(life.begin_connect(clock.now()).is_some(), "a later one starts");
    }

    #[test]
    fn a_red_machine_keeps_its_error_while_a_retry_runs() {
        let clock = ManualClock::new();
        let mut life = MachineLife::new(clock.now());
        retry_fails(&mut life, &clock, &RemoteError::HostKey { host: "devbox".into() });
        let a = life.begin_connect(clock.now()).unwrap();
        assert_eq!(life.status(), &MachineStatus::Error(MachineError::HostKey));
        assert!(life.connected(a, clock.now()));
        assert_eq!(life.status(), &MachineStatus::Connected);
        assert_eq!(life.cause(), None);
    }

    #[test]
    fn an_approval_shows_its_link_at_once_and_is_retried() {
        let clock = ManualClock::new();
        let mut life = up(&clock);
        assert!(life.lost(clock.now()));
        let link = approve_at("https://login.tailscale.com/a/123");
        let error = RemoteError::NeedsApproval { host: "devbox".into(), link: link.clone() };
        retry_fails(&mut life, &clock, &error);
        assert_eq!(life.status(), &MachineStatus::Error(MachineError::NeedsApproval { link }));
        assert!(life.retries_on_its_own());
        // Approved: the next try connects.
        let a = life.begin_connect(clock.now()).unwrap();
        assert!(life.connected(a, clock.now()));
        assert_eq!(life.status(), &MachineStatus::Connected);
    }

    #[test]
    fn a_dropped_link_is_yellow_then_red_after_the_grace() {
        // Catalog row 9, the state machine's half.
        let clock = ManualClock::new();
        let mut life = up(&clock);
        clock.advance(Duration::from_secs(5));
        assert!(life.lost(clock.now()));
        assert_eq!(life.status(), &MachineStatus::Reconnecting);
        assert_eq!(life.turns_red_at(), Some(clock.now() + RECONNECT_GRACE));
        assert!(life.retries_on_its_own());

        // Retries fail within the grace: still yellow, backing off.
        clock.advance(RETRY_FIRST);
        retry_fails(&mut life, &clock, &unreachable());
        assert_eq!(life.dot(), Dot::Yellow);
        assert_eq!(life.retry_delay(), RETRY_FIRST);
        clock.advance(Duration::from_secs(20));
        retry_fails(&mut life, &clock, &unreachable());
        assert_eq!(life.retry_delay(), RETRY_FIRST * 2);
        assert!(!life.tick(clock.now()), "not yet");

        // The grace runs out between retries: red, still trying.
        clock.advance(Duration::from_secs(36));
        assert!(!life.tick(clock.now()), "a second short");
        clock.advance(Duration::from_secs(1));
        assert!(life.tick(clock.now()));
        assert_eq!(
            life.status(),
            &MachineStatus::Error(MachineError::Unreachable { retrying: true })
        );
        assert!(life.retries_on_its_own());
        assert_eq!(life.turns_red_at(), None);
        assert!(!life.tick(clock.now()), "once");
        // When it went down is kept past the grace (the machine screen's
        // "lost its connection a minute ago").
        let down = life.down_since().expect("down since the first look");
        assert_eq!(clock.now() - down, RECONNECT_GRACE);

        // It comes back: green, and the back-off starts over.
        let a = life.begin_connect(clock.now()).unwrap();
        assert!(life.connected(a, clock.now()));
        assert_eq!(life.dot(), Dot::Green);
        assert_eq!(life.down_since(), None, "up again");
        assert!(life.lost(clock.now()));
        assert_eq!(life.turns_red_at(), Some(clock.now() + RECONNECT_GRACE), "a fresh grace");
    }

    #[test]
    fn a_retry_that_fails_past_the_grace_is_red_at_once() {
        let clock = ManualClock::new();
        let mut life = up(&clock);
        retry_fails(&mut life, &clock, &unreachable());
        assert_eq!(life.status(), &MachineStatus::Reconnecting, "down since the first failure");
        clock.advance(RECONNECT_GRACE);
        retry_fails(&mut life, &clock, &RemoteError::Failed("it broke".into()));
        assert_eq!(
            life.status(),
            &MachineStatus::Error(MachineError::Failed("it broke".into())),
            "a transient error past the grace reads as itself"
        );
        assert!(life.retries_on_its_own());
    }

    #[test]
    fn the_grace_shows_the_last_failure_when_it_runs_out() {
        let clock = ManualClock::new();
        let mut life = up(&clock);
        let no_key = RemoteError::AuthFailed {
            host: "devbox".into(),
            reason: "Permission denied".into(),
            asked: false,
        };
        retry_fails(&mut life, &clock, &no_key);
        assert_eq!(life.status(), &MachineStatus::Reconnecting);
        clock.advance(RECONNECT_GRACE);
        assert!(life.tick(clock.now()));
        assert_eq!(life.status(), &MachineStatus::Error(MachineError::SignIn { asked: false }));
        assert_eq!(life.cause(), Some(&no_key));
    }

    #[test]
    fn a_refusal_while_up_is_red_at_once_and_waits() {
        for error in [
            RemoteError::DaemonStopped { host: "devbox".into() },
            RemoteError::NoLongerNative { host: "devbox".into(), message: "changed".into() },
            RemoteError::AuthFailed { host: "devbox".into(), reason: "denied".into(), asked: true },
            RemoteError::HostKey { host: "devbox".into() },
        ] {
            let clock = ManualClock::new();
            let mut life = up(&clock);
            retry_fails(&mut life, &clock, &error);
            assert_eq!(life.dot(), Dot::Red, "{error:?}");
            assert!(!life.retries_on_its_own(), "{error:?} waits for its button");
            assert!(!life.woke(clock.now()), "a wake doesn't ask again: {error:?}");
        }
    }

    #[test]
    fn the_back_off_doubles_to_its_cap() {
        let clock = ManualClock::new();
        let mut life = up(&clock);
        assert_eq!(life.retry_delay(), RETRY_FIRST);
        let mut delays = Vec::new();
        for _ in 0..8 {
            retry_fails(&mut life, &clock, &unreachable());
            delays.push(life.retry_delay().as_secs());
        }
        assert_eq!(delays, [3, 6, 12, 24, 30, 30, 30, 30]);
    }

    #[test]
    fn a_clock_jump_probes_every_held_link() {
        // Catalog row 14: the laptop sleeps; on the jump every held link is
        // probed, and one back within the grace is yellow, not red.
        let clock = ManualClock::new();
        let mut watch = WakeWatch::new();
        assert!(!watch.tick(clock.now(), clock.wall()), "the first tick never is");

        let mut connected = up(&clock);
        let mut dropped = up(&clock);
        assert!(dropped.lost(clock.now()));
        let mut red = up(&clock);
        red.lost(clock.now());
        let mut refused = up(&clock);
        retry_fails(&mut refused, &clock, &RemoteError::DaemonStopped { host: "devbox".into() });
        let mut recent = MachineLife::new(clock.now());
        let mut first = MachineLife::new(clock.now());
        retry_fails(&mut first, &clock, &unreachable());

        clock.advance(RECONNECT_GRACE);
        assert!(red.tick(clock.now()), "red before the sleep");
        clock.advance(RETRY_FIRST);
        assert!(!watch.tick(clock.now(), clock.wall()), "an awake tick");

        clock.sleep(Duration::from_secs(5 * 60));
        clock.advance(RETRY_FIRST);
        assert!(watch.tick(clock.now(), clock.wall()), "the wake");

        let now = clock.now();
        assert!(connected.woke(now), "a connected link may be dead: probe it");
        assert_eq!(connected.status(), &MachineStatus::Connected);
        assert!(dropped.woke(now));
        assert_eq!(dropped.status(), &MachineStatus::Reconnecting);
        assert!(red.woke(now));
        assert_eq!(red.status(), &MachineStatus::Reconnecting, "a fresh grace: yellow again");
        assert_eq!(red.turns_red_at(), Some(now + RECONNECT_GRACE));
        assert_eq!(red.retry_delay(), RETRY_FIRST, "the back-off starts over");
        assert!(!refused.woke(now), "waits for Start Shelbi");
        assert!(!recent.woke(now), "not held");
        assert!(!first.woke(now), "a failed first connect never retries on its own");

        // The probe comes back within the grace: never red.
        clock.advance(Duration::from_secs(40));
        assert!(!red.tick(clock.now()));
        let a = red.begin_connect(clock.now()).unwrap();
        assert!(red.connected(a, clock.now()));
        assert_eq!(red.dot(), Dot::Green);
    }

    #[test]
    fn a_wake_while_a_connect_is_in_flight_waits_for_it() {
        let clock = ManualClock::new();
        let mut life = up(&clock);
        life.lost(clock.now());
        let _a = life.begin_connect(clock.now()).unwrap();
        assert!(!life.woke(clock.now()));
    }

    #[test]
    fn the_wake_watch_ignores_a_late_tick_and_sees_a_clock_change() {
        let clock = ManualClock::new();
        let mut watch = WakeWatch::new();
        watch.tick(clock.now(), clock.wall());
        // A busy machine runs the tick a minute late: both clocks moved.
        clock.advance(Duration::from_secs(60));
        assert!(!watch.tick(clock.now(), clock.wall()));
        // Just under the threshold is no jump.
        clock.sleep(CLOCK_JUMP);
        assert!(!watch.tick(clock.now(), clock.wall()));

        // The wall clock set back.
        let mut watch = WakeWatch::new();
        let now = Instant::now();
        let wall = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
        watch.tick(now, wall);
        assert!(watch.tick(now + Duration::from_secs(3), wall - Duration::from_secs(60)));
    }

    #[test]
    fn a_connect_that_lands_after_a_release_changes_nothing() {
        let clock = ManualClock::new();
        let mut life = MachineLife::new(clock.now());
        let a = life.begin_connect(clock.now()).unwrap();
        assert!(life.release(clock.now()));
        assert_eq!(life.status(), &MachineStatus::Recent);
        assert!(!life.connected(a, clock.now()), "stale: the caller drops the link");
        assert_eq!(life.status(), &MachineStatus::Recent);
        assert!(!life.failed(a, &unreachable(), clock.now()));
        assert_eq!(life.dot(), Dot::Hollow);

        // A new hold starts over, and the old attempt stays stale.
        let b = life.begin_connect(clock.now()).unwrap();
        assert_ne!(a, b);
        assert!(!life.connected(a, clock.now()));
        assert!(life.connecting(), "b is still the one in flight");
        assert!(life.connected(b, clock.now()));
    }

    #[test]
    fn a_release_forgets_the_hold() {
        let clock = ManualClock::new();
        let mut life = up(&clock);
        life.lost(clock.now());
        clock.advance(Duration::from_secs(1));
        assert!(life.release(clock.now()));
        assert!(!life.was_up());
        assert_eq!(life.since(), clock.now());
        assert_eq!(life.turns_red_at(), None);
        assert!(!life.release(clock.now()), "already recent");

        // After a Disconnect, a failed connect is a first connect again.
        retry_fails(&mut life, &clock, &unreachable());
        assert_eq!(
            life.status(),
            &MachineStatus::Error(MachineError::Unreachable { retrying: false })
        );
        assert!(!life.retries_on_its_own());
    }

    #[test]
    fn lost_only_moves_a_connected_machine() {
        let clock = ManualClock::new();
        let mut life = MachineLife::new(clock.now());
        assert!(!life.lost(clock.now()));
        let _ = life.begin_connect(clock.now());
        assert!(!life.lost(clock.now()), "connecting");
        assert_eq!(life.status(), &MachineStatus::Connecting);
    }

    #[test]
    fn machine_ids_save_as_an_optional_host() {
        assert_eq!(MachineId::from_host(None), MachineId::Local);
        assert_eq!(MachineId::from_host(Some("devbox")), host("devbox"));
        assert_eq!(host("devbox").host(), Some("devbox"));
        assert_eq!(MachineId::Local.host(), None);
        assert!(MachineId::Local.is_local());
        assert!(MachineId::Local < host("a"), "This Mac sorts first");
    }

    #[test]
    fn short_host_names() {
        assert_eq!(short_host_name("mac1.local"), "mac1");
        assert_eq!(short_host_name("mac1.example.com."), "mac1");
        assert_eq!(short_host_name("mac1"), "mac1");
        assert_eq!(short_host_name("192.168.1.5"), "192.168.1.5");
        assert_eq!(short_host_name("::1"), "::1");
        assert_eq!(short_host_name(".odd"), ".odd");
        assert!(!local_name().is_empty());
        assert!(!local_name().contains('.') || local_name().parse::<std::net::IpAddr>().is_ok());
    }

    #[test]
    fn display_names_drop_the_user_unless_two_share_a_host() {
        let names = MachineNames::new("mac1", ["devbox", "build1", "jlong@win1"]);
        assert_eq!(names.name(&MachineId::Local), "mac1");
        assert_eq!(names.name(&host("devbox")), "devbox");
        assert_eq!(names.name(&host("jlong@win1")), "win1");

        let names = MachineNames::new("mac1", ["jlong@devbox", "root@devbox", "build1"]);
        assert_eq!(names.name(&host("jlong@devbox")), "jlong@devbox");
        assert_eq!(names.name(&host("root@devbox")), "root@devbox");
        assert_eq!(names.name(&host("build1")), "build1");
        // A host outside the list is named against it.
        assert_eq!(names.name(&host("ci@devbox")), "ci@devbox");
        assert_eq!(names.name(&host("ci@other")), "other");

        // Case doesn't make two hosts different names.
        let names = MachineNames::new("mac1", ["DevBox", "jlong@devbox"]);
        assert_eq!(names.name(&host("DevBox")), "DevBox");
        assert_eq!(names.name(&host("jlong@devbox")), "jlong@devbox");

        // The same host listed twice is one machine, not a clash.
        let names = MachineNames::new("mac1", ["jlong@devbox", "jlong@devbox"]);
        assert_eq!(names.name(&host("jlong@devbox")), "devbox");
    }

    #[test]
    fn two_aliases_are_two_machines() {
        // Catalog row 23: two names for one box are two machines (two rows,
        // two links), named apart, never mixed.
        let alias = host("devbox");
        let full = host("jlong@devbox.lan");
        assert_ne!(alias, full);
        let names = MachineNames::new("mac1", ["devbox", "jlong@devbox.lan"]);
        assert_eq!(names.name(&alias), "devbox");
        assert_eq!(names.name(&full), "devbox.lan");

        let mut set = std::collections::BTreeSet::new();
        set.insert(alias.clone());
        set.insert(full.clone());
        set.insert(alias.clone());
        assert_eq!(set.len(), 2);

        // Each has its own life.
        let clock = ManualClock::new();
        let mut a = up(&clock);
        let b = up(&clock);
        a.lost(clock.now());
        assert_eq!(a.status(), &MachineStatus::Reconnecting);
        assert_eq!(b.status(), &MachineStatus::Connected);
    }

    // ----- Tailscale -----

    fn gone(hours: i64) -> Offline {
        let seen = DateTime::<Utc>::from(ManualClock::new().wall()) - chrono::TimeDelta::hours(hours);
        Offline { last_seen: Some(seen), expired: false }
    }

    fn red(offline: Offline) -> MachineStatus {
        MachineStatus::Error(MachineError::Offline(offline))
    }

    #[test]
    fn an_offline_machine_skips_the_grace() {
        let clock = ManualClock::new();
        // Tailscale says so before the link drops.
        let mut life = up(&clock);
        assert!(!life.tailnet_says(Some(gone(1)), clock.now()));
        assert_eq!(life.status(), &MachineStatus::Connected, "a live link beats it");
        assert!(life.lost(clock.now()));
        assert_eq!(life.status(), &red(gone(1)));
        assert_eq!(life.dot(), Dot::Red);

        // And after, while it's still yellow.
        let mut life = up(&clock);
        life.lost(clock.now());
        retry_fails(&mut life, &clock, &unreachable());
        clock.advance(Duration::from_secs(20));
        assert_eq!(life.status(), &MachineStatus::Reconnecting);
        assert!(!life.tailnet_says(Some(gone(1)), clock.now()));
        assert_eq!(life.status(), &red(gone(1)));
        assert_eq!(life.turns_red_at(), None);
        // A newer answer replaces it.
        life.tailnet_says(Some(gone(2)), clock.now());
        assert_eq!(life.status().offline(), Some(gone(2)));
    }

    #[test]
    fn an_offline_machine_is_hardly_retried() {
        let clock = ManualClock::new();
        let mut life = up(&clock);
        life.tailnet_says(Some(gone(1)), clock.now());
        life.lost(clock.now());
        assert!(life.retries_on_its_own());
        assert_eq!(life.retry_delay(), RETRY_OFFLINE);
        retry_fails(&mut life, &clock, &unreachable());
        assert_eq!(life.status(), &red(gone(1)), "a retry that fails changes nothing");
        assert_eq!(life.retry_delay(), RETRY_OFFLINE);
        let a = life.begin_connect(clock.now()).unwrap();
        life.connected(a, clock.now());
        assert_eq!(life.status(), &MachineStatus::Connected, "one that works proves Tailscale wrong");
    }

    #[test]
    fn a_machine_back_online_starts_over() {
        let clock = ManualClock::new();
        let mut life = up(&clock);
        life.lost(clock.now());
        for _ in 0..6 {
            retry_fails(&mut life, &clock, &unreachable());
        }
        life.tailnet_says(Some(gone(1)), clock.now());
        clock.advance(Duration::from_secs(3600));
        assert!(life.tailnet_says(None, clock.now()), "try it now");
        assert_eq!(life.status(), &MachineStatus::Reconnecting);
        assert_eq!(life.turns_red_at(), Some(clock.now() + RECONNECT_GRACE), "a fresh grace");
        assert_eq!(life.retry_delay(), RETRY_FIRST, "and back-off");
        assert!(!life.tailnet_says(None, clock.now()), "once");
    }

    #[test]
    fn a_first_connect_that_failed_offline_is_tried_once_more() {
        let clock = ManualClock::new();
        let mut life = MachineLife::new(clock.now());
        life.tailnet_says(Some(gone(1)), clock.now());
        assert_eq!(life.status(), &MachineStatus::Recent, "not held: nothing to show on it");
        let a = life.begin_connect(clock.now()).unwrap();
        assert_eq!(life.status(), &MachineStatus::Connecting, "asked for, so it's tried");
        life.failed(a, &unreachable(), clock.now());
        assert_eq!(life.status(), &red(gone(1)));
        assert_eq!(life.cause(), Some(&unreachable()));
        assert!(!life.retries_on_its_own());

        assert!(life.tailnet_says(None, clock.now()));
        assert_eq!(life.status(), &MachineStatus::Connecting);
        retry_fails(&mut life, &clock, &unreachable());
        assert_eq!(life.status(), &MachineStatus::Error(MachineError::Unreachable { retrying: false }));
        assert!(!life.tailnet_says(None, clock.now()), "only once");
    }

    #[test]
    fn a_machine_back_while_it_is_being_tried_still_gets_its_try() {
        let clock = ManualClock::new();
        let mut life = MachineLife::new(clock.now());
        life.tailnet_says(Some(gone(1)), clock.now());
        retry_fails(&mut life, &clock, &unreachable());
        // Try Now went out just before it came back.
        let a = life.begin_connect(clock.now()).unwrap();
        assert!(!life.tailnet_says(None, clock.now()));
        life.failed(a, &unreachable(), clock.now());
        assert!(life.tailnet_says(None, clock.now()));
    }

    #[test]
    fn only_an_unreachable_machine_reads_as_offline() {
        // Any other failure means it answered.
        for error in every_remote_error() {
            let clock = ManualClock::new();
            let mut first = MachineLife::new(clock.now());
            let mut held = up(&clock);
            for life in [&mut first, &mut held] {
                life.tailnet_says(Some(gone(1)), clock.now());
                retry_fails(life, &clock, &error);
                let offline = life.status().offline().is_some();
                assert_eq!(offline, matches!(error, RemoteError::Unreachable { .. }), "{error:?}");
            }
        }
    }

    #[test]
    fn a_wake_tries_an_offline_machine_without_hoping() {
        let clock = ManualClock::new();
        let mut life = up(&clock);
        life.tailnet_says(Some(gone(1)), clock.now());
        life.lost(clock.now());
        assert!(life.woke(clock.now()));
        assert_eq!(life.status(), &red(gone(1)));
    }

    #[test]
    fn without_tailscale_nothing_differs() {
        let clock = ManualClock::new();
        let (mut with, mut without) = (up(&clock), up(&clock));
        let mut first = MachineLife::new(clock.now());
        assert!(!first.tailnet_says(None, clock.now()));
        retry_fails(&mut first, &clock, &unreachable());
        assert!(!first.tailnet_says(None, clock.now()), "no retry of its own");
        assert_eq!(first.status(), &MachineStatus::Error(MachineError::Unreachable { retrying: false }));
        with.lost(clock.now());
        without.lost(clock.now());
        for _ in 0..30 {
            clock.advance(RETRY_FIRST);
            assert!(!with.tailnet_says(None, clock.now()));
            for life in [&mut with, &mut without] {
                life.tick(clock.now());
                retry_fails(life, &clock, &unreachable());
            }
            assert_eq!(with.status(), without.status());
            assert_eq!(with.retry_delay(), without.retry_delay());
        }
    }

    #[test]
    fn an_offline_machine_is_spoken_with_its_time() {
        let now = DateTime::<Utc>::from(ManualClock::new().wall());
        let offline = Some(gone(2));
        assert_eq!(red(gone(2)).spoken(), "offline");
        assert_eq!(red(gone(2)).spoken_at(None, now), "offline, last seen 2h ago");
        assert_eq!(MachineStatus::Recent.spoken_at(offline, now), "offline, last seen 2h ago");
        assert_eq!(MachineStatus::Recent.spoken_at(None, now), "not connected");
        assert_eq!(MachineStatus::Connected.spoken_at(offline, now), "connected");
    }
}
