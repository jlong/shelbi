//! The machines on the user's tailnet that a machine picker offers, and the
//! SSH host each one fills in.
//!
//! [`tailnet_peers`] is the whole list for this machine: the Connect dialog
//! and the New tab ask it directly, since they connect from here. Add machine
//! asks the project's source
//! ([`ProjectSource::tailnet_peers`](crate::source::ProjectSource::tailnet_peers)),
//! since there the project's own machine is the one that connects.
//!
//! **An empty list means there's nothing to show about Tailscale**: no button,
//! no heading, no hint. That is what everyone without it gets.

use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use shelbi_state::tailnet::{self, MachineState, Offline, Peer, PeerState, TailnetFile};

use super::recent::RecentRemotes;
use super::remote::validate_host;

/// The heading over the machines without the Shelbi tag, when others have it
/// ([`others_start`]).
pub const OTHER_MACHINES_HEADING: &str = "Other machines";

/// The most SSH aliases, and the most machines' names, that are checked.
const MOST_CHECKED: usize = 100;

/// A machine on the tailnet that Shelbi could run on.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TailnetPeer {
    /// Its name on the tailnet.
    pub name: String,
    /// Its OS, as Tailscale says it ([`Self::os_label`] is for people).
    pub os: String,
    /// What picking it puts in the SSH host field. No two have the same.
    pub host: String,
    /// `host` is one of the user's own aliases, from their SSH config.
    pub alias: bool,
    /// The project already has it as a machine, so it can't be picked.
    pub added: bool,
    /// It has the Shelbi tag.
    pub tagged: bool,
    pub state: PeerState,
    /// When it was last seen, while it's offline.
    pub last_seen: Option<DateTime<Utc>>,
}

impl TailnetPeer {
    /// "Linux" or "macOS".
    pub fn os_label(&self) -> &str {
        match self.os.eq_ignore_ascii_case("linux") {
            true => "Linux",
            false => "macOS",
        }
    }

    /// How to say it's offline, when it is.
    pub fn offline(&self) -> Option<Offline> {
        // One whose key has expired isn't offered.
        (self.state == PeerState::Offline).then_some(Offline { last_seen: self.last_seen, expired: false })
    }
}

/// Where [`OTHER_MACHINES_HEADING`] goes: before this row. `None` when every
/// machine has the Shelbi tag or none does, which is one plain list.
pub fn others_start(peers: &[TailnetPeer]) -> Option<usize> {
    let tagged = peers.iter().take_while(|p| p.tagged).count();
    (tagged > 0 && tagged < peers.len()).then_some(tagged)
}

/// The machines to offer, best first: the ones with the Shelbi tag, then the
/// rest, and in each the ones online first, then by name. Empty without
/// Tailscale.
///
/// `project` is the one a machine would be added to, whose own machines come
/// back as [`added`](TailnetPeer::added).
///
/// Reads Tailscale's status first when that is 20 seconds old, so call it when
/// a picker opens and every [`tailnet::POLL`] while it stays open. It blocks,
/// for several seconds at worst: never call it from a UI thread.
pub fn tailnet_peers(project: Option<&str>) -> Vec<TailnetPeer> {
    if let Err(e) = tailnet::refresh_if_older_than(tailnet::POLL) {
        tracing::debug!("the tailnet's machines couldn't be refreshed: {e}");
    }
    let Some(file) = tailnet::read().filter(|f| !f.peers.is_empty()) else {
        return Vec::new();
    };
    let config = shelbi_state::load_user_config().unwrap_or_default();
    let hosts = Hosts {
        machines: project.map(ssh_machines).unwrap_or_default(),
        recents: RecentRemotes::live().machines().into_iter().map(|m| m.host).collect(),
        aliases: tailnet::ssh_aliases(),
    };
    list(&file, &hosts, config.tailscale.tag(), &tailnet::peers_of, Utc::now())
}

/// The SSH hosts of `project`'s machines.
fn ssh_machines(project: &str) -> Vec<String> {
    let machines = shelbi_state::load_project(project).map(|p| p.machines).unwrap_or_default();
    let ssh = machines.iter().filter_map(|m| match m.host() {
        shelbi_core::Host::Ssh { host } => Some(host),
        shelbi_core::Host::Local => None,
    });
    ssh.collect()
}

/// The hosts a machine may already go by, each list in its own order.
struct Hosts {
    /// The project's machines.
    machines: Vec<String>,
    /// Newest first.
    recents: Vec<String>,
    aliases: Vec<String>,
}

/// Which peer each of some hosts is, by id ([`tailnet::peers_of`]).
type PeersOf<'a> = &'a dyn Fn(BTreeSet<String>) -> BTreeMap<String, String>;

fn list(file: &TailnetFile, hosts: &Hosts, tag: &str, peers_of: PeersOf, now: DateTime<Utc>) -> Vec<TailnetPeer> {
    let state = |peer: &Peer| {
        // One that just answered is up, as every other surface says too.
        let mut known_as = file.hosts.iter().filter(|(_, h)| h.peer == peer.id);
        match known_as.any(|(host, _)| tailnet::machine_state(Some(file), host, None, now) == MachineState::Reachable) {
            true => PeerState::Online,
            false => peer.tailscale,
        }
    };
    let mut peers: Vec<(&Peer, bool, PeerState)> =
        file.peers.iter().map(|p| (p, p.tags.iter().any(|t| t == tag), state(p))).collect();
    peers.sort_by_key(|(p, tagged, state)| {
        let rank = match state {
            PeerState::Online => 0,
            PeerState::Unknown => 1,
            PeerState::Offline => 2,
        };
        (!tagged, rank, &p.name, &p.id)
    });

    // A host Shelbi already uses comes before any other spelling, since links,
    // windows and recents are kept by it: the project's own, the recents, then
    // what other projects call it.
    let used: Vec<&String> = hosts.machines.iter().chain(&hosts.recents).chain(file.hosts.keys()).collect();
    let aliases: Vec<&String> = hosts.aliases.iter().filter(|a| validate_host(a).is_ok()).take(MOST_CHECKED).collect();
    let is_used = |peer: &Peer| file.hosts.values().any(|h| h.peer == peer.id);
    let unnamed = peers.iter().map(|(p, ..)| *p).filter(|p| !is_used(p)).take(MOST_CHECKED);
    let names = unnamed.flat_map(|p| [&p.name, &p.dns_name]);
    let found = peers_of(used.iter().chain(&aliases).copied().chain(names).cloned().collect());

    let is = |host: &str, peer: &Peer| found.get(host).is_some_and(|id| *id == peer.id);
    // Past the ones that were checked, a name is as good as those were.
    let names_resolve = file.peers.iter().any(|p| is(&p.dns_name, p));
    let host_of = |peer: &Peer, checked: bool| -> Option<String> {
        let mut known = used.iter().chain(&aliases).copied();
        if let Some(host) = known.find(|host| is(host, peer)) {
            return Some(host.clone());
        }
        if let Some(name) = [&peer.name, &peer.dns_name].into_iter().find(|name| is(name, peer)) {
            return Some(name.clone());
        }
        if !checked && names_resolve {
            return Some(peer.dns_name.clone());
        }
        // MagicDNS is off, or SSH would go elsewhere for its name.
        peer.ips.iter().find(|ip| ip.is_ipv4()).or(peer.ips.first()).map(|ip| ip.to_string())
    };

    let mut unused = 0;
    let offered = peers.iter().filter_map(|(peer, tagged, state)| {
        unused += usize::from(!is_used(peer));
        let host = host_of(peer, unused <= MOST_CHECKED)?;
        let alias = host.rsplit('@').next().unwrap_or(&host);
        Some(TailnetPeer {
            name: peer.name.clone(),
            os: peer.os.clone(),
            alias: hosts.aliases.iter().any(|a| a == alias),
            added: hosts.machines.iter().any(|m| is(m, peer)),
            tagged: *tagged,
            state: *state,
            last_seen: peer.last_seen.filter(|_| *state == PeerState::Offline),
            host,
        })
    });
    offered.collect()
}

// Every one reads a `#!/bin/sh` stand-in for `tailscale`, which Windows can't
// start.
#[cfg(all(test, unix))]
mod tests;
