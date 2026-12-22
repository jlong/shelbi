//! The tailnet thread: asks Tailscale about the machines Shelbi connects to,
//! for every process on this computer, and records when one goes offline or
//! comes back.
//!
//! One thread for the whole hub, since the answer is per computer. It calls
//! [`tailnet::refresh_if_due`], which publishes `~/.shelbi/tailnet.json`, and
//! waits as long as that says: 20 seconds, longer for a large tailnet, a minute
//! while Tailscale is stopped or failing, five while there's no CLI. Three
//! things cut a wait short, all looked at every [`TICK`]: this machine woke
//! from sleep, the setting changed, or an app found a CLI first.
//!
//! **People who don't use Tailscale don't notice this thread.** With the
//! setting off, or with no remotes, nothing runs. Turning the setting off
//! deletes the file.
//!
//! Tailscale can be wrong: a machine that lost only its route to Tailscale's
//! servers reads as offline and still answers. So this thread, and nothing else
//! in Shelbi, also tries each offline machine for real, when it goes offline
//! and every five minutes after ([`try_anyway`]).
//!
//! An event needs two readings in a row to agree ([`Machines`]), so a flapping
//! machine doesn't fill `events.log`. Its status isn't held back: that follows
//! every reading.

use std::collections::{BTreeMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use shelbi_app::launch::machines::{Clock, SystemClock, WakeWatch};
use shelbi_core::{Host, Machine, Project};
use shelbi_orchestrator::remote_session::try_host;
use shelbi_state::tailnet::{self, MachineState, PeerState, Refresh, TailnetFile, TailnetReader};
use shelbi_state::{BoardState, MachineEvent, MachineWork};

use super::tailscale_ssh::Connections;

/// How often the thread looks whether something cut its wait short. Each look
/// compares two clocks and two files' times.
const TICK: Duration = Duration::from_secs(1);

/// Slice the thread sleeps in so a stop is noticed quickly.
const STOP_POLL_SLICE: Duration = Duration::from_millis(250);

/// Spawn the tailnet thread. It exits when `stop` is set.
pub(super) fn spawn_tailnet_watch(stop: Arc<AtomicBool>) {
    thread::Builder::new()
        .name("shelbi-tailnet".into())
        .spawn(move || {
            let mut poll = Poll::new(SystemClock, Live::default());
            let mut connections = Connections::new();
            while !stop.load(Ordering::SeqCst) {
                for change in poll.tick() {
                    record(&change);
                }
                // With the setting off too: turning it off is one of the
                // things that changes how Shelbi connects.
                connections.tick(Instant::now());
                let mut waited = Duration::ZERO;
                while waited < TICK && !stop.load(Ordering::SeqCst) {
                    thread::sleep(STOP_POLL_SLICE);
                    waited += STOP_POLL_SLICE;
                }
            }
        })
        .ok();
}

/// What the poll asks of the rest of Shelbi. Tests answer it themselves.
trait Tailnet {
    /// The setting, "Use Tailscale for machine status".
    fn is_enabled(&mut self) -> bool;
    /// Whether there is any machine to watch.
    fn has_remotes(&mut self) -> bool;
    /// The last reading, however old.
    fn last_reading(&mut self) -> Option<Arc<TailnetFile>>;
    /// Read the status if it's due, or now when this machine just `woke`.
    fn refresh(&mut self, woke: bool) -> shelbi_core::Result<Refresh>;
    /// Try the machines that are offline and due a real attempt. Doesn't wait
    /// for them.
    fn try_offline(&mut self);
}

#[derive(Default)]
struct Live(TailnetReader);

impl Tailnet for Live {
    fn is_enabled(&mut self) -> bool {
        self.0.is_enabled()
    }

    fn has_remotes(&mut self) -> bool {
        !tailnet::hosts_in_use().is_empty()
    }

    fn last_reading(&mut self) -> Option<Arc<TailnetFile>> {
        self.0.read_any_age()
    }

    fn refresh(&mut self, woke: bool) -> shelbi_core::Result<Refresh> {
        if woke {
            tailnet::refresh_after_wake()
        } else {
            tailnet::refresh_if_due()
        }
    }

    fn try_offline(&mut self) {
        tailnet::claim_real_attempts(Utc::now()).into_iter().for_each(try_anyway);
    }
}

/// Make one real SSH attempt on a machine Tailscale says is offline, on a
/// thread of its own, since it can take ten seconds to fail. An answer is in
/// the file before the next reading, so a machine that was never gone isn't
/// reported, and its workspaces' poll loops connect to it again.
fn try_anyway(host: String) {
    let attempt = move || match try_host(&Host::Ssh { host: host.clone() }) {
        Ok(()) => tracing::debug!("{host} answers, though Tailscale says it's offline"),
        Err(why) => tracing::debug!("{host} is offline: {}", why.line.unwrap_or_default()),
    };
    if let Err(e) = thread::Builder::new().name("shelbi-try-offline".into()).spawn(attempt) {
        tracing::debug!("an offline machine couldn't be tried: {e}");
    }
}

/// When to read the status next, and what the readings so far said.
struct Poll<C, T> {
    clock: C,
    tailnet: T,
    /// `None` for now.
    due: Option<Instant>,
    enabled: bool,
    /// The last refresh found no CLI.
    no_cli: bool,
    wake: WakeWatch,
    /// This machine woke, and no reading has followed yet.
    woke: bool,
    machines: Machines,
}

impl<C: Clock, T: Tailnet> Poll<C, T> {
    fn new(clock: C, mut tailnet: T) -> Poll<C, T> {
        let mut machines = Machines::default();
        // Where the last daemon left off, so a machine that went offline while
        // none ran is still news.
        if let Some(file) = tailnet.last_reading() {
            machines.observe(&file);
        }
        Poll {
            enabled: tailnet.is_enabled(),
            clock,
            tailnet,
            due: None,
            no_cli: false,
            wake: WakeWatch::new(),
            woke: false,
            machines,
        }
    }

    /// Read the status if it's time to, and return what changed.
    fn tick(&mut self) -> Vec<Change> {
        let now = self.clock.now();
        if self.wake.tick(now, self.clock.wall()) {
            (self.woke, self.due) = (true, None);
        }
        let enabled = self.tailnet.is_enabled();
        if std::mem::replace(&mut self.enabled, enabled) != enabled {
            self.due = None;
        }
        // An app that just opened a picker looked for the CLI before this
        // thread did again, and found it.
        if self.no_cli && self.tailnet.last_reading().is_some() {
            self.due = None;
        }
        if self.due.is_some_and(|due| now < due) {
            return Vec::new();
        }
        // Off still has a file to delete.
        if enabled && !self.tailnet.has_remotes() {
            self.due = Some(now + tailnet::POLL);
            return Vec::new();
        }
        let refresh = self.tailnet.refresh(self.woke);
        self.no_cli = matches!(refresh, Ok(Refresh::NotFound));
        // Counted from the end of the reading, which can take seconds.
        let wait = refresh.as_ref().map_or(tailnet::POLL, Refresh::wait);
        self.due = Some(self.clock.now() + wait);
        match refresh {
            Ok(refresh) => {
                self.woke = false;
                match refresh {
                    Refresh::Recent(file) | Refresh::Ran(file) => {
                        self.tailnet.try_offline();
                        self.machines.observe(&file)
                    }
                    Refresh::Off | Refresh::NotFound => {
                        self.machines = Machines::default();
                        Vec::new()
                    }
                }
            }
            Err(e) => {
                tracing::debug!("Tailscale's status couldn't be read: {e}");
                Vec::new()
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Side {
    Online,
    Offline,
}

/// A host that went offline or came back.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Change {
    /// The exact string given to `ssh`.
    host: String,
    side: Side,
    last_seen: Option<DateTime<Utc>>,
}

/// Which side each host was last known to be on.
#[derive(Debug, Default)]
struct Machines {
    hosts: BTreeMap<String, Seen>,
    /// When the last reading was taken, so one isn't counted twice.
    read_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Default)]
struct Seen {
    /// The tailnet machine this is about.
    peer: String,
    /// The side last reported, or the first one seen, which is nobody's news.
    known: Option<Side>,
    /// What the reading before this one said.
    last: Option<Side>,
}

impl Machines {
    /// Take in a reading, and return the hosts it and the one before it agree
    /// have changed sides.
    fn observe(&mut self, file: &TailnetFile) -> Vec<Change> {
        if self.read_at.replace(file.checked_at) == Some(file.checked_at) {
            return Vec::new();
        }
        self.hosts.retain(|host, _| file.hosts.contains_key(host));
        let mut changes = Vec::new();
        for (host, is) in &file.hosts {
            let seen = self.hosts.entry(host.clone()).or_default();
            if seen.peer != is.peer {
                *seen = Seen { peer: is.peer.clone(), ..Seen::default() };
            }
            let side = side_of(file, host);
            let before = std::mem::replace(&mut seen.last, side);
            let Some(side) = side else { continue };
            let known = *seen.known.get_or_insert(side);
            if known != side && before == Some(side) {
                seen.known = Some(side);
                changes.push(Change { host: host.clone(), side, last_seen: is.last_seen });
            }
        }
        changes
    }
}

/// The side `host` is on, or `None` when that isn't clear: Tailscale doesn't
/// know, or says offline about a machine that still answers. That one isn't
/// news either way, or each answer it gave would read as a return.
fn side_of(file: &TailnetFile, host: &str) -> Option<Side> {
    match file.hosts.get(host)?.tailscale {
        PeerState::Online => Some(Side::Online),
        PeerState::Offline => {
            let state = tailnet::machine_state(Some(file), host, None, file.checked_at);
            matches!(state, MachineState::Offline(_)).then_some(Side::Offline)
        }
        PeerState::Unknown => None,
    }
}

fn record(change: &Change) {
    let last_seen = change.last_seen;
    tell_projects(&change.host, |work| match change.side {
        Side::Online => MachineEvent::Online,
        Side::Offline => MachineEvent::Offline { last_seen, work: work() },
    });
}

/// Write what happened to `host` to `events.log`, once for each project that
/// declares the machine, under the name that project gives it. `event` makes it
/// from what the project has there, if it needs to know.
pub(super) fn tell_projects(host: &str, event: impl Fn(&dyn Fn() -> MachineWork) -> MachineEvent) {
    let projects = shelbi_state::registered_projects().unwrap_or_default();
    for (id, project) in &projects {
        let is_it = |m: &&Machine| matches!(m.host(), Host::Ssh { host: other } if other == host);
        for machine in project.machines.iter().filter(is_it) {
            let work = || {
                let workspaces = project.workspaces.iter().filter(|w| w.machine == machine.name);
                let busy = busy_workspaces(id, project);
                MachineWork {
                    workspaces: workspaces.clone().count(),
                    active: busy.map(|busy| workspaces.filter(|w| busy.contains(&w.name)).count()),
                }
            };
            if let Err(e) = shelbi_state::append_machine_event(id, &machine.name, event(&work)) {
                tracing::debug!(project = %id, "{host} couldn't be reported: {e}");
            }
        }
    }
}

/// The workspaces with an issue in progress. A board that is a little old still
/// says which: the outage is often why it is.
pub(super) fn busy_workspaces(id: &str, project: &Project) -> Option<HashSet<String>> {
    let board = match shelbi_state::read_board_with_cfg(id, &project.issue_tracker) {
        Ok(BoardState::Warm(board) | BoardState::Stale(board)) => board,
        Ok(BoardState::Cold) => return None,
        Err(e) => {
            tracing::debug!(project = %id, "the board couldn't be read: {e}");
            return None;
        }
    };
    Some(shelbi_orchestrator::awareness::active_tasks_in(id, board).into_values().flatten().collect())
}

#[cfg(test)]
#[path = "tailnet_tests.rs"]
mod tests;
