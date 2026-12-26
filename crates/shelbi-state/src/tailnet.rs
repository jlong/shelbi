//! What Tailscale says about the machines Shelbi uses, shared by every
//! process through one small file, `~/.shelbi/tailnet.json`.
//!
//! Whoever needs the status calls [`refresh_if_due`] or
//! [`refresh_if_older_than`]: they run `tailscale status --json` at most once
//! however many processes ask together, and publish what it said. Everyone
//! reads the file through a [`TailnetReader`], which parses it only when it
//! changed and ignores it once it's old. The file holds facts, never a
//! verdict on a machine: that is [`machine_state`]'s, which every surface asks.
//!
//! The facts about a host Shelbi connects to have two sources. A refresh works
//! out which tailnet machine it is (`hosts`) and writes what Tailscale says
//! about that one. Whoever gets an answer from it says so with
//! [`note_answer`].
//!
//! **Tailscale is optional, and people without it must not notice this
//! module.** With no CLI, or with `tailscale.enabled: false`, nothing runs and
//! there is no file (nor a lock file). Stopped, logged out, failing and
//! unreadable all read as "no Tailscale right now": every state is
//! [`PeerState::Unknown`], and the reason goes to the debug log only.
//!
//! **Reading the status never starts Tailscale.** On a Mac the CLI is the app,
//! and running it while the app is quit turns the VPN back on, so Shelbi asks
//! only when the app already answers (`cli::is_up`).
//!
//! **Two locks.** Every write holds `tailnet.lock`, and only for as long as it
//! takes to read the file, change the writer's own fields and replace it. The
//! run of `tailscale` itself, which can take its whole 5 second deadline, is
//! serialized by `tailnet-refresh.lock` instead, so a process that only wants
//! to note that a machine answered never waits for it.

mod cli;
mod hosts;
pub mod lease;
mod ping;
pub mod policy;
pub mod ssh;
mod state;
mod status;
// Every one runs a `#!/bin/sh` stub as `tailscale`, which Windows can't
// start; its own pieces are tested in `windows_tests`.
#[cfg(all(test, unix))]
mod tests;
#[cfg(all(test, windows))]
mod windows_tests;

use std::collections::{BTreeMap, BTreeSet};
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use chrono::{DateTime, TimeDelta, Utc};
use serde::{Deserialize, Serialize};
use shelbi_core::Result;

use crate::{acquire_file_lock, acquire_file_lock_deadline, atomic_write, shelbi_home};

pub use cli::find as find_cli;
pub use hosts::{hosts_in_use, ssh_aliases, RECENT_REMOTES_FILE};
use hosts::Routes;
pub use ping::{ping, Ping, Pong, PING_AGAIN};
pub use state::{ago, machine_state, FailedPart, Failure, MachineState, Offline, Unreachable};
pub use status::{Node, Status};

/// The file's format. A file with any other version is read as no file.
const VERSION: u32 = 1;
/// How often the status is read, while that is cheap.
pub const POLL: Duration = Duration::from_secs(20);
/// The longest a large tailnet stretches it to.
pub const SLOWEST_POLL: Duration = Duration::from_secs(120);
/// How often while Tailscale is stopped, logged out or failing.
pub const IDLE_POLL: Duration = Duration::from_secs(60);
/// How often to look for the CLI again while there isn't one.
pub const FIND_AGAIN: Duration = Duration::from_secs(300);
/// Failures in a row before polling slows to [`IDLE_POLL`].
const FAILURES_BEFORE_IDLE: u32 = 3;
/// The wait is at least this many times what the last read took, so reading
/// the status never costs more than about 1% of the time.
const READ_COST: u32 = 100;
/// How far ahead of the truth a `LastSeen` can be: at first Tailscale
/// gives it to the nearest ten minutes, and the exact time only later.
const LAST_SEEN_ROUNDING: TimeDelta = TimeDelta::minutes(5);
/// How far in the future a time may be and still be now: the clock was nudged,
/// not set back.
const CLOCK_NUDGE: TimeDelta = TimeDelta::seconds(5);
/// How often [`note_answer`] writes for a host that keeps answering.
const STAMP_EVERY: TimeDelta = TimeDelta::seconds(20);
/// How often the daemon tries a machine Tailscale says is offline anyway
/// ([`claim_real_attempts`]).
pub const REAL_ATTEMPT_EVERY: TimeDelta = TimeDelta::minutes(5);

/// Tailscale's own state, as far as Shelbi tells them apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Backend {
    Running,
    Stopped,
    NeedsLogin,
    /// The CLI failed, hung, or printed something unreadable.
    Failing,
    /// Any other state, such as starting up.
    #[serde(other)]
    Other,
}

impl Backend {
    fn from_tailscale(state: &str) -> Backend {
        match state {
            "Running" => Backend::Running,
            "Stopped" => Backend::Stopped,
            "NeedsLogin" => Backend::NeedsLogin,
            _ => Backend::Other,
        }
    }
}

/// What Tailscale says about a machine. Online means it is connected to
/// Tailscale's control plane, not that it answers.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PeerState {
    Online,
    Offline,
    #[default]
    #[serde(other)]
    Unknown,
}

/// `~/.shelbi/tailnet.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TailnetFile {
    version: u32,
    /// When Tailscale was last asked.
    pub checked_at: DateTime<Utc>,
    /// The polling interval in use, which freshness follows.
    pub every_secs: u64,
    pub backend: Backend,
    /// Failed runs in a row.
    #[serde(default, skip_serializing_if = "is_default")]
    pub failures: u32,
    /// What identifies the selected tailnet ([`Status::tailnet`]), or the last
    /// one while Tailscale doesn't say.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tailnet: Option<String>,
    /// The tailnet's own control server, once a link to approve a sign-in on
    /// it was asked about ([`ssh::ApprovalLink::read`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    control_server: Option<String>,
    /// This machine.
    #[serde(rename = "self", default, skip_serializing_if = "Option::is_none")]
    pub me: Option<Me>,
    /// The machines the picker could offer, by name. A host's peer isn't
    /// always here.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub peers: Vec<Peer>,
    /// The hosts Shelbi connects to that are tailnet machines, by the exact
    /// string it gives `ssh`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub hosts: BTreeMap<String, TailnetHost>,
    /// The last few minutes' pings, by [`Peer::id`].
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub pings: BTreeMap<String, Ping>,
    /// How `ssh` reaches every host in use, kept for the next refresh.
    #[serde(default, skip_serializing_if = "is_default")]
    routes: Routes,
    /// How `ssh` reaches the other hosts the picker looked at, kept for the
    /// next time it opens ([`peers_of`]).
    #[serde(default, skip_serializing_if = "is_default")]
    asked: Routes,
}

fn is_default<T: Default + PartialEq>(value: &T) -> bool {
    *value == T::default()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Me {
    pub name: String,
    /// Whether it receives the tailnet's updates. When not, every peer is
    /// unknown.
    pub online: bool,
}

/// A machine the picker could offer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Peer {
    pub id: String,
    pub name: String,
    pub dns_name: String,
    #[serde(default)]
    pub ips: Vec<IpAddr>,
    #[serde(default)]
    pub os: String,
    #[serde(default)]
    pub tailscale: PeerState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_seen: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    #[serde(default)]
    pub offers_ssh: bool,
}

/// A host Shelbi connects to that is a machine on the tailnet.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TailnetHost {
    /// The [`Node::id`] it is.
    pub peer: String,
    /// Where to ping it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ip: Option<IpAddr>,
    #[serde(default)]
    pub tailscale: PeerState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_seen: Option<DateTime<Utc>>,
    /// It's offline because its Tailscale key has expired.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub expired: bool,
    /// The name that reaches it now, when the host's own name is one the
    /// machine no longer has.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub renamed_to: Option<String>,
    /// When it last answered any Shelbi process.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_ssh_ok: Option<DateTime<Utc>>,
    /// When the daemon next tries it for real while it's offline.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_real_attempt: Option<DateTime<Utc>>,
    /// Its SSH config leads to another SSH server on the machine than
    /// Tailscale's, by a port or a host key name of its own.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub own_server: bool,
    /// Its Tailscale SSH server wants the sign-in approved in a browser. Kept
    /// until one works ([`ssh::waiting_approval`] says whether it still waits).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval: Option<ssh::Approval>,
}

impl TailnetHost {
    /// It answered later than Tailscale last saw it.
    fn answered_since_seen(&self) -> bool {
        self.last_ssh_ok.is_some_and(|ok| self.last_seen.is_none_or(|seen| ok > seen))
    }

    /// The daemon's next real attempt has come. A time further off than any
    /// wait was set by another clock.
    fn is_attempt_due(&self, now: DateTime<Utc>) -> bool {
        self.next_real_attempt.is_none_or(|at| at <= now || at > now + REAL_ATTEMPT_EVERY)
    }
}

impl TailnetFile {
    pub fn every(&self) -> Duration {
        Duration::from_secs(self.every_secs)
    }

    /// Whether it still says something about now: under three intervals old.
    /// One from the future (the clock was set back) doesn't.
    pub fn is_fresh(&self, now: DateTime<Utc>) -> bool {
        self.age(now).is_some_and(|age| age < self.every() * 3)
    }

    /// The tailnet machine `host` is has its Tailscale SSH server on, and
    /// `ssh` gets to it.
    pub fn offers_ssh(&self, host: &str) -> bool {
        let peer = self.hosts.get(host).filter(|h| !h.own_server).map(|h| h.peer.as_str());
        self.peers.iter().any(|p| p.offers_ssh && Some(p.id.as_str()) == peer)
    }

    /// How old it is, or `None` when its time is in the future. A clock being
    /// nudged by a few seconds isn't the future.
    fn age(&self, now: DateTime<Utc>) -> Option<Duration> {
        let age = now - self.checked_at;
        if age < -CLOCK_NUDGE {
            return None;
        }
        Some(age.to_std().unwrap_or_default())
    }

    /// The file after a reading of `status` that took `took`, with the hosts
    /// `routes` found on the tailnet: Tailscale's fields replaced, and what
    /// Shelbi itself learned about a host kept while it's the same machine.
    fn after(
        prev: Option<&TailnetFile>,
        status: &Status,
        routes: Routes,
        now: DateTime<Utc>,
        took: Duration,
    ) -> TailnetFile {
        let every = match status.backend {
            Backend::Running => (took * READ_COST).clamp(POLL, SLOWEST_POLL),
            _ => IDLE_POLL,
        };
        let last_seen = |node: &Node, state: PeerState| {
            let raw = node.last_seen.filter(|_| state == PeerState::Offline)?;
            let before = prev.and_then(|f| Some((f.checked_at, f.offline_since(&node.id)?)));
            Some(settle_last_seen(raw, now, before))
        };
        let mine = status.me.as_ref().map(|me| me.id.as_str());
        let trusted = status.is_trusted();
        let tailnet = status.tailnet.clone().or_else(|| prev?.tailnet.clone());
        TailnetFile {
            version: VERSION,
            checked_at: now,
            every_secs: every.as_secs(),
            backend: status.backend,
            failures: 0,
            // Another tailnet can have another one.
            control_server: prev.filter(|f| f.tailnet == tailnet).and_then(|f| f.control_server.clone()),
            tailnet,
            me: status.me.as_ref().map(|me| Me { name: me.name().to_string(), online: trusted }),
            peers: status
                .peers
                .iter()
                .filter(|p| status.backend == Backend::Running && p.is_offerable() && Some(p.id.as_str()) != mine)
                .map(|p| {
                    let state = status.state_of(p);
                    Peer {
                        id: p.id.clone(),
                        name: p.name().to_string(),
                        dns_name: p.dns_name.clone(),
                        ips: p.ips.clone(),
                        os: p.os.clone(),
                        tailscale: state,
                        last_seen: last_seen(p, state),
                        tags: p.tags.clone(),
                        offers_ssh: p.offers_ssh(),
                    }
                })
                .collect(),
            hosts: routes
                .hosts
                .iter()
                .filter_map(|(host, route)| {
                    let peer = route.peer.clone()?;
                    let was = prev.and_then(|f| f.hosts.get(host)).filter(|was| was.peer == peer);
                    let node = status.peer(&peer);
                    let state = node.map(|n| status.state_of(n)).unwrap_or_default();
                    let host_now = TailnetHost {
                        ip: node.and_then(|n| ping::ping_address(&n.ips)),
                        tailscale: state,
                        last_seen: node.and_then(|n| last_seen(n, state)),
                        expired: state == PeerState::Offline && node.is_some_and(|n| n.expired),
                        renamed_to: node.and_then(|n| route.renamed_to(n)),
                        last_ssh_ok: was.and_then(|h| h.last_ssh_ok),
                        next_real_attempt: was.and_then(|h| h.next_real_attempt),
                        own_server: route.own_server,
                        approval: was.and_then(|h| h.approval.clone()),
                        peer,
                    };
                    Some((host.clone(), host_now))
                })
                .collect(),
            pings: prev.map(|f| f.recent_pings(now)).unwrap_or_default(),
            routes,
            asked: prev.map(|f| f.asked.clone()).unwrap_or_default(),
        }
    }

    /// The file after a failed run: nothing known about any machine, and the
    /// hosts' mapping and Shelbi's own evidence kept.
    fn after_failure(prev: Option<&TailnetFile>, routes: Routes, now: DateTime<Utc>) -> TailnetFile {
        let failures = prev.map_or(0, |f| f.failures).saturating_add(1);
        let every = if failures < FAILURES_BEFORE_IDLE { POLL } else { IDLE_POLL };
        let mut hosts = prev.map(|f| f.hosts.clone()).unwrap_or_default();
        for host in hosts.values_mut() {
            (host.tailscale, host.last_seen, host.expired) = (PeerState::Unknown, None, false);
        }
        TailnetFile {
            version: VERSION,
            checked_at: now,
            every_secs: every.as_secs(),
            backend: Backend::Failing,
            failures,
            tailnet: prev.and_then(|f| f.tailnet.clone()),
            control_server: prev.and_then(|f| f.control_server.clone()),
            me: None,
            peers: Vec::new(),
            hosts,
            pings: prev.map(|f| f.recent_pings(now)).unwrap_or_default(),
            routes,
            asked: prev.map(|f| f.asked.clone()).unwrap_or_default(),
        }
    }

    /// Whether a refresh has looked for `host` on the tailnet. Until one has,
    /// its absence from `hosts` says nothing.
    pub fn looked_for(&self, host: &str) -> bool {
        self.routes.hosts.contains_key(host)
    }

    /// That the machine `host` is, in use or only asked about, is offline.
    fn offline(&self, host: &str, now: DateTime<Utc>) -> Option<Offline> {
        if self.hosts.contains_key(host) {
            return match machine_state(Some(self), host, None, now) {
                MachineState::Offline(offline) => Some(offline),
                _ => None,
            };
        }
        let id = self.asked.hosts.get(host).filter(|_| self.is_fresh(now))?.peer.as_ref()?;
        let peer = self.peers.iter().find(|p| p.id == *id && p.tailscale == PeerState::Offline)?;
        Some(Offline { last_seen: peer.last_seen, expired: false })
    }

    /// Since when this file says the peer `id` is offline.
    fn offline_since(&self, id: &str) -> Option<DateTime<Utc>> {
        let peers = self.peers.iter().filter(|p| p.id == id).map(|p| (p.tailscale, p.last_seen));
        let hosts = self.hosts.values().filter(|h| h.peer == id).map(|h| (h.tailscale, h.last_seen));
        peers.chain(hosts).find_map(|(state, seen)| seen.filter(|_| state == PeerState::Offline))
    }
}

/// When a machine that is offline `now` was really last seen. At first
/// Tailscale rounds the time to the nearest ten minutes, so for a machine that
/// just dropped `raw` can be in the future, and anything it answered since would look older
/// than that. So the time is never past the first check that found it offline
/// (`before`: when the last check was, and what it settled on), unless it has
/// been seen again since.
fn settle_last_seen(
    raw: DateTime<Utc>,
    now: DateTime<Utc>,
    before: Option<(DateTime<Utc>, DateTime<Utc>)>,
) -> DateTime<Utc> {
    match before {
        Some((checked_at, settled)) if raw <= checked_at + LAST_SEEN_ROUNDING => settled.min(raw),
        _ => raw.min(now),
    }
}

// ---------------------------------------------------------------------------
// The file

fn file_path() -> Result<PathBuf> {
    Ok(shelbi_home()?.join("tailnet.json"))
}

/// The file as it is, however old. A missing, broken or other version's file
/// is no file.
fn load(path: &Path) -> Option<TailnetFile> {
    let bytes = std::fs::read(path).ok()?;
    let file: TailnetFile = serde_json::from_slice(&bytes)
        .map_err(|e| tracing::debug!("{} doesn't read: {e}", path.display()))
        .ok()?;
    (file.version == VERSION).then_some(file)
}

/// Replace the file with what `change` makes of it, under the lock every
/// writer takes. `None` leaves it alone.
fn rewrite(change: impl FnOnce(Option<&TailnetFile>) -> Option<TailnetFile>) -> Result<Option<TailnetFile>> {
    let path = file_path()?;
    let _lock = acquire_file_lock(&path.with_extension("lock"))?;
    let next = change(load(&path).as_ref());
    if let Some(next) = &next {
        let json = serde_json::to_vec_pretty(next).map_err(|e| shelbi_core::Error::Other(e.to_string()))?;
        atomic_write(&path, &json)?;
    }
    Ok(next)
}

/// Delete the file, when there is one: Tailscale is off or gone.
fn remove() -> Result<()> {
    let path = file_path()?;
    if path.exists() {
        let _lock = acquire_file_lock(&path.with_extension("lock"))?;
        let _ = std::fs::remove_file(&path);
    }
    Ok(())
}

/// What the user's settings let Shelbi do with Tailscale.
#[derive(Debug, Clone, Copy, Default)]
struct Allowed {
    /// "Use Tailscale for machine status".
    status: bool,
    /// "Connect with Tailscale SSH", which is off while that one is.
    ssh: bool,
}

/// A config that doesn't read might say no, so it means no.
fn allowed() -> Allowed {
    let read = |c: crate::UserConfig| Allowed { status: c.tailscale.enabled(), ssh: c.tailscale.ssh() };
    crate::load_user_config().map(read).unwrap_or_default()
}

/// Whether Shelbi may run `tailscale`.
fn is_enabled() -> bool {
    allowed().status
}

/// The file for one long-lived reader, such as a window that looks at it on
/// every tick. It's parsed again only when it changed.
#[derive(Debug, Default)]
pub struct TailnetReader {
    config: Watched<Allowed>,
    file: Watched<Option<Arc<TailnetFile>>>,
}

impl TailnetReader {
    /// What Tailscale says now, or `None` without Tailscale, with the setting
    /// off, or when the last reading is too old to mean anything.
    pub fn read(&mut self) -> Option<Arc<TailnetFile>> {
        self.read_at(Utc::now())
    }

    /// [`read`](Self::read) for a caller that keeps its own clock.
    pub fn read_at(&mut self, now: DateTime<Utc>) -> Option<Arc<TailnetFile>> {
        self.read_any_age().filter(|file| file.is_fresh(now))
    }

    /// The last reading, however old, unless the setting is off. For what was
    /// true then: [`read`](Self::read) says what is true now.
    pub fn read_any_age(&mut self) -> Option<Arc<TailnetFile>> {
        if !self.is_enabled() {
            return None;
        }
        self.file.get(&file_path().ok()?, |path| load(path).map(Arc::new)).clone()
    }

    /// Whether Shelbi may run `tailscale` ("Use Tailscale for machine
    /// status"). Looks at the config's time only, until it changes.
    pub fn is_enabled(&mut self) -> bool {
        self.allowed().status
    }

    /// Whether "Connect with Tailscale SSH" is on.
    fn ssh(&mut self) -> bool {
        self.allowed().ssh
    }

    fn allowed(&mut self) -> Allowed {
        crate::user_config_path().map(|path| *self.config.get(&path, |_| allowed())).unwrap_or_default()
    }
}

/// [`TailnetReader::read`] for a process that reads once.
pub fn read() -> Option<Arc<TailnetFile>> {
    TailnetReader::default().read()
}

/// Which of the machines in [`TailnetFile::peers`] each of `hosts` is, by
/// [`Peer::id`]: where `ssh` connects for it, as for a host in use, and only
/// when that resolves now. The ones that aren't any of them are left out.
///
/// For the picker. It blocks for a few seconds at worst, asking `ssh` and the
/// resolver what the last time didn't already settle.
pub fn peers_of(hosts: BTreeSet<String>) -> BTreeMap<String, String> {
    let Some(file) = read() else {
        return BTreeMap::new();
    };
    let (found, asked) = hosts::peers_of(&file, hosts, hosts::config_stamp(), Utc::now(), &hosts::Ask::FOR_PICKER);
    if asked != file.asked {
        let kept = rewrite(|file| {
            // Gone, or another tailnet's by now: there's nothing to keep it in.
            let mut file = file.filter(|f| f.tailnet == asked.tailnet)?.clone();
            file.asked = asked;
            Some(file)
        });
        if let Err(e) = kept {
            tracing::debug!("where ssh connects for the picker's hosts couldn't be saved: {e}");
        }
    }
    found
}

/// `project`'s machines that are offline ([`MachineState::Offline`]), by name.
/// It runs nothing and opens no connection, so a tick can call it. Empty
/// without Tailscale.
pub fn offline_machines(project: &shelbi_core::Project) -> BTreeMap<String, Offline> {
    let hosts = project.machines.iter().filter_map(|m| match m.host() {
        shelbi_core::Host::Ssh { host } => Some((m.name.clone(), host)),
        shelbi_core::Host::Local => None,
    });
    let hosts: Vec<(String, String)> = hosts.collect();
    if hosts.is_empty() {
        return BTreeMap::new();
    }
    let now = Utc::now();
    let file = with_reader(|reader| reader.read_at(now));
    let state = |host: &str| machine_state(file.as_deref(), host, None, now);
    let offline = hosts.into_iter().filter_map(|(name, host)| match state(&host) {
        MachineState::Offline(offline) => Some((name, offline)),
        _ => None,
    });
    offline.collect()
}

/// [`machine_state`] of the machine `host` is, from the file as it is now.
/// `None` for this computer.
pub fn host_state(host: &shelbi_core::Host, failure: Option<Failure>) -> Option<MachineState> {
    let shelbi_core::Host::Ssh { host } = host else { return None };
    let now = Utc::now();
    let file = with_reader(|reader| reader.read_at(now));
    Some(machine_state(file.as_deref(), host, failure, now))
}

/// What to say before the error of a connection to `host` that just failed, when
/// Tailscale says the machine is offline: "devbox is offline · last seen 2h
/// ago." It only looks at the file, so any thread can call it. A host that isn't
/// in use yet counts once a picker has asked about it ([`peers_of`]). `None`
/// without Tailscale.
pub fn offline_line(host: &str, name: &str) -> Option<String> {
    let now = Utc::now();
    let file = with_reader(|reader| reader.read_at(now))?;
    file.offline(host, now).map(|offline| format!("{}.", offline.sentence(name, now)))
}

/// What the last ping of `host` adds to `failure`, as sentences about `name`,
/// while that still counts ([`TailnetFile::last_ping`]). It only looks at the
/// file. `None` without Tailscale.
pub fn last_diagnosis(host: &str, name: &str, failure: &Failure) -> Option<String> {
    let now = Utc::now();
    let file = with_reader(|reader| reader.read_at(now))?;
    file.last_ping(host, now)?.explain(name, failure)
}

/// The OS of the machine `host` is, as Tailscale names it (`linux`, `macOS`),
/// when it says.
pub fn os_of(host: &str) -> Option<String> {
    let file = with_reader(TailnetReader::read)?;
    let id = &file.hosts.get(host)?.peer;
    file.peers.iter().find(|p| p.id == *id).map(|p| p.os.clone()).filter(|os| !os.is_empty())
}

/// This process's own reader, so asking again costs two looks at a file's time.
fn with_reader<T>(read: impl FnOnce(&mut TailnetReader) -> T) -> T {
    static READER: Mutex<Option<TailnetReader>> = Mutex::new(None);
    let mut reader = READER.lock().unwrap_or_else(|e| e.into_inner());
    read(reader.get_or_insert_default())
}

/// Note that `host`, the exact string given to `ssh`, just answered: a command
/// ran there, or a relay replied (one that is merely open doesn't count). Every
/// process then knows it's reachable, whatever Tailscale says.
///
/// Call it on every answer. Without Tailscale, or for a host that isn't a
/// tailnet machine, it looks at two files' times and does nothing, and a host
/// that keeps answering is written every 20 seconds at most.
pub fn note_answer(host: &str) {
    note_answer_at(host, Utc::now());
}

/// [`note_answer`] for an answer that came at `now`: heard a moment ago, or
/// by a caller that keeps its own clock.
pub fn note_answer_at(host: &str, now: DateTime<Utc>) {
    // Even an old file: whoever refreshes it next keeps the answer.
    let file = with_reader(TailnetReader::read_any_age);
    let is_news = |file: &TailnetFile| file.hosts.get(host).is_some_and(|h| is_news(h, now));
    if !file.is_some_and(|f| is_news(&f)) {
        return;
    }
    let noted = rewrite(|file| {
        // Another process may have noted it, or a refresh dropped the host.
        let mut file = file.filter(|f| is_news(f))?.clone();
        file.hosts.get_mut(host)?.last_ssh_ok = Some(now);
        Some(file)
    });
    if let Err(e) = noted {
        tracing::debug!("{host} answered, and that couldn't be saved: {e}");
    }
}

/// Whether an answer at `now` is worth writing down. One that outdates
/// Tailscale's "offline" always is, or the machine would read as offline until
/// the next.
fn is_news(host: &TailnetHost, now: DateTime<Utc>) -> bool {
    let recent = host.last_ssh_ok.is_some_and(|ok| now - ok < STAMP_EVERY && ok - now <= CLOCK_NUDGE);
    !(recent && host.answered_since_seen())
}

/// The hosts that are offline and due one real SSH attempt at `now`, in case
/// Tailscale is wrong about them: a machine that lost only its route to
/// Tailscale's servers reads as offline and still answers.
///
/// **For the daemon only.** Each is put off for [`REAL_ATTEMPT_EVERY`] before
/// this returns, so a daemon that restarts in the middle doesn't try again. A
/// machine that just went offline is due at once. One that answers is the
/// caller's to note ([`note_answer`]).
pub fn claim_real_attempts(now: DateTime<Utc>) -> Vec<String> {
    let due = |file: &TailnetFile| -> Vec<String> {
        let offline = |host: &str| matches!(machine_state(Some(file), host, None, now), MachineState::Offline(_));
        let hosts = file.hosts.iter().filter(|(host, is)| is.is_attempt_due(now) && offline(host));
        hosts.map(|(host, _)| host.clone()).collect()
    };
    // Most of the time nothing is, and nothing has to be locked to know it.
    if TailnetReader::default().read_at(now).is_none_or(|file| due(&file).is_empty()) {
        return Vec::new();
    }
    let mut claimed = Vec::new();
    let written = rewrite(|file| {
        let mut file = file?.clone();
        claimed = due(&file);
        for host in &claimed {
            file.hosts.get_mut(host)?.next_real_attempt = Some(now + REAL_ATTEMPT_EVERY);
        }
        (!claimed.is_empty()).then_some(file)
    });
    match written {
        Ok(_) => claimed,
        Err(e) => {
            tracing::debug!("the next try of an offline machine couldn't be saved: {e}");
            Vec::new()
        }
    }
}

/// What a file parsed to, kept until the file changes. Writers replace the
/// file, so a change always shows in its identity or its time.
#[derive(Debug, Default)]
struct Watched<T> {
    seen: Option<(Option<Stamp>, T)>,
    parses: u32,
}

/// A file's identity, size and time. A change shows in one of them.
type Stamp = (u64, u64, Option<SystemTime>);

fn stamp(path: &Path) -> Option<Stamp> {
    std::fs::metadata(path).ok().map(|m| (identity(&m), m.len(), m.modified().ok()))
}

#[cfg(unix)]
fn identity(m: &std::fs::Metadata) -> u64 {
    use std::os::unix::fs::MetadataExt;
    m.ino()
}

/// Stable std has no file index on Windows; a replaced file shows in its
/// time (NTFS keeps it to 100ns) or its size.
#[cfg(windows)]
fn identity(_: &std::fs::Metadata) -> u64 {
    0
}

impl<T> Watched<T> {
    fn get(&mut self, path: &Path, parse: impl FnOnce(&Path) -> T) -> &T {
        // Taken before the parse: a change during it is seen on the next call.
        let stamp = stamp(path);
        if self.seen.as_ref().is_none_or(|(was, _)| *was != stamp) {
            self.parses += 1;
            self.seen = Some((stamp, parse(path)));
        }
        &self.seen.as_ref().expect("just set").1
    }
}

// ---------------------------------------------------------------------------
// Refreshing

/// What a refresh found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refresh {
    /// `tailscale.enabled` is off. Nothing ran.
    Off,
    /// There's no `tailscale` here. Nothing ran. Look again after
    /// [`FIND_AGAIN`], or when the user opens something that needs it.
    NotFound,
    /// The file was recent enough, or another process just refreshed it.
    /// Nothing ran.
    Recent(TailnetFile),
    /// `tailscale` ran, and this is what the file says now. A failed run is
    /// here too, as [`Backend::Failing`].
    Ran(TailnetFile),
}

impl Refresh {
    /// How long a poller waits before its next call.
    pub fn wait(&self) -> Duration {
        match self {
            // The daemon looks at the setting this often.
            Refresh::Off => Duration::from_secs(5),
            Refresh::NotFound => FIND_AGAIN,
            Refresh::Recent(file) | Refresh::Ran(file) => file.every(),
        }
    }
}

/// Read Tailscale's status if the file is older than its own interval: what a
/// poller calls. Blocks for as long as `tailscale` runs, and now and then for a
/// few seconds of asking where `ssh` connects, so never call it from a UI
/// thread.
pub fn refresh_if_due() -> Result<Refresh> {
    refresh(None, false, read_status)
}

/// Read Tailscale's status if the file is `max_age` old: what opening a picker
/// calls. Blocks like [`refresh_if_due`].
pub fn refresh_if_older_than(max_age: Duration) -> Result<Refresh> {
    refresh(Some(max_age), false, read_status)
}

/// Read Tailscale's status now, and work out every host again: this machine
/// was asleep, and may be on another network. Blocks like [`refresh_if_due`].
pub fn refresh_after_wake() -> Result<Refresh> {
    refresh(Some(Duration::ZERO), true, read_status)
}

/// Tailscale's whole view right now, for what `tailnet.json` doesn't keep, such
/// as who owns a machine. `None` without Tailscale, with the setting off, and
/// while it can't say. Blocks for as long as `tailscale` runs.
pub fn status_now() -> Option<Status> {
    let cli = is_enabled().then(find_cli)??;
    let status = read_status(&cli).map_err(|why| tracing::debug!("no Tailscale right now: {why}"));
    status.ok().filter(Status::is_trusted)
}

/// The control server of this machine's tailnet, unless asking would start
/// Tailscale. `None` too with the setting off. Blocks for as long as
/// `tailscale` runs.
fn control_server_now() -> Option<String> {
    let cli = is_enabled().then(find_cli)??;
    cli::is_up(&cli).then(|| cli::control_server(&cli))?
}

/// Ask Tailscale, unless asking would start it.
fn read_status(cli: &Path) -> std::result::Result<Status, String> {
    if !cli::is_up(cli) {
        return Ok(Status::not_running());
    }
    Status::parse(&cli::status_json(cli).map_err(|e| format!("tailscale {e}"))?)
}

/// The hosts' routes on `status`'s tailnet. They stay as they are while
/// Tailscale can't say who is on it, so nothing is asked for nothing.
fn route_hosts(routes: Routes, status: &Status, now: DateTime<Utc>) -> Routes {
    if !status.is_trusted() {
        return routes;
    }
    routes.refreshed(hosts_in_use(), status, hosts::config_stamp(), now, &hosts::Ask::REAL)
}

fn refresh(
    max_age: Option<Duration>,
    woke: bool,
    read_status: impl FnOnce(&Path) -> std::result::Result<Status, String>,
) -> Result<Refresh> {
    if !is_enabled() {
        remove()?;
        return Ok(Refresh::Off);
    }
    let Some(cli) = find_cli() else {
        remove()?;
        return Ok(Refresh::NotFound);
    };
    let path = file_path()?;
    let asked_at = Utc::now();
    let recent = || {
        load(&path).filter(|file| {
            // One written since the call is the answer, whatever its age.
            file.checked_at >= asked_at
                || file.age(Utc::now()).is_some_and(|age| age < max_age.unwrap_or(file.every()))
        })
    };
    if let Some(file) = recent() {
        return Ok(Refresh::Recent(file));
    }
    // Whoever has it is asking Tailscale, then `ssh` and the resolver, each
    // with a deadline (two of them for many hosts).
    let patience = Instant::now() + cli::DEADLINE + hosts::DEADLINE * 4 + Duration::from_secs(2);
    let lock = acquire_file_lock_deadline(&path.with_file_name("tailnet-refresh.lock"), Some(patience), &|| false)?;
    if let Some(file) = recent() {
        return Ok(Refresh::Recent(file));
    }
    if lock.is_none() {
        return Err(shelbi_core::Error::Other("another process is still reading Tailscale's status".into()));
    }

    let started = Instant::now();
    let status = read_status(&cli);
    let (took, now) = (started.elapsed(), Utc::now());
    // Only a refresh writes the routes, and this is the only one running.
    let mut routes = load(&path).map(|f| f.routes).unwrap_or_default();
    if woke {
        routes.expire();
    }
    if let Ok(status) = &status {
        routes = route_hosts(routes, status, now);
    }
    // It may have been turned off while that ran.
    if !is_enabled() {
        remove()?;
        return Ok(Refresh::Off);
    }
    // Before anyone can read that a machine offers Tailscale SSH.
    if let Some(Err(e)) = status.as_ref().ok().map(ssh::save_known_hosts) {
        tracing::debug!("the tailnet's host keys couldn't be saved: {e}");
    }
    let file = rewrite(|prev| {
        Some(match &status {
            Ok(status) => TailnetFile::after(prev, status, routes, now, took),
            Err(why) => {
                tracing::debug!("no Tailscale right now: {why}");
                TailnetFile::after_failure(prev, routes, now)
            }
        })
        .map(|mut file| {
            if woke {
                file.asked.expire();
            }
            file
        })
    })?;
    Ok(Refresh::Ran(file.expect("a refresh always writes")))
}
