//! Which machines Shelbi signs in to with Tailscale SSH:
//! `~/.shelbi/tailscale-ssh.json`, on this computer for every project.
//!
//! ```json
//! {
//!   "devbox":  { "use": "on", "peer": "nA1", "connected_with": "tailscale",
//!                "host_name": "devbox.tail0000.ts.net" },
//!   "ohmacky": { "use": "on", "peer": "nC3", "connected_with": "plain",
//!                "turned_on_by_shelbi": "2026-12-16T15:00:00Z" },
//!   "mac2":    { "peer": "nB2",
//!                "cannot_serve": { "why": "app", "checked": "2026-12-16T15:02:00Z" } }
//! }
//! ```
//!
//! **`use` is the choice, `connected_with` is what connections use now**
//! ([`in_force`]). They differ while a machine is busy, because a change drops
//! the connection its workers report over. [`next`] says what is left to do
//! about it, and whoever does it calls [`set_connection`]: the daemon, or with
//! none running, whoever made the choice.
//!
//! Every `ssh` goes by `connected_with` and the name recorded with it, never by
//! what Tailscale says right now. So all the commands that share a connection
//! agree on it, and one in use survives Tailscale stopping or being turned off.
//!
//! The file is keyed by the exact string given to `ssh`. A choice also counts
//! for every other name of the same tailnet machine. Every update takes a lock
//! and reads the file again first. A missing or broken file means automatic,
//! and plain SSH, for every machine.

use std::collections::{BTreeMap, BTreeSet};
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use chrono::{DateTime, TimeDelta, Utc};
use serde::{Deserialize, Serialize};
use shelbi_core::Result;

use super::status::{Node, Status};
use super::{hosts, with_reader, Backend, Peer, PeerState, TailnetFile, TailnetReader, Watched, FAILURES_BEFORE_IDLE};
use crate::{acquire_file_lock, atomic_write, shelbi_home};

/// The user's choice for one machine. None is automatic: the global switch,
/// "Connect with Tailscale SSH", decides.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Use {
    On,
    Off,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum With {
    Tailscale,
    Plain,
}

/// One machine's entry.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SshMachine {
    #[serde(rename = "use", default, skip_serializing_if = "Option::is_none")]
    pub choice: Option<Use>,
    /// The [`Peer::id`] it is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peer: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    connected_with: Option<With>,
    /// Where `ssh` connects while that is Tailscale. The shared connection's
    /// path depends on it, so it only changes when the connection does.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    host_name: Option<String>,
    /// Its connection was replaced under running workers, which can't report
    /// back over the new one. Cleared once none is left.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub cut_off: bool,
    /// When Shelbi turned its Tailscale SSH server on, while that stands.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    turned_on_by_shelbi: Option<DateTime<Utc>>,
    /// Why it can't have one, as found when the user last asked for it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cannot_serve: Option<CannotServe>,
    /// Whatever else is kept about it.
    #[serde(flatten)]
    pub other: serde_json::Map<String, serde_json::Value>,
}

/// A machine that can't be a Tailscale SSH server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CannotServe {
    pub why: WhyNot,
    pub checked: DateTime<Utc>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum WhyNot {
    /// It uses one of the Tailscale apps for the Mac.
    App,
    /// Tailscale doesn't support it there, such as on a Synology or QNAP NAS.
    #[serde(other)]
    Unsupported,
}

impl SshMachine {
    pub fn connection(&self) -> Connection {
        match (self.connected_with, &self.host_name) {
            (Some(With::Tailscale), Some(name)) => Connection::Tailscale { host_name: name.clone() },
            _ => Connection::Plain,
        }
    }
}

/// Every machine that has an entry, by the string given to `ssh`.
pub type SshMachines = BTreeMap<String, SshMachine>;

/// How `ssh` signs in to a machine.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Connection {
    /// With the user's SSH keys, exactly as without Tailscale.
    #[default]
    Plain,
    /// With the tailnet identity, at this address.
    Tailscale { host_name: String },
}

impl Connection {
    pub fn is_tailscale(&self) -> bool {
        matches!(self, Connection::Tailscale { .. })
    }
}

// ---------------------------------------------------------------------------
// The file

fn file_path() -> Result<PathBuf> {
    Ok(shelbi_home()?.join("tailscale-ssh.json"))
}

/// The file as it is. An entry that doesn't read is left out.
fn load(path: &Path) -> SshMachines {
    let Ok(bytes) = std::fs::read(path) else {
        return SshMachines::new();
    };
    let entries: BTreeMap<String, serde_json::Value> = serde_json::from_slice(&bytes)
        .map_err(|e| tracing::debug!("{} doesn't read: {e}", path.display()))
        .unwrap_or_default();
    entries.into_iter().filter_map(|(host, entry)| Some((host, serde_json::from_value(entry).ok()?))).collect()
}

/// Every entry. It's parsed again only when the file changed.
pub fn machines() -> Arc<SshMachines> {
    static FILE: Mutex<Option<Watched<Arc<SshMachines>>>> = Mutex::new(None);
    let Ok(path) = file_path() else {
        return Arc::default();
    };
    let mut file = FILE.lock().unwrap_or_else(|e| e.into_inner());
    file.get_or_insert_default().get(&path, |path| Arc::new(load(path))).clone()
}

/// Change the file under its lock, starting from what it says then. An entry
/// with nothing in it is dropped, and no file is made for none.
pub fn update(change: impl FnOnce(&mut SshMachines)) -> Result<()> {
    let path = file_path()?;
    let _lock = acquire_file_lock(&path.with_extension("lock"))?;
    let before = load(&path);
    let mut now = before.clone();
    change(&mut now);
    now.retain(|_, machine| *machine != SshMachine::default());
    if now == before {
        return Ok(());
    }
    let json = serde_json::to_vec_pretty(&now).map_err(|e| shelbi_core::Error::Other(e.to_string()))?;
    atomic_write(&path, &json)
}

// ---------------------------------------------------------------------------
// What is chosen, and what is in force

/// How every `ssh` to `host` signs in now.
pub fn in_force(host: &str) -> Connection {
    machines().get(host).map(SshMachine::connection).unwrap_or_default()
}

/// The tailnet machine `host` is, as far as either file says.
fn peer_of(host: &str, machines: &SshMachines, tailnet: Option<&TailnetFile>) -> Option<String> {
    let known = tailnet.and_then(|file| file.hosts.get(host)).map(|h| h.peer.clone());
    known.or_else(|| machines.get(host)?.peer.clone())
}

fn last_reading() -> Option<Arc<TailnetFile>> {
    with_reader(TailnetReader::read_any_age)
}

/// Whether two SSH hosts are one machine: the same string, or two names of one
/// tailnet machine.
pub fn is_same_machine(a: &str, b: &str) -> bool {
    if a == b {
        return true;
    }
    let (machines, tailnet) = (machines(), last_reading());
    let peer = |host| peer_of(host, &machines, tailnet.as_deref());
    peer(a).is_some_and(|a| peer(b) == Some(a))
}

/// The choice for `host`: its own, or the one made for another name of the same
/// machine.
pub fn choice(host: &str) -> Option<Use> {
    let tailnet = last_reading();
    choice_in(host, &machines(), tailnet.as_deref())
}

fn choice_in(host: &str, machines: &SshMachines, tailnet: Option<&TailnetFile>) -> Option<Use> {
    if let Some(own) = machines.get(host).and_then(|m| m.choice) {
        return Some(own);
    }
    let peer = peer_of(host, machines, tailnet)?;
    machines.values().filter(|m| m.peer.as_ref() == Some(&peer)).find_map(|m| m.choice)
}

/// Save the choice for the machine `host` is (`None`: automatic), in place of
/// one made under another of its names. It changes no connection.
pub fn set_choice(host: &str, choice: Option<Use>) -> Result<()> {
    let tailnet = last_reading();
    update(|machines| {
        let peer = peer_of(host, machines, tailnet.as_deref());
        for machine in machines.values_mut().filter(|m| peer.is_some() && m.peer == peer) {
            machine.choice = None;
        }
        // With nothing chosen and nothing connected, there's nothing to keep.
        if choice.is_some() || machines.contains_key(host) {
            let machine = machines.entry(host.to_string()).or_default();
            (machine.choice, machine.peer) = (choice, peer);
        }
    })
}

/// Record how connections to `host` sign in from now on. Only for whoever
/// replaces the shared connection with it. `cut_off` when workers were running.
pub fn set_connection(host: &str, to: &Connection, cut_off: bool) -> Result<()> {
    let tailnet = last_reading();
    update(|machines| {
        let peer = peer_of(host, machines, tailnet.as_deref());
        let machine = machines.entry(host.to_string()).or_default();
        (machine.connected_with, machine.host_name) = match to {
            Connection::Plain => (Some(With::Plain), None),
            Connection::Tailscale { host_name } => (Some(With::Tailscale), Some(host_name.clone())),
        };
        (machine.peer, machine.cut_off) = (peer, cut_off);
    })
}

/// No worker that was running when `host`'s connection was replaced is left.
pub fn clear_cut_off(host: &str) -> Result<()> {
    update(|machines| {
        if let Some(machine) = machines.get_mut(host) {
            machine.cut_off = false;
        }
    })
}

/// What `read` finds in the entry of `host`, or in that of another name of the
/// same machine.
fn find<T>(host: &str, read: impl Fn(&SshMachine) -> Option<T>) -> Option<T> {
    let (machines, tailnet) = (machines(), last_reading());
    if let Some(own) = machines.get(host).and_then(&read) {
        return Some(own);
    }
    let peer = peer_of(host, &machines, tailnet.as_deref())?;
    machines.values().filter(|m| m.peer.as_ref() == Some(&peer)).find_map(read)
}

/// When Shelbi turned the machine's Tailscale SSH server on. Only then does it
/// offer to turn it off.
pub fn turned_on_by_shelbi(host: &str) -> Option<DateTime<Utc>> {
    find(host, |m| m.turned_on_by_shelbi)
}

/// Why the machine can't have a Tailscale SSH server, as far as anyone asked.
/// Nothing once it has one after all.
pub fn cannot_serve(host: &str) -> Option<CannotServe> {
    let offers = last_reading().is_some_and(|file| file.offers_ssh(host));
    find(host, |m| m.cannot_serve.clone()).filter(|_| !offers)
}

/// Record that Shelbi just turned the machine's Tailscale SSH server `on`, or
/// off again. On, connections to it use that. Off, it's back to the global
/// switch, so that nothing is left of the change.
pub fn note_turned(host: &str, on: bool) -> Result<()> {
    set_choice(host, on.then_some(Use::On))?;
    change_entry(host, |m| {
        m.turned_on_by_shelbi = on.then(Utc::now);
        m.cannot_serve = None;
    })
}

/// Record that the machine can't have a Tailscale SSH server.
pub fn note_cannot_serve(host: &str, why: WhyNot) -> Result<()> {
    change_entry(host, |m| m.cannot_serve = Some(CannotServe { why, checked: Utc::now() }))
}

/// Change the entry of `host`, and every other one for the same machine.
fn change_entry(host: &str, change: impl Fn(&mut SshMachine)) -> Result<()> {
    let tailnet = last_reading();
    update(|machines| {
        let peer = peer_of(host, machines, tailnet.as_deref());
        machines.entry(host.to_string()).or_default().peer = peer.clone();
        let is_it = |(name, m): &(&String, &mut SshMachine)| *name == host || (peer.is_some() && m.peer == peer);
        machines.iter_mut().filter(is_it).for_each(|(_, m)| change(m));
    })
}

/// Held by whoever changes how Shelbi connects to a machine, or the machine's
/// own Tailscale SSH server, for as long as that takes.
#[must_use = "another process can change it as soon as this is dropped"]
#[derive(Debug)]
pub struct ChangeLock(#[allow(dead_code)] crate::FileLockGuard);

/// The [`ChangeLock`] of the machine `host` is, whichever of its names that is.
/// `None` while someone else has it.
pub fn try_lock_change(host: &str) -> Result<Option<ChangeLock>> {
    let peer = peer_of(host, &machines(), last_reading().as_deref());
    let key = crate::gh_budget::token_key(peer.as_deref().unwrap_or(host));
    let path = crate::ssh_control_dir()?.join(format!("change-{key}.lock"));
    Ok(crate::try_acquire_file_lock_exclusive(&path)?.map(ChangeLock))
}

/// What is left to do about how Shelbi connects to a machine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Next {
    /// Nothing, or nothing that can be told now: Tailscale didn't say, or the
    /// machine is offline.
    Stay,
    /// Back to the user's SSH keys.
    Plain,
    /// To this tailnet machine's own SSH server.
    Tailscale(Peer),
}

/// What is left to do about `host`. The machine's own choice wins over the
/// global switch, and either counts only while the machine offers Tailscale SSH.
///
/// It reads files that are already there, so a tick can call it. No
/// `tailnet.json` means no Tailscale: refresh it first where nothing else does.
pub fn next(host: &str) -> Next {
    let (file, is_on) = with_reader(|reader| (reader.read_any_age(), reader.ssh()));
    next_in(host, &machines(), file.as_deref(), is_on, Utc::now())
}

/// The machines [`next`] has something to do about, or that still have workers
/// that were cut off.
pub fn unsettled() -> Vec<String> {
    let (file, is_on) = with_reader(|reader| (reader.read_any_age(), reader.ssh()));
    let (machines, now) = (machines(), Utc::now());
    let on_tailnet = file.iter().flat_map(|f| f.hosts.keys());
    let hosts: BTreeSet<&String> = machines.keys().chain(on_tailnet).collect();
    let is_unsettled = |host: &String| {
        machines.get(host).is_some_and(|m| m.cut_off)
            || next_in(host, &machines, file.as_deref(), is_on, now) != Next::Stay
    };
    hosts.into_iter().filter(|host| is_unsettled(host)).cloned().collect()
}

/// `is_on` is the global switch.
pub(super) fn next_in(
    host: &str,
    machines: &SshMachines,
    tailnet: Option<&TailnetFile>,
    is_on: bool,
    now: DateTime<Utc>,
) -> Next {
    let connection = machines.get(host).map(SshMachine::connection).unwrap_or_default();
    let is_wanted = choice_in(host, machines, tailnet).map_or(is_on, |choice| choice == Use::On);
    let offered = match is_wanted {
        true => offer(host, tailnet, now),
        false => Offer::No,
    };
    match offered {
        Offer::Unclear => Next::Stay,
        Offer::No if connection.is_tailscale() => Next::Plain,
        Offer::No => Next::Stay,
        Offer::By(peer) => match &connection {
            Connection::Tailscale { host_name } if reaches(peer, host_name) => Next::Stay,
            _ => Next::Tailscale(peer.clone()),
        },
    }
}

/// Whether `name`, which `ssh` connects to, is still one of `peer`'s.
fn reaches(peer: &Peer, name: &str) -> bool {
    peer.dns_name == name || name.parse().is_ok_and(|ip: IpAddr| peer.ips.contains(&ip))
}

enum Offer<'a> {
    By(&'a Peer),
    No,
    Unclear,
}

/// Whether the machine `host` is has its Tailscale SSH server on.
fn offer<'a>(host: &str, tailnet: Option<&'a TailnetFile>, now: DateTime<Utc>) -> Offer<'a> {
    let Some(file) = tailnet else { return Offer::No };
    if !file.is_fresh(now) {
        return Offer::Unclear;
    }
    match file.backend {
        Backend::Running if file.me.as_ref().is_some_and(|me| me.online) => {}
        Backend::Stopped | Backend::NeedsLogin => return Offer::No,
        Backend::Failing if file.failures >= FAILURES_BEFORE_IDLE => return Offer::No,
        _ => return Offer::Unclear,
    }
    let Some(is) = file.hosts.get(host) else {
        return if file.looked_for(host) { Offer::No } else { Offer::Unclear };
    };
    match file.peers.iter().find(|p| p.id == is.peer) {
        // Nothing can be closed or opened there until it's back.
        _ if is.tailscale != PeerState::Online => Offer::Unclear,
        Some(peer) if file.offers_ssh(host) => Offer::By(peer),
        _ => Offer::No,
    }
}

/// The name to give `ssh` for `peer`: its full MagicDNS name when that resolves
/// to it here, else its IPv4 address. Blocks on the resolver, 2 seconds at
/// worst.
pub fn host_name_for(peer: &Peer) -> Option<String> {
    let found = hosts::look_up(&peer.dns_name).unwrap_or_default();
    if found.iter().any(|ip| peer.ips.contains(ip)) {
        return Some(peer.dns_name.clone());
    }
    peer.ips.iter().find(|ip| ip.is_ipv4()).map(IpAddr::to_string)
}

// ---------------------------------------------------------------------------
// Host keys

/// The host keys Tailscale gives for its machines, for `ssh` to check them
/// against. Every refresh of the status writes it.
pub fn known_hosts_path() -> Result<PathBuf> {
    Ok(crate::ssh_control_dir()?.join("tailnet_known_hosts"))
}

/// `status`'s host keys as a known-hosts file.
pub(super) fn known_hosts(status: &Status) -> String {
    let mut lines = String::new();
    for peer in &status.peers {
        let Some(names) = names_of(peer) else { continue };
        for key in peer.ssh_host_keys.iter().filter_map(|key| plain_key(key)) {
            lines.push_str(&format!("{names} {key}\n"));
        }
    }
    lines
}

/// The names `ssh` may look `peer` up by. Anything else in a name could change
/// what the line means.
fn names_of(peer: &Node) -> Option<String> {
    let is_plain = |c: char| c.is_ascii_alphanumeric() || c == '-' || c == '.';
    let name = Some(&peer.dns_name).filter(|n| !n.is_empty() && n.chars().all(is_plain)).cloned();
    let names: Vec<String> = name.into_iter().chain(peer.ips.iter().map(IpAddr::to_string)).collect();
    (!names.is_empty()).then(|| names.join(","))
}

/// `key` as its type and its base64, with nothing after them.
fn plain_key(key: &str) -> Option<String> {
    let mut words = key.split_whitespace();
    let (kind, blob) = (words.next()?, words.next()?);
    let is_key = |word: &str| word.chars().all(|c| c.is_ascii_alphanumeric() || "+/=-@.".contains(c));
    (is_key(kind) && is_key(blob) && !kind.starts_with('@')).then(|| format!("{kind} {blob}"))
}

/// Write the host keys in `status`, when they changed. While Tailscale can't
/// say, the last ones stay.
pub(super) fn save_known_hosts(status: &Status) -> Result<()> {
    if !status.is_trusted() {
        return Ok(());
    }
    let (path, lines) = (known_hosts_path()?, known_hosts(status));
    let before = std::fs::read_to_string(&path).ok();
    if before.as_deref().unwrap_or_default() == lines {
        return Ok(());
    }
    crate::ensure_ssh_control_dir()?;
    atomic_write(&path, lines.as_bytes())
}

/// What to say when a machine Shelbi signs in to with Tailscale SSH answers
/// with another key. Nobody can accept one.
pub fn wrong_tailnet_key(name: &str) -> String {
    format!("{name} answered with a host key that isn't the one Tailscale has for it, so Shelbi didn't sign in.")
}

// ---------------------------------------------------------------------------
// Approval

/// The longest a sign-in is left waiting for someone to approve it, which is
/// as long as Tailscale keeps one open.
pub const APPROVAL_WAIT: TimeDelta = TimeDelta::minutes(30);

/// Where Tailscale has people sign in, and approve one.
const LOGIN_HOST: &str = "login.tailscale.com";

/// The control server of every tailnet that didn't choose its own. Its links
/// are on [`LOGIN_HOST`].
const DEFAULT_CONTROL_HOST: &str = "controlplane.tailscale.com";

/// A link to approve a sign-in at: `https`, on Tailscale's login site or on the
/// tailnet's own control server.
///
/// [`read`](Self::read) is the only way to make one from text. One that comes
/// from a file wasn't checked yet, and the answer can change, so whoever opens
/// it asks [`to_open`](Self::to_open).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ApprovalLink(String);

impl ApprovalLink {
    /// `text` as a link, if it is one. For one that isn't on Tailscale's login
    /// site it asks Tailscale which control server the tailnet has, so never
    /// call it from a UI thread.
    pub fn read(text: &str) -> Option<ApprovalLink> {
        let server = Server::of(text)?;
        let link = ApprovalLink(text.to_string());
        if link.to_open().is_none() {
            let own = super::control_server_now()?;
            if Server::of(&own)? != server || server.host == DEFAULT_CONTROL_HOST {
                return None;
            }
            // `to_open` goes by the file, in every process.
            let saved = super::rewrite(|file| Some(TailnetFile { control_server: Some(own), ..file?.clone() }));
            if let Err(e) = saved {
                tracing::debug!("the tailnet's control server couldn't be saved: {e}");
            }
            link.to_open()?;
        }
        Some(link)
    }

    /// The link for the browser, if it still is one to open. It only looks at a
    /// file.
    pub fn to_open(&self) -> Option<&str> {
        let server = Server::of(&self.0)?;
        let is_own = || {
            let own = last_reading().and_then(|file| Server::of(file.control_server.as_deref()?));
            own.is_some_and(|own| own == server)
        };
        (server.is_login() || is_own()).then_some(self.as_str())
    }

    /// The link to show.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for ApprovalLink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// Where an `https` URL leads.
#[derive(Debug, PartialEq, Eq)]
struct Server {
    host: String,
    port: u16,
}

impl Server {
    /// `None` for anything but a plain `https` URL. It is stricter than a
    /// browser, so that there is only one way to read what it takes.
    fn of(url: &str) -> Option<Server> {
        let rest = url.strip_prefix("https://")?;
        if !rest.chars().all(|c| c.is_ascii_graphic() && !"\\\"<>^`{|}".contains(c)) {
            return None;
        }
        let authority = rest.split(['/', '?', '#']).next()?;
        let (host, port) = match authority.split_once(':') {
            Some((host, port)) if port.bytes().all(|b| b.is_ascii_digit()) => (host, port.parse().ok()?),
            Some(_) => return None,
            None => (authority, 443),
        };
        // No user name, escape or IPv6 address.
        let is_name = |c: char| c.is_ascii_alphanumeric() || c == '-' || c == '.';
        let is_host = !host.is_empty() && host.chars().all(is_name);
        is_host.then(|| Server { host: host.to_ascii_lowercase(), port })
    }

    fn is_login(&self) -> bool {
        self.host == LOGIN_HOST && self.port == 443
    }
}

/// A sign-in Tailscale holds until someone approves it in a browser.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Approval {
    pub link: ApprovalLink,
    pub asked: DateTime<Utc>,
    /// The `ssh` that waits for it. Once approved, it's the shared connection.
    pub pid: u32,
}

impl Approval {
    /// Asked for just now, by the `ssh` with this process id.
    pub fn now(link: &ApprovalLink, pid: u32) -> Approval {
        Approval { link: link.clone(), asked: Utc::now(), pid }
    }

    /// Whether the sign-in is still waiting, so that asking again would only
    /// make a second link.
    pub fn is_waiting(&self) -> bool {
        let age = Utc::now() - self.asked;
        let is_running = || shelbi_core::platform::pid_alive(self.pid);
        self.pid > 1 && age < APPROVAL_WAIT && age > -APPROVAL_WAIT && is_running() && self.link.to_open().is_some()
    }
}

/// The approval `host`'s sign-in waits for now. It only looks at a file.
pub fn waiting_approval(host: &str) -> Option<Approval> {
    let file = last_reading()?;
    file.hosts.get(host)?.approval.clone().filter(Approval::is_waiting)
}

/// Every machine whose last sign-in had to be approved, with the link it asked
/// with. One stays here until a sign-in works, also when nobody approved it in
/// time.
pub fn needing_approval() -> BTreeMap<String, ApprovalLink> {
    let file = last_reading();
    let hosts = file.iter().flat_map(|file| &file.hosts);
    let links = hosts.filter_map(|(host, is)| Some((host.clone(), is.approval.as_ref()?.link.clone())));
    links.filter(|(_, link)| link.to_open().is_some()).collect()
}

/// Record that a sign-in to `host` waits for `approval`, or (`None`) that one
/// worked. Nothing is kept about a machine that isn't on the tailnet.
pub fn set_approval(host: &str, approval: Option<Approval>) {
    let is_same = |file: &TailnetFile| file.hosts.get(host).is_none_or(|h| h.approval == approval);
    if last_reading().is_none_or(|file| is_same(&file)) {
        return;
    }
    let saved = super::rewrite(|file| {
        let mut file = file?.clone();
        file.hosts.get_mut(host)?.approval = approval.clone();
        Some(file)
    });
    if let Err(e) = saved {
        tracing::debug!("{host}'s approval couldn't be saved: {e}");
    }
}

/// "devbox needs you to approve the sign-in on Tailscale".
pub fn needs_approval(name: &str) -> String {
    format!("{name} needs you to approve the sign-in on Tailscale")
}
