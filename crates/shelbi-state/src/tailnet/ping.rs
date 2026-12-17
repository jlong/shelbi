//! `tailscale ping`: whether Tailscale itself gets through to a machine that
//! SSH couldn't connect to.
//!
//! **A pong proves less than it seems.** Tailscale answers it, below the
//! machine's firewall and outside the tailnet's access rules, so it doesn't say
//! that port 22 is allowed or that SSH is running there. The sentences here
//! never say that the network is fine.
//!
//! It runs only after SSH didn't connect, to a machine that reads online, and
//! at most once every [`PING_AGAIN`] for each machine however many processes
//! ask ([`ping`]). Never on a schedule. The results are in `tailnet.json`, by
//! machine rather than by host, so two names for one machine share theirs.

use std::collections::BTreeSet;
use std::net::{IpAddr, SocketAddr};
use std::path::Path;
use std::time::Duration;

use chrono::{DateTime, TimeDelta, Utc};
use serde::{Deserialize, Serialize};

use super::state::{FailedPart, Failure};
use super::{cli, PeerState, TailnetFile, CLOCK_NUDGE};

/// How long a result counts, and how often a machine is pinged unless the user
/// asks again.
pub const PING_AGAIN: TimeDelta = TimeDelta::minutes(5);
/// When a ping is killed. A machine that doesn't answer takes just as long:
/// three tries of two seconds.
const DEADLINE: Duration = Duration::from_secs(6);
/// How long another process's ping is waited for.
const PATIENCE: TimeDelta = TimeDelta::seconds(8);
/// A ping's output is a few lines.
const OUTPUT_CAP: usize = 64 * 1024;

/// One ping of a machine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ping {
    /// When it started.
    pub at: DateTime<Utc>,
    /// What came back, or `None` while it runs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answer: Option<Pong>,
}

/// What `tailscale ping` said.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "via", rename_all = "kebab-case")]
pub enum Pong {
    /// The machine answered over a direct connection.
    Direct { ms: u64 },
    /// It answered through Tailscale's relay in `region` (`iad`).
    Relay { region: String, ms: u64 },
    /// It answered through another machine on the tailnet.
    PeerRelay { ms: u64 },
    NoReply,
    /// The CLI said something else. Nothing is made of it.
    #[serde(other)]
    Unreadable,
}

/// How SSH didn't connect, as far as a ping can add to it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Trouble {
    /// Something there said no: nothing listens on the port.
    Refused,
    NoAnswer,
}

/// `failure` as something a ping can add to: SSH itself didn't connect. After a
/// refused sign-in, or when Shelbi's own connection is what failed, the network
/// is known to be up and a ping adds nothing.
fn trouble(failure: &Failure) -> Option<Trouble> {
    let line = failure.line.as_ref().filter(|_| failure.part == FailedPart::Ssh)?.to_ascii_lowercase();
    let says = |any: &[&str]| any.iter().any(|words| line.contains(words));
    if says(&["connection refused"]) {
        Some(Trouble::Refused)
    } else if says(&["timed out", "did not finish within", "no route to host", "host is down", "not responding"]) {
        Some(Trouble::NoAnswer)
    } else {
        None
    }
}

impl Failure {
    /// Whether a ping could say more about it.
    pub fn is_worth_a_ping(&self) -> bool {
        trouble(self).is_some()
    }
}

impl Pong {
    /// What it adds to `failure`, as sentences to follow the error: "Tailscale
    /// reaches devbox directly (6 ms), but nothing accepted SSH there. …".
    /// `None` when it adds nothing.
    pub fn explain(&self, name: &str, failure: &Failure) -> Option<String> {
        let trouble = trouble(failure)?;
        let reaches = match self {
            Pong::Direct { ms } => format!("directly ({})", millis(*ms)),
            Pong::Relay { region, ms } if region.is_empty() => format!("through its relay ({})", millis(*ms)),
            Pong::Relay { region, ms } => format!("through its relay in {region} ({})", millis(*ms)),
            Pong::PeerRelay { ms } => format!("through another machine on your tailnet ({})", millis(*ms)),
            Pong::NoReply => {
                return Some(format!(
                    "Tailscale lists {name} as online, but it didn't answer. It may have just gone to sleep."
                ))
            }
            Pong::Unreadable => return None,
        };
        Some(match trouble {
            Trouble::Refused => format!(
                "Tailscale reaches {name} {reaches}, but nothing accepted SSH there. Check that its SSH server is running."
            ),
            Trouble::NoAnswer => format!(
                "Tailscale reaches {name} {reaches}, but SSH got no answer. Check its SSH server, its firewall, \
                 and that your tailnet policy allows port 22."
            ),
        })
    }

    /// The same in a few words, for a row: "direct, 6 ms".
    pub fn short(&self) -> Option<String> {
        Some(match self {
            Pong::Direct { ms } => format!("direct, {}", millis(*ms)),
            Pong::Relay { region, ms } if region.is_empty() => format!("relayed, {}", millis(*ms)),
            Pong::Relay { region, ms } => format!("relayed through {region}, {}", millis(*ms)),
            Pong::PeerRelay { ms } => format!("relayed through your tailnet, {}", millis(*ms)),
            Pong::NoReply => "no reply to a ping".into(),
            Pong::Unreadable => return None,
        })
    }

    /// Read what `tailscale ping` printed. There's no JSON form, and the exit
    /// code doesn't help: a machine that answers only through a relay exits 1
    /// as one that doesn't answer does. So this reads the lines, and text it
    /// doesn't know says nothing.
    pub(super) fn read(printed: &str) -> Pong {
        let lines = || printed.lines().map(str::trim).filter(|l| !l.is_empty());
        // It tries relays first, so the last pong is the way it settled on.
        if let Some(pong) = lines().filter_map(pong).next_back() {
            return pong;
        }
        // The last of the three can be cut off by the deadline.
        let timed_out = |l: &str| l.starts_with("ping ") && l.ends_with(" timed out") || l.ends_with(" no reply");
        match lines().all(timed_out) && lines().count() >= 2 {
            true => Pong::NoReply,
            false => Pong::Unreadable,
        }
    }
}

/// `pong from devbox (100.64.0.3) via 192.0.2.3:41641 in 7ms`.
fn pong(line: &str) -> Option<Pong> {
    let (from, took) = line.strip_prefix("pong from ")?.rsplit_once(" in ")?;
    let (_, via) = from.rsplit_once(" via ")?;
    let ms = go_millis(took)?;
    let inside = |kind: &str| via.strip_prefix(kind)?.strip_suffix(')');
    if let Some(region) = inside("DERP(") {
        return Some(Pong::Relay { region: region.to_string(), ms });
    }
    if inside("peer-relay(").is_some() {
        return Some(Pong::PeerRelay { ms });
    }
    via.parse::<SocketAddr>().is_ok().then_some(Pong::Direct { ms })
}

/// A Go duration under a minute, in milliseconds: `7ms`, `1.204s`, `0s`.
fn go_millis(text: &str) -> Option<u64> {
    let (number, scale) = match text.strip_suffix("ms") {
        Some(number) => (number, 1.0),
        None => (text.strip_suffix('s')?, 1000.0),
    };
    let number = number.parse::<f64>().ok().filter(|n| n.is_finite() && *n >= 0.0)?;
    Some((number * scale).round() as u64)
}

fn millis(ms: u64) -> String {
    match ms {
        0 => "under 1 ms".into(),
        ms => format!("{ms} ms"),
    }
}

impl Ping {
    /// Whether it still counts at `now`.
    fn is_recent(&self, now: DateTime<Utc>) -> bool {
        let age = now - self.at;
        age < PING_AGAIN && age >= -CLOCK_NUDGE
    }

    /// Whether another process is likely still at it.
    fn is_running(&self, now: DateTime<Utc>) -> bool {
        self.answer.is_none() && self.is_recent(now) && now - self.at < PATIENCE
    }
}

impl TailnetFile {
    /// The pings that still count.
    pub(super) fn recent_pings(&self, now: DateTime<Utc>) -> std::collections::BTreeMap<String, Ping> {
        self.pings.iter().filter(|(_, p)| p.is_recent(now)).map(|(id, p)| (id.clone(), p.clone())).collect()
    }

    /// What the last ping of the machine `host` is said, while that counts: it's
    /// recent, the machine still reads online, and it hasn't answered since.
    pub fn last_ping(&self, host: &str, now: DateTime<Utc>) -> Option<&Pong> {
        let known = self.hosts.get(host).filter(|h| h.tailscale == PeerState::Online && self.is_fresh(now))?;
        let ping = self.pings.get(&known.peer).filter(|p| p.is_recent(now))?;
        ping.answer.as_ref().filter(|_| known.last_ssh_ok.is_none_or(|ok| ok <= ping.at))
    }

    /// The machine `host` is and the address to ping it at, when it reads
    /// online. `None` for one that was renamed: its new name is the answer.
    fn to_ping(&self, host: &str) -> Option<(String, IpAddr)> {
        if let Some(known) = self.hosts.get(host) {
            let is_up = known.tailscale == PeerState::Online && known.renamed_to.is_none();
            return Some((known.peer.clone(), known.ip.filter(|_| is_up)?));
        }
        // A host in use that isn't a tailnet machine, or nothing it could be.
        if self.routes.hosts.contains_key(host) || self.peers.is_empty() {
            return None;
        }
        // One being typed in a form. Nobody has asked where it goes yet.
        let id = super::peers_of(BTreeSet::from([host.to_string()])).remove(host)?;
        let peer = self.peers.iter().find(|p| p.id == id && p.tailscale == PeerState::Online)?;
        Some((id, ping_address(&peer.ips)?))
    }
}

/// The address to ping a machine at: its IPv4 one, which every version of the
/// CLI takes.
pub(super) fn ping_address(ips: &[IpAddr]) -> Option<IpAddr> {
    ips.iter().find(|ip| ip.is_ipv4()).or(ips.first()).copied()
}

/// Whose turn it is.
enum Turn {
    Mine,
    /// Another process is pinging it now.
    Wait,
    Done(Option<Pong>),
}

/// Ping the machine `host` is, when Tailscale says it's online, or take the
/// result of the last [`PING_AGAIN`]. `again` pings whatever the last result
/// was: the user asked. Blocks for [`DEADLINE`] and a little more, so show the
/// error first and call it off any UI thread.
///
/// The caller decides that a ping is worth it ([`Failure::is_worth_a_ping`]).
/// Without Tailscale, with the setting off, and for a machine that is offline,
/// unknown or not on the tailnet, nothing runs and this is `None`.
pub fn ping(host: &str, mut again: bool) -> Option<Pong> {
    let (peer, address) = super::read()?.to_ping(host)?;
    let cli = cli::find()?;
    // Running it would start a Mac app that is quit, and the VPN with it.
    if !cli::is_up(&cli) {
        return None;
    }
    let mine = loop {
        let now = Utc::now();
        match take_turn(&peer, again, now) {
            Turn::Mine => break now,
            Turn::Done(answer) => return answer,
            Turn::Wait => {
                // One that is running answers someone who asked again, too.
                again = false;
                std::thread::sleep(Duration::from_millis(50));
            }
        }
    };
    let answer = run(&cli, address);
    if !super::is_enabled() {
        return None;
    }
    let kept = super::rewrite(|file| {
        // The file may be gone, or the machine pinged again since.
        let mut file = file?.clone();
        file.pings.get_mut(&peer).filter(|p| p.at == mine)?.answer = Some(answer.clone());
        Some(file)
    });
    match kept {
        Ok(Some(_)) => Some(answer),
        Ok(None) => None,
        Err(e) => {
            tracing::debug!("a ping of {host} couldn't be saved: {e}");
            Some(answer)
        }
    }
}

/// Claim the ping of `peer` in the file, unless a result there will do.
fn take_turn(peer: &str, again: bool, now: DateTime<Utc>) -> Turn {
    let mut turn = Turn::Done(None);
    let claimed = super::rewrite(|file| {
        let mut file = file?.clone();
        if let Some(last) = file.pings.get(peer) {
            if last.is_running(now) {
                turn = Turn::Wait;
                return None;
            }
            if last.is_recent(now) && !again {
                turn = Turn::Done(last.answer.clone());
                return None;
            }
        }
        turn = Turn::Mine;
        file.pings.insert(peer.to_string(), Ping { at: now, answer: None });
        Some(file)
    });
    match claimed {
        Ok(_) => turn,
        Err(e) => {
            // Without the claim there's no limit, so no ping either.
            tracing::debug!("a ping couldn't be claimed: {e}");
            Turn::Done(None)
        }
    }
}

fn run(cli: &Path, address: IpAddr) -> Pong {
    let address = address.to_string();
    let args = ["ping", "--c", "3", "--timeout", "2s", &address];
    match cli::run_for_lines(cli, &args, DEADLINE, OUTPUT_CAP) {
        Ok(printed) => Pong::read(&String::from_utf8_lossy(&printed)),
        Err(e) => {
            tracing::debug!("tailscale ping {e}");
            Pong::Unreadable
        }
    }
}
