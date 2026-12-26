//! What to make of a machine, and how to say it.
//!
//! [`machine_state`] is the only place that weighs what Tailscale says against
//! what Shelbi sees. The daemon, the CLI, the TUI and the desktop app all ask
//! it, so they agree, and the sentences beside it keep them saying the same.

use chrono::{DateTime, Datelike, Local, TimeDelta, Utc};
use serde::{Deserialize, Serialize};
use shelbi_core::MachineOffline;

use super::ssh::{needs_approval, ApprovalLink};
use super::{PeerState, TailnetFile, TailnetHost, CLOCK_NUDGE};

/// How long an answer counts. Longer than [`super::STAMP_EVERY`], so a link in
/// use never falls out of it.
const ANSWERED_LATELY: TimeDelta = TimeDelta::seconds(60);

/// A machine, as far as Shelbi can tell right now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MachineState {
    /// It answered a Shelbi process within the last minute. A caller whose own
    /// attempt just failed still has that failure to show.
    Reachable,
    /// Tailscale says it's offline, and nothing has reached it since.
    Offline(Offline),
    /// The caller's attempt failed, and Tailscale doesn't say it's offline.
    Unreachable(Unreachable),
    /// Nothing is known: what everyone without Tailscale gets.
    Unknown,
}

/// What is known about the machine `host` is. `host` is the exact string given
/// to `ssh`, and `failure` is the caller's own attempt, when it just failed.
/// The first that fits wins:
///
/// 1. It answered in the last minute, and after Tailscale last saw it:
///    reachable, whatever Tailscale says.
/// 2. Tailscale says offline.
/// 3. The caller's attempt failed.
/// 4. Unknown.
///
/// The first two come from the file alone, so every process gets the same
/// answer. A process that just heard from the machine calls
/// [`note_answer`](super::note_answer) first, and then asks.
pub fn machine_state(
    file: Option<&TailnetFile>,
    host: &str,
    failure: Option<Failure>,
    now: DateTime<Utc>,
) -> MachineState {
    let known = file.filter(|f| f.is_fresh(now)).and_then(|f| f.hosts.get(host));
    if known.is_some_and(|h| answered_lately(h, now)) {
        return MachineState::Reachable;
    }
    let says = known.map(|h| h.tailscale).unwrap_or_default();
    match (known, failure) {
        (Some(h), _) if says == PeerState::Offline => {
            MachineState::Offline(Offline { last_seen: h.last_seen, expired: h.expired })
        }
        (_, Some(failure)) => MachineState::Unreachable(Unreachable {
            failure,
            online: says == PeerState::Online,
            renamed_to: known.and_then(|h| h.renamed_to.clone()),
        }),
        _ => MachineState::Unknown,
    }
}

fn answered_lately(host: &TailnetHost, now: DateTime<Utc>) -> bool {
    let age = host.last_ssh_ok.map(|ok| now - ok);
    age.is_some_and(|age| age >= -CLOCK_NUDGE && age <= ANSWERED_LATELY) && host.answered_since_seen()
}

/// Which part of a connection failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum FailedPart {
    /// SSH didn't connect.
    Ssh,
    /// SSH reached the machine, which refused the sign-in.
    SignIn,
    /// SSH worked, and Shelbi's own connection over it didn't.
    Shelbi,
}

/// A caller's attempt to reach a machine that didn't work.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Failure {
    pub part: FailedPart,
    /// The last thing it said, when it said anything.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<String>,
    /// Tailscale holds the sign-in until someone approves it here.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval: Option<ApprovalLink>,
}

/// A machine Tailscale says is offline.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Offline {
    pub last_seen: Option<DateTime<Utc>>,
    /// Its Tailscale key has expired.
    pub expired: bool,
}

/// As it travels in a [`Reachability`](shelbi_core::Reachability).
impl From<Offline> for MachineOffline {
    fn from(Offline { last_seen, expired }: Offline) -> Self {
        MachineOffline { last_seen, expired }
    }
}

impl From<MachineOffline> for Offline {
    fn from(MachineOffline { last_seen, expired }: MachineOffline) -> Self {
        Offline { last_seen, expired }
    }
}

impl Offline {
    /// "devbox is offline · last seen 2h ago".
    pub fn sentence(&self, name: &str, now: DateTime<Utc>) -> String {
        format!("{name} is {}", self.short(now))
    }

    /// "offline · last seen 2h ago".
    pub fn short(&self, now: DateTime<Utc>) -> String {
        match self.detail(now) {
            Some(detail) => format!("offline · {detail}"),
            None => "offline".into(),
        }
    }

    /// "last seen 2h ago", or why it's offline.
    pub fn detail(&self, now: DateTime<Utc>) -> Option<String> {
        if self.expired {
            return Some("its Tailscale key has expired".into());
        }
        Some(format!("last seen {}", ago(self.last_seen?, now)))
    }
}

/// A machine that couldn't be reached, and that Tailscale doesn't call
/// offline.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unreachable {
    pub failure: Failure,
    /// Tailscale says it's online.
    pub online: bool,
    /// The host name that reaches it now, when it was renamed on the tailnet.
    pub renamed_to: Option<String>,
}

impl Unreachable {
    /// What Tailscale adds to the failure, as a sentence that can replace it:
    /// "devbox is online, but SSH didn't connect: Connection refused". `None`
    /// when it adds nothing, and the caller says what everyone without
    /// Tailscale sees.
    pub fn sentence(&self, name: &str) -> Option<String> {
        // When SSH got through, the old name still works.
        if let (Some(host), FailedPart::Ssh | FailedPart::SignIn) = (&self.renamed_to, self.failure.part) {
            let called = host.split('.').next().unwrap_or(host);
            return Some(format!("{name} is now called {called} on your tailnet. Change its SSH host to {host}."));
        }
        if let Some(link) = &self.failure.approval {
            return Some(format!("{}: {link}", needs_approval(name)));
        }
        let what = match self.failure.part {
            FailedPart::Ssh | FailedPart::SignIn => "SSH didn't connect",
            FailedPart::Shelbi => "Shelbi's connection didn't start",
        };
        let line = self.failure.line.as_ref().map(|line| format!(": {line}")).unwrap_or_default();
        self.online.then(|| format!("{name} is online, but {what}{line}"))
    }
}

/// How long ago `then` was: "just now", "4m ago", "2h ago", "3d ago", and the
/// date once that is 30 days.
pub fn ago(then: DateTime<Utc>, now: DateTime<Utc>) -> String {
    let age = now - then;
    match (age.num_minutes(), age.num_hours(), age.num_days()) {
        (..1, ..) => "just now".into(),
        (m @ ..60, ..) => format!("{m}m ago"),
        (_, h @ ..24, _) => format!("{h}h ago"),
        (.., d @ ..30) => format!("{d}d ago"),
        _ => {
            let (then, now) = (then.with_timezone(&Local), now.with_timezone(&Local));
            let date = if then.year() == now.year() { "%b %-d" } else { "%b %-d, %Y" };
            then.format(date).to_string()
        }
    }
}
