//! Reading `tailscale status --json`.
//!
//! Tailscale warns that this output changes between releases, so only the
//! fields named here are read, each on its own: one that is missing or has
//! another type reads as absent, and everything else is ignored. Output with
//! no `BackendState` isn't a status at all.
//!
//! Two traps in the real data: `HostName` is never read (a Mac's is its
//! display name, and an iPhone's is `localhost`), and neither is `Active`
//! (true for a machine that is offline).

use std::collections::BTreeMap;
use std::net::IpAddr;

use chrono::{DateTime, Datelike, Utc};
use serde_json::Value;

use super::{Backend, PeerState};

/// The capability a tailnet has when its policy allows Tailscale SSH.
const SSH_CAPABILITY: &str = "https://tailscale.com/cap/ssh";
/// The tag on Mullvad's exit nodes.
const MULLVAD_TAG: &str = "tag:mullvad-exit-node";

/// One reading of Tailscale's view, every peer included.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Status {
    pub backend: Backend,
    /// What identifies the selected tailnet: its stable id, else a hash of its
    /// name (a personal tailnet's name is its owner's email address).
    pub tailnet: Option<String>,
    /// This machine.
    pub me: Option<Node>,
    /// The tailnet's policy has a Tailscale SSH rule for this machine.
    pub allows_ssh: bool,
    /// Every other machine, by name.
    pub peers: Vec<Node>,
    /// The sign-in name of each person on it, by [`Node::owner`]. Often an email
    /// address: it's only for a policy rule the user asked to see, never for a
    /// file or a log.
    pub logins: BTreeMap<u64, String>,
}

/// A machine on the tailnet.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Node {
    /// Tailscale's stable id, which a rename doesn't change.
    pub id: String,
    /// The full MagicDNS name, lowercase, with no trailing dot. May be empty.
    pub dns_name: String,
    pub ips: Vec<IpAddr>,
    pub os: String,
    /// `None` when Tailscale didn't say.
    pub online: Option<bool>,
    /// Raw, as Tailscale says: it rounds, so this can be minutes in the
    /// future ([`super::settle_last_seen`]). `None` while it's online.
    pub last_seen: Option<DateTime<Utc>>,
    /// Its Tailscale key has expired.
    pub expired: bool,
    /// Shared into this tailnet from another one.
    pub shared: bool,
    /// One of Mullvad's exit nodes.
    pub mullvad: bool,
    pub tags: Vec<String>,
    /// Whose it is, by the key in [`Status::logins`]. A machine with a tag is
    /// nobody's.
    pub owner: Option<u64>,
    /// Published only while its Tailscale SSH server is on.
    pub ssh_host_keys: Vec<String>,
}

impl Node {
    /// The name shown for it: the first label of its MagicDNS name.
    pub fn name(&self) -> &str {
        self.dns_name.split('.').next().unwrap_or_default()
    }

    pub fn offers_ssh(&self) -> bool {
        !self.ssh_host_keys.is_empty()
    }

    /// Whether the machine picker could offer it: a machine Shelbi can run on.
    pub fn is_offerable(&self) -> bool {
        let runs_shelbi = ["macos", "linux"].contains(&self.os.to_ascii_lowercase().as_str());
        runs_shelbi && !self.shared && !self.mullvad && !self.expired && !self.name().is_empty()
    }
}

impl Status {
    /// Tailscale isn't up, so it wasn't asked.
    pub(super) fn not_running() -> Status {
        Status { backend: Backend::Stopped, tailnet: None, me: None, allows_ssh: false, peers: Vec::new(), logins: BTreeMap::new() }
    }

    /// Parse the CLI's output. The error says why, for the debug log, and
    /// quotes none of it.
    pub fn parse(json: &[u8]) -> Result<Status, String> {
        let v: Value = serde_json::from_slice(json).map_err(|e| format!("tailscale's status isn't JSON: {e}"))?;
        let backend = v["BackendState"].as_str().ok_or("tailscale's status has no BackendState")?;
        let tailnet = &v["CurrentTailnet"];
        let stable = text(&tailnet["StableID"]);
        let named = || text(&tailnet["Name"]).map(|n| format!("name-{}", crate::gh_budget::token_key(&n)));
        let mut peers: Vec<Node> =
            v["Peer"].as_object().into_iter().flat_map(|m| m.values()).filter_map(node).collect();
        peers.sort_by(|a, b| (&a.dns_name, &a.id).cmp(&(&b.dns_name, &b.id)));
        Ok(Status {
            backend: Backend::from_tailscale(backend),
            tailnet: stable.or_else(named),
            me: node(&v["Self"]),
            allows_ssh: v["Self"]["CapMap"].get(SSH_CAPABILITY).is_some(),
            peers,
            logins: v["User"].as_object().into_iter().flatten().filter_map(login).collect(),
        })
    }

    /// Whether what it says about peers can be believed: Tailscale is running
    /// and this machine is receiving the tailnet's updates.
    pub fn is_trusted(&self) -> bool {
        self.backend == Backend::Running && self.me.as_ref().is_some_and(|me| me.online == Some(true))
    }

    /// What Tailscale says about `peer`. A peer it calls offline without
    /// saying since when is one it doesn't know about.
    pub fn state_of(&self, peer: &Node) -> PeerState {
        if !self.is_trusted() {
            return PeerState::Unknown;
        }
        match peer.online {
            _ if peer.expired => PeerState::Offline,
            Some(true) => PeerState::Online,
            Some(false) if peer.last_seen.is_some() => PeerState::Offline,
            _ => PeerState::Unknown,
        }
    }

    pub fn peer(&self, id: &str) -> Option<&Node> {
        self.peers.iter().find(|p| p.id == id)
    }
}

/// A machine, or `None` without the id everything else hangs on.
fn node(v: &Value) -> Option<Node> {
    let tags = texts(&v["Tags"]);
    Some(Node {
        id: text(&v["ID"])?,
        dns_name: text(&v["DNSName"]).unwrap_or_default().trim_end_matches('.').to_ascii_lowercase(),
        ips: texts(&v["TailscaleIPs"]).iter().filter_map(|ip| ip.parse().ok()).collect(),
        os: text(&v["OS"]).unwrap_or_default(),
        online: v["Online"].as_bool(),
        last_seen: text(&v["LastSeen"])
            .and_then(|t| DateTime::parse_from_rfc3339(&t).ok())
            .map(|t| t.with_timezone(&Utc))
            // Go's zero time, which is how it says "none".
            .filter(|t| t.year() > 1),
        expired: v["Expired"].as_bool().unwrap_or(false),
        shared: v["ShareeNode"].as_bool().unwrap_or(false),
        mullvad: !v["Location"].is_null() || tags.iter().any(|t| t == MULLVAD_TAG),
        owner: v["UserID"].as_u64().filter(|_| tags.is_empty()),
        tags,
        ssh_host_keys: texts(&v["sshHostKeys"]),
    })
}

/// One entry of `User`, which is keyed by the id as text.
fn login((id, user): (&String, &Value)) -> Option<(u64, String)> {
    Some((id.parse().ok()?, text(&user["LoginName"])?))
}

fn text(v: &Value) -> Option<String> {
    v.as_str().filter(|s| !s.is_empty()).map(str::to_string)
}

fn texts(v: &Value) -> Vec<String> {
    v.as_array().into_iter().flatten().filter_map(text).collect()
}
