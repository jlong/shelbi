//! What Tailscale says about the machines Shelbi uses, shared by every
//! process through one small file, `~/.shelbi/tailnet.json`.
//!
//! Whoever needs the status calls [`refresh_if_due`] or
//! [`refresh_if_older_than`]: they run `tailscale status --json` at most once
//! however many processes ask together, and publish what it said. Everyone
//! reads the file through a [`TailnetReader`], which parses it only when it
//! changed and ignores it once it's old. The file holds facts, never a
//! verdict on a machine.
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
mod status;
#[cfg(test)]
mod tests;

use std::collections::BTreeMap;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use chrono::{DateTime, TimeDelta, Utc};
use serde::{Deserialize, Serialize};
use shelbi_core::Result;

use crate::{acquire_file_lock, acquire_file_lock_deadline, atomic_write, shelbi_home};

pub use cli::find as find_cli;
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
    #[serde(default, skip_serializing_if = "is_zero")]
    pub failures: u32,
    /// What identifies the selected tailnet ([`Status::tailnet`]), or the last
    /// one while Tailscale doesn't say.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tailnet: Option<String>,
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
}

fn is_zero(n: &u32) -> bool {
    *n == 0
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
    #[serde(default)]
    pub tailscale: PeerState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_seen: Option<DateTime<Utc>>,
    /// It's offline because its Tailscale key has expired.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub expired: bool,
    /// When it last answered any Shelbi process.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_ssh_ok: Option<DateTime<Utc>>,
    /// When the daemon next tries it for real while it's offline.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_real_attempt: Option<DateTime<Utc>>,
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

    /// How old it is, or `None` when its time is in the future. A clock being
    /// nudged by a few seconds isn't the future.
    fn age(&self, now: DateTime<Utc>) -> Option<Duration> {
        let age = now - self.checked_at;
        if age < -TimeDelta::seconds(5) {
            return None;
        }
        Some(age.to_std().unwrap_or_default())
    }

    /// The file after a reading of `status` that took `took`: Tailscale's
    /// fields replaced, and what Shelbi itself learned about a host kept.
    fn after(prev: Option<&TailnetFile>, status: &Status, now: DateTime<Utc>, took: Duration) -> TailnetFile {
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
        TailnetFile {
            version: VERSION,
            checked_at: now,
            every_secs: every.as_secs(),
            backend: status.backend,
            failures: 0,
            tailnet: status.tailnet.clone().or_else(|| prev?.tailnet.clone()),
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
            hosts: prev
                .into_iter()
                .flat_map(|f| &f.hosts)
                .map(|(host, was)| {
                    let node = status.peer(&was.peer);
                    let state = node.map(|n| status.state_of(n)).unwrap_or_default();
                    let host_now = TailnetHost {
                        tailscale: state,
                        last_seen: node.and_then(|n| last_seen(n, state)),
                        expired: state == PeerState::Offline && node.is_some_and(|n| n.expired),
                        ..was.clone()
                    };
                    (host.clone(), host_now)
                })
                .collect(),
        }
    }

    /// The file after a failed run: nothing known about any machine, and the
    /// hosts' mapping and Shelbi's own evidence kept.
    fn after_failure(prev: Option<&TailnetFile>, now: DateTime<Utc>) -> TailnetFile {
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
            me: None,
            peers: Vec::new(),
            hosts,
        }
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

/// Whether Shelbi may run `tailscale`. A config that doesn't read might say
/// no, so it means no.
fn is_enabled() -> bool {
    crate::load_user_config().is_ok_and(|c| c.tailscale.enabled())
}

/// The file for one long-lived reader, such as a window that looks at it on
/// every tick. It's parsed again only when it changed.
#[derive(Debug, Default)]
pub struct TailnetReader {
    config: Watched<bool>,
    file: Watched<Option<Arc<TailnetFile>>>,
}

impl TailnetReader {
    /// What Tailscale says now, or `None` without Tailscale, with the setting
    /// off, or when the last reading is too old to mean anything.
    pub fn read(&mut self) -> Option<Arc<TailnetFile>> {
        self.read_at(Utc::now())
    }

    fn read_at(&mut self, now: DateTime<Utc>) -> Option<Arc<TailnetFile>> {
        let on = *self.config.get(&crate::user_config_path().ok()?, |_| is_enabled());
        if !on {
            return None;
        }
        let file = self.file.get(&file_path().ok()?, |path| load(path).map(Arc::new)).clone()?;
        file.is_fresh(now).then_some(file)
    }
}

/// [`TailnetReader::read`] for a process that reads once.
pub fn read() -> Option<Arc<TailnetFile>> {
    TailnetReader::default().read()
}

/// What a file parsed to, kept until the file changes. Writers replace the
/// file, so a change always shows in its identity or its time.
#[derive(Debug, Default)]
struct Watched<T> {
    seen: Option<(Option<Stamp>, T)>,
    parses: u32,
}

type Stamp = (u64, u64, Option<SystemTime>);

impl<T> Watched<T> {
    fn get(&mut self, path: &Path, parse: impl FnOnce(&Path) -> T) -> &T {
        use std::os::unix::fs::MetadataExt;
        // Taken before the parse: a change during it is seen on the next call.
        let stamp = std::fs::metadata(path).ok().map(|m| (m.ino(), m.len(), m.modified().ok()));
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
/// poller calls. Blocks for as long as `tailscale` runs, so never call it from
/// a UI thread.
pub fn refresh_if_due() -> Result<Refresh> {
    refresh(None, read_status)
}

/// Read Tailscale's status if the file is `max_age` old: what opening a picker
/// calls, or with zero, waking from sleep. Blocks like [`refresh_if_due`].
pub fn refresh_if_older_than(max_age: Duration) -> Result<Refresh> {
    refresh(Some(max_age), read_status)
}

/// Ask Tailscale, unless asking would start it.
fn read_status(cli: &Path) -> std::result::Result<Status, String> {
    if !cli::is_up(cli) {
        return Ok(Status::not_running());
    }
    Status::parse(&cli::status_json(cli).map_err(|e| e.to_string())?)
}

fn refresh(
    max_age: Option<Duration>,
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
    // Whoever has it is running `tailscale`, and is done by its deadline.
    let patience = Instant::now() + cli::DEADLINE + Duration::from_secs(2);
    let lock = acquire_file_lock_deadline(&path.with_file_name("tailnet-refresh.lock"), Some(patience), &|| false)?;
    if let Some(file) = recent() {
        return Ok(Refresh::Recent(file));
    }
    if lock.is_none() {
        return Err(shelbi_core::Error::Other("another process is still reading Tailscale's status".into()));
    }

    let started = Instant::now();
    let status = read_status(&cli);
    let took = started.elapsed();
    // It may have been turned off while that ran.
    if !is_enabled() {
        remove()?;
        return Ok(Refresh::Off);
    }
    let now = Utc::now();
    let file = rewrite(|prev| {
        Some(match &status {
            Ok(status) => TailnetFile::after(prev, status, now, took),
            Err(why) => {
                tracing::debug!("no Tailscale right now: {why}");
                TailnetFile::after_failure(prev, now)
            }
        })
    })?;
    Ok(Refresh::Ran(file.expect("a refresh always writes")))
}
