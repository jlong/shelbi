//! The app's one registry of remote machines (`ms-registry`, plan
//! `Plans/desktop-machine-switcher.md` section 2.2): what every window knows
//! about a host it has tabs on, kept once for the whole app.
//!
//! Per host it owns:
//!
//! - **the hold**: the host's session, listing and the strong
//!   `Arc<HostLink>` ([`RemoteWindow`]) from the first successful connect
//!   until the user disconnects (or quits), so a window letting its last tab
//!   on the host go doesn't end the connection. Windows clone the
//!   [`RemoteWindow`] (the same link) for their tabs.
//! - **its state** ([`MachineLife`], toolkit-free in
//!   `shelbi_app::launch::machines`): connecting, connected, reconnecting
//!   within the grace, or the error that's red. Each window's machine
//!   screen (`views::bootstrap::MachineScreen`: Start Shelbi, Sign In,
//!   Reopen, Try Now...) is read from it, so every window on the host shows
//!   the same thing at the same time.
//! - **one single-flight connect** ([`MachineRegistry::connect`]): a second
//!   ask while one is in flight joins it, and every asker gets its result.
//!   A successful one is remembered as a recent machine.
//! - **one watch**: every [`REMOTE_WATCH`] the link is checked off the UI
//!   thread, and a link found down is brought back after the host checks out
//!   (never starting its daemon). A stopped far daemon (found by the check or
//!   by a pane's reconnect) and a refused sign-in wait for their button;
//!   a host that changed waits for Reopen; a dropped link is retried, backing
//!   off, yellow for the grace and then red.
//! - **the wake probe**: the watch notices a wall-clock jump (a wake from
//!   sleep, on every platform) and macOS's `didWake` notice
//!   ([`crate::platform::wake`]); either probes every held link at once.
//!
//! - **what Tailscale says** (`Plans/tailnet-machines.md`): one loop for the
//!   app ([`MachineRegistry::tailnet_look`]) while it holds a machine or a
//!   view lists them. It notes which machines just answered, reads the file
//!   every Shelbi process shares, and tells each machine whether it's offline.
//!   One that came back is tried at once. With no daemon to do it, the app also
//!   asks Tailscale. Without Tailscale all of it finds nothing.
//! - **what more there is to say about its failure** (`tn-ping`,
//!   [`MachineRegistry::find_out_more`]): asked once when it goes red, and again
//!   for Try Again or Try Now, never by the retries in between.
//! - **its setup** (`tn-setup-ui`): Install Shelbi or Update Shelbi pressed on
//!   its machine screen ([`MachineRegistry::begin_setup`]), kept here so every
//!   window on the host shows the one checklist. Once it's done the host is
//!   connected again.
//!
//! Windows observe the registry (to redraw) and subscribe to its
//! [`MachineEvent`]s (a link back up refreshes the shown tab; a released
//! machine's tabs let their link go).

use std::collections::BTreeMap;
use std::rc::Rc;
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use gpui::{App, AppContext, Context, Entity, EventEmitter, Global, SharedString, Task};
use shelbi_app::launch::machines::{
    Attempt, Clock, Dot, MachineError, MachineId, MachineLife, MachineStatus, SystemClock, WakeWatch,
};
use shelbi_app::launch::remote::{RemoteError, RemoteSession};
use shelbi_app::launch::setup::{HostSetup, Phase, SetupFlow, SetupKind, SetupPress};
use shelbi_app::launch::{HostLink, RemoteListing};
use shelbi_app::session::remote::RemoteSessionConnector;
use shelbi_app::source::remote::RelayLink;
use shelbi_orchestrator::machine::tailnet_failure;
use shelbi_ssh::failure::classify_failure;
use shelbi_state::tailnet::{self, machine_state, MachineState, Offline, TailnetFile, TailnetReader, Unreachable};

use crate::app::RemoteWindow;
use crate::views::remote_session::Reached;

/// How often the watch looks at a held machine's link.
pub const REMOTE_WATCH: Duration = Duration::from_secs(3);

/// What the registry tells the windows, beyond a redraw.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MachineEvent {
    /// The host's link was down and is up again: a window showing one of its
    /// projects reads it again (its reads and change stream came back).
    Reconnected(String),
    /// A fresh listing of the host came in (a connect, a reconnect, a window
    /// switching to it): a window on the machine drops the tabs of projects
    /// no longer there (`ms-machine-scope`, plan 6.6). A listing that fails
    /// to load sends nothing, so it drops nothing.
    Listed(String),
    /// The host was offline when its first connect failed, and is back: it's
    /// being tried again. A tab waiting on it joins that connect.
    CameBack(String),
    /// The host was let go (Disconnect, or a connect that never got through
    /// and that no window is on any more): windows drop their hold on its
    /// link, and a tab showing it goes back to its opening screen.
    Released(String),
    /// Shelbi was installed or updated on the host, which is being connected
    /// again: a window's tab waiting on it opens.
    SetUp(String),
}

/// Who asked for a connect, told its result once it lands: `None` when the
/// machine was let go meanwhile (the result holds nothing).
pub type Waiter = Box<dyn FnOnce(Option<Reached>, &mut App)>;

/// What a connect is for: a project there (a tab opening on it), or the
/// machine itself (a pick in the machine switcher), whose project its
/// listing names ([`crate::views::remote_session::reach_machine`]).
#[derive(Debug, Clone)]
enum Target {
    Session(RemoteSession),
    /// One whose host just gave its listing (the Connect dialog's).
    Listed(RemoteSession, Box<RemoteListing>),
    Machine(String),
}

/// What the one flight in the air for a machine is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Flight {
    /// A connect (the listing decides, then the link opens): its askers wait.
    Connect(Attempt),
    /// The watch's (or a wake's) check of a held link.
    Probe(Attempt),
}

/// One remote machine.
struct Machine {
    life: MachineLife,
    /// The hold: session, listing, the strong link, the connector. Set by the
    /// first connect that gets through (or a window adopting a host it got
    /// otherwise); dropped by a release.
    remote: Option<RemoteWindow>,
    /// Which connect [`Self::remote`] is from ([`MachineRegistry::visit`]).
    visit: u64,
    /// The panes' connectors on this host, which remember a reconnect the
    /// far side refused (its daemon stopped): the watch reads them.
    panes: Vec<Weak<RemoteSessionConnector>>,
    /// The connect or probe in the air, if any (one at a time).
    flight: Option<Flight>,
    /// Askers waiting on the connect in flight (or queued behind a probe).
    waiters: Vec<Waiter>,
    /// A connect asked for while a probe was in the air: it starts when the
    /// probe lands.
    connect_next: Option<Target>,
    /// A far action (Start Shelbi, Sign In) brought the link up while a probe
    /// was in the air: probe again once it lands, so its older answer
    /// doesn't stand.
    recheck: bool,
    /// The watch doesn't probe before this (a dropped link's back-off).
    next_probe: Option<Instant>,
    /// The one watch of this machine's link ([`MachineRegistry::watch_step`]).
    watch: Option<Task<()>>,
    /// A listing refresh is in the air ([`MachineRegistry::refresh_listing`]).
    listing_read: bool,
    /// The listing its last connect read, when it doesn't open natively
    /// here: its machine screen lists the projects for the terminal view.
    not_native: Option<RemoteListing>,
    /// Far actions (Start Shelbi, Sign In) in the air.
    acting: u32,
    /// The setup its machine screen shows, and the task that follows it.
    setup: Option<(HostSetup, Task<()>)>,
    /// What was asked about its failure, until it's up again.
    diagnosis: Option<Diagnosis>,
    /// The user asked to try again, and that hasn't landed yet.
    asked_again: bool,
}

/// What more there is to say about a machine that can't be reached.
struct Diagnosis {
    /// The failure's own words, which it's about.
    reason: String,
    /// `None` while it's being found out, and when there's nothing to add.
    line: Option<String>,
}

impl Machine {
    fn new(now: Instant) -> Machine {
        Machine {
            life: MachineLife::new(now),
            remote: None,
            visit: 0,
            panes: Vec::new(),
            flight: None,
            waiters: Vec::new(),
            connect_next: None,
            recheck: false,
            next_probe: None,
            watch: None,
            listing_read: false,
            not_native: None,
            acting: 0,
            setup: None,
            diagnosis: None,
            asked_again: false,
        }
    }

    /// Whether it's held over `link`.
    fn holds(&self, link: &Arc<HostLink>) -> bool {
        self.remote.as_ref().is_some_and(|held| Arc::ptr_eq(&held.link, link))
    }

    /// Keep the panes on the link from running `ssh` while the machine is
    /// known to be offline. Called wherever its status changes.
    fn sync_link(&self) {
        if let Some(remote) = &self.remote {
            remote.link.set_offline(self.life.status().offline().is_some());
        }
    }

    /// A held link found down: yellow, or red at once when the machine is
    /// offline, and then not tried until it's due. Whether that changed it.
    fn note_lost(&mut self, host: &str, now: Instant) -> bool {
        if self.remote.as_ref().is_none_or(|r| r.link.is_up()) || !self.life.lost(now) {
            return false;
        }
        tracing::info!(host, status = ?self.life.status(), "a held link dropped");
        if self.life.status().offline().is_some() {
            self.next_probe = Some(now + self.life.retry_delay());
        }
        self.sync_link();
        true
    }

    /// Why a pane's last reconnect was refused, when it's one the window
    /// answers (the far daemon stopped, a refused sign-in, a changed host).
    fn pane_refusal(&mut self) -> Option<RemoteError> {
        self.panes.retain(|pane| pane.strong_count() > 0);
        self.panes
            .iter()
            .filter_map(Weak::upgrade)
            .find_map(|pane| RemoteWindow::refusal(pane.refusal()?))
    }

    /// Whether the watch checks the link now (its back-off aside).
    fn watched(&self) -> bool {
        match self.life.status() {
            MachineStatus::Connected | MachineStatus::Reconnecting => true,
            MachineStatus::Recent | MachineStatus::Connecting => false,
            MachineStatus::Error(error) => match error {
                // Reopen decides again: nothing more is sent to it.
                MachineError::Changed { .. } => false,
                // As before the registry: checked every few seconds, which
                // never starts the daemon or asks for a sign-in, so its screen
                // goes when it's fixed elsewhere.
                MachineError::DaemonStopped | MachineError::SignIn { asked: true } => true,
                _ => self.life.retries_on_its_own(),
            },
        }
    }
}

/// What the registry knows from Tailscale, through the file every Shelbi
/// process shares.
#[derive(Default)]
struct Tailnet {
    reader: Arc<Mutex<TailnetReader>>,
    file: Option<Arc<TailnetFile>>,
    /// A daemon runs: it reads Tailscale's status, and tries an offline
    /// machine now and then in case Tailscale is wrong, so the app does
    /// neither.
    daemon: bool,
    /// The one loop ([`MachineRegistry::tailnet_look`]), while it's needed.
    looking: Option<Task<()>>,
    /// Asking Tailscale now.
    asking: bool,
    /// Not before this.
    ask_at: Option<Instant>,
    /// This machine was asleep since the last time.
    woke: bool,
    /// Held by each view that lists machines ([`MachineRegistry::show_machines`]).
    shown: std::rc::Weak<()>,
}

/// What one look found ([`MachineRegistry::tailnet_look`]).
struct Looked {
    file: Option<Arc<TailnetFile>>,
    daemon: bool,
}

/// The app's machines (see the module docs). One per app, a global
/// ([`registry`]).
pub struct MachineRegistry {
    clock: Arc<dyn Clock>,
    wake: WakeWatch,
    machines: BTreeMap<String, Machine>,
    /// How many connects have taken hold ([`Self::visit`]).
    visits: u64,
    tailnet: Tailnet,
    /// Whether held machines are watched: the live app's are; a test's only
    /// when it asks ([`Self::set_watching`]).
    watching: bool,
    /// How many probes each host's watch started (the one-watch pin).
    #[cfg(test)]
    probes: BTreeMap<String, usize>,
    /// How many connects each host flew (the single-flight pin).
    #[cfg(test)]
    connects: BTreeMap<String, usize>,
    /// How many listing refreshes each host started.
    #[cfg(test)]
    listings: BTreeMap<String, usize>,
}

impl EventEmitter<MachineEvent> for MachineRegistry {}

/// The registry's global handle.
#[derive(Clone)]
pub struct Machines(pub Entity<MachineRegistry>);

impl Global for Machines {}

/// The app's registry, made on first use: a live app's watches its machines
/// (`main` installs it first); a test's doesn't unless the test asks.
pub fn registry(cx: &mut App) -> Entity<MachineRegistry> {
    if let Some(machines) = cx.try_global::<Machines>() {
        return machines.0.clone();
    }
    let entity = cx.new(|_| MachineRegistry::new(Arc::new(SystemClock), !cfg!(test)));
    cx.set_global(Machines(entity.clone()));
    entity
}

/// The app's registry, when there is one (a read with no way to make one).
#[cfg_attr(not(test), allow(dead_code))] // Read by the switcher (`ms-switcher-ui`).
pub fn try_registry(cx: &App) -> Option<&MachineRegistry> {
    Some(cx.try_global::<Machines>()?.0.read(cx))
}

/// Install the live registry and its wake hook (`main`).
pub fn install(cx: &mut App) {
    let registry = registry(cx);
    crate::platform::wake::on_wake(cx, move |cx| {
        registry.update(cx, |r, cx| r.woke(cx));
    });
}

/// Let go of every machine that never connected and that no window has a tab
/// on any more (a mistyped host, one that was off), so it doesn't stay held.
/// Run after windows' tabs change (deferred, so no window is being updated).
pub fn sweep(cx: &mut App) {
    let Some(machines) = cx.try_global::<Machines>().map(|m| m.0.clone()) else {
        return;
    };
    let in_use = crate::app::hosts_in_use(cx);
    machines.update(cx, |r, cx| r.sweep(&in_use, cx));
}

/// The Connect dialog that was first to ask for `host` was cancelled: let go of
/// it, its connect in the air or just landed, unless somebody else wants it, so
/// nothing of it stays or opens later. Run after the update that closed the
/// dialog (deferred), so every window can be read.
pub fn give_up(host: &str, cx: &mut App) {
    let Some(machines) = cx.try_global::<Machines>().map(|m| m.0.clone()) else {
        return;
    };
    let in_use = crate::app::hosts_in_use(cx).contains(host);
    machines.update(cx, |r, cx| {
        let is_asked_for = r.machines.get(host).is_some_and(|m| m.waiters.len() > 1);
        if !is_asked_for && !in_use {
            r.release(host, cx);
        }
    });
}

impl MachineRegistry {
    pub fn new(clock: Arc<dyn Clock>, watching: bool) -> MachineRegistry {
        MachineRegistry {
            clock,
            wake: WakeWatch::new(),
            machines: BTreeMap::new(),
            visits: 0,
            tailnet: Tailnet::default(),
            watching,
            #[cfg(test)]
            probes: BTreeMap::new(),
            #[cfg(test)]
            connects: BTreeMap::new(),
            #[cfg(test)]
            listings: BTreeMap::new(),
        }
    }

    /// Watch held machines from now on (a test's registry), or stop.
    #[cfg(test)]
    pub fn set_watching(&mut self, watching: bool, cx: &mut Context<Self>) {
        self.watching = watching;
        if !watching {
            for machine in self.machines.values_mut() {
                machine.watch = None;
            }
            self.tailnet.looking = None;
            return;
        }
        self.ensure_looking(cx);
        let held: Vec<String> = self
            .machines
            .iter()
            .filter(|(_, m)| m.remote.is_some() && m.life.status().is_held())
            .map(|(host, _)| host.clone())
            .collect();
        for host in held {
            self.ensure_watch(&host, cx);
        }
    }

    /// Read time from `clock` (a test's manual one).
    #[cfg(test)]
    pub fn set_clock(&mut self, clock: Arc<dyn Clock>) {
        self.clock = clock;
    }

    // ----- reads -----

    /// `host`'s status: [`MachineStatus::Recent`] for one the registry
    /// doesn't hold.
    pub fn status(&self, host: &str) -> MachineStatus {
        self.machines
            .get(host)
            .map(|m| m.life.status().clone())
            .unwrap_or(MachineStatus::Recent)
    }

    /// The wall clock the registry reads.
    pub fn wall(&self) -> DateTime<Utc> {
        self.clock.wall().into()
    }

    /// What Tailscale says about `host`, held or not, when that is that it's
    /// offline. A machine that answered since isn't.
    pub fn offline(&self, host: &str) -> Option<Offline> {
        match machine_state(self.tailnet.file.as_deref(), host, None, self.wall()) {
            MachineState::Offline(offline) => Some(offline),
            MachineState::Reachable | MachineState::Unreachable(_) | MachineState::Unknown => None,
        }
    }

    /// What Tailscale adds to `host`'s failure, while it can't be reached: it
    /// is online all the same, or it was renamed. `None` when it adds nothing.
    pub fn unreachable(&self, host: &str) -> Option<Unreachable> {
        let Some(RemoteError::Unreachable { reason, .. }) = self.cause(host) else {
            return None;
        };
        let failure = tailnet_failure(&classify_failure(None, reason));
        match machine_state(self.tailnet.file.as_deref(), host, Some(failure), self.wall()) {
            MachineState::Unreachable(u) if u.sentence(host).is_some() => Some(u),
            _ => None,
        }
    }

    /// What was found out about the failure `host` shows, as a sentence or two.
    pub fn diagnosis(&self, host: &str) -> Option<&str> {
        let reason = self.unreached(host)?;
        let diagnosis = self.machines.get(host)?.diagnosis.as_ref()?;
        diagnosis.line.as_deref().filter(|_| diagnosis.reason == reason)
    }

    /// Why `host` can't be reached, while that is what its error says.
    fn unreached(&self, host: &str) -> Option<&str> {
        match (self.machines.get(host)?.life.status(), self.cause(host)?) {
            (MachineStatus::Error(MachineError::Unreachable { .. }), RemoteError::Unreachable { reason, .. }) => {
                Some(reason)
            }
            _ => None,
        }
    }

    /// `host`'s connect or probe landed: when it can't be reached, find out what
    /// more there is to say about that, off the UI thread. The error is on
    /// screen already. A machine that stays down is asked about once, however
    /// often it's retried, unless the user tries it again.
    fn find_out_more(&mut self, host: &str, cx: &mut Context<Self>) {
        let reason = self.unreached(host).map(str::to_string);
        let Some(machine) = self.machines.get_mut(host) else {
            return;
        };
        if *machine.life.status() == MachineStatus::Connected {
            machine.diagnosis = None;
            machine.asked_again = false;
        }
        let Some(reason) = reason else {
            return;
        };
        let again = std::mem::take(&mut machine.asked_again);
        if machine.diagnosis.is_some() && !again {
            return;
        }
        machine.diagnosis = Some(Diagnosis { reason: reason.clone(), line: None });
        let explain = crate::platform::launch::explainer(cx);
        let host = host.to_string();
        let asked = cx.background_executor().spawn({
            let (host, reason) = (host.clone(), reason.clone());
            async move { explain(&host, &reason, again) }
        });
        cx.spawn(async move |this, cx| {
            let line = asked.await;
            this.update(cx, |this, cx| {
                let diagnosis = this.machines.get_mut(&host).and_then(|m| m.diagnosis.as_mut());
                if let Some(diagnosis) = diagnosis.filter(|d| d.reason == reason) {
                    diagnosis.line = line;
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    /// The user wants `host` tried again: what was found out may have changed.
    fn note_asked_again(&mut self, host: &str) {
        if let Some(machine) = self.machines.get_mut(host) {
            machine.asked_again = matches!(machine.life.status(), MachineStatus::Error(_));
        }
    }

    /// The dot `id` shows: this Mac's is always green.
    pub fn dot(&self, id: &MachineId) -> Dot {
        match id {
            MachineId::Local => shelbi_app::launch::machines::LOCAL_DOT,
            MachineId::Host(host) => self.status(host).dot(),
        }
    }

    /// Whether `host` is held (anything but a recent machine).
    pub fn is_held(&self, host: &str) -> bool {
        self.status(host).is_held()
    }

    /// The hosts held, in order.
    pub fn held(&self) -> Vec<String> {
        self.machines
            .iter()
            .filter(|(_, m)| m.life.status().is_held())
            .map(|(host, _)| host.clone())
            .collect()
    }

    /// `host`'s connection, while held and connected once: what a window
    /// opening a tab there adopts (the same link).
    pub fn remote(&self, host: &str) -> Option<&RemoteWindow> {
        self.machines.get(host)?.remote.as_ref()
    }

    /// Which connect the hold on `host` is from: another number each time it
    /// is connected, `None` while it isn't held. A link that dropped and came
    /// back is the same connect.
    pub fn visit(&self, host: &str) -> Option<u64> {
        let machine = self.machines.get(host)?;
        machine.remote.as_ref().map(|_| machine.visit)
    }

    /// The failure behind `host`'s error (ssh's reason), while it's red.
    pub fn cause(&self, host: &str) -> Option<&RemoteError> {
        self.machines.get(host)?.life.cause()
    }

    /// Whether a connect, probe or far action for `host` is in the air (a
    /// machine screen's button waits).
    pub fn busy(&self, host: &str) -> bool {
        self.machines
            .get(host)
            .is_some_and(|m| m.flight.is_some() || m.life.connecting() || m.acting > 0)
    }

    /// How long `host`'s first connect has been running, while it's
    /// [`MachineStatus::Connecting`].
    pub fn connecting_for(&self, host: &str) -> Option<Duration> {
        let machine = self.machines.get(host)?;
        (*machine.life.status() == MachineStatus::Connecting)
            .then(|| self.clock.now().saturating_duration_since(machine.life.since()))
    }

    /// How long ago `host`'s link went down, while it's down.
    pub fn down_for(&self, host: &str) -> Option<Duration> {
        let down = self.machines.get(host)?.life.down_since()?;
        Some(self.clock.now().saturating_duration_since(down))
    }

    /// The listing `host` gave when it didn't open natively, while it's
    /// [`MachineError::NotNative`].
    pub fn not_native_listing(&self, host: &str) -> Option<&RemoteListing> {
        let machine = self.machines.get(host)?;
        matches!(machine.life.status(), MachineStatus::Error(MachineError::NotNative { .. }))
            .then_some(machine.not_native.as_ref())
            .flatten()
    }

    /// The line `host`'s tabs show in place of the shell when it no longer
    /// opens natively (it changed while open): Reopen decides again.
    pub fn changed(&self, host: &str) -> Option<SharedString> {
        match self.machines.get(host)?.life.status() {
            MachineStatus::Error(MachineError::Changed { notice }) => Some(notice.clone().into()),
            _ => None,
        }
    }

    /// Whether `host`'s link is watched (the one watch per machine).
    #[cfg_attr(not(test), allow(dead_code))] // The switcher and machine screens' (`ms-switcher-ui`, `ms-machine-screens`).
    pub fn is_watched(&self, host: &str) -> bool {
        self.machines.get(host).is_some_and(|m| m.watch.is_some())
    }

    /// How many machines have a watch running.
    #[cfg(test)]
    pub fn watches(&self) -> usize {
        self.machines.values().filter(|m| m.watch.is_some()).count()
    }

    /// How many probes `host`'s watch has started.
    #[cfg(test)]
    pub fn probes(&self, host: &str) -> usize {
        self.probes.get(host).copied().unwrap_or(0)
    }

    /// How many connects `host` flew.
    #[cfg(test)]
    pub fn connects(&self, host: &str) -> usize {
        self.connects.get(host).copied().unwrap_or(0)
    }

    /// How many listing refreshes `host` started.
    #[cfg(test)]
    pub fn listings(&self, host: &str) -> usize {
        self.listings.get(host).copied().unwrap_or(0)
    }

    // ----- connecting -----

    /// Connect to `session`'s host (a pick on the New tab or the Connect
    /// dialog, a restored or reopened tab): its listing decides, then its
    /// link opens, off the UI thread ([`crate::views::remote_session::reach_with`],
    /// over the app's [`crate::views::remote_session::HostLinks`]). One
    /// connect per host at a time: an ask while one is in flight joins it,
    /// and `done` gets its result either way. A connect that gets through
    /// holds the machine, starts its watch and remembers it as a recent
    /// machine; one that fails leaves it red with why.
    pub fn connect(&mut self, session: RemoteSession, done: Waiter, cx: &mut Context<Self>) {
        let host = session.host.clone();
        self.connect_to(host, Target::Session(session), done, cx);
    }

    /// [`Self::connect`], over the listing its host just gave.
    pub fn connect_listed(&mut self, session: RemoteSession, listing: RemoteListing, done: Waiter, cx: &mut Context<Self>) {
        let host = session.host.clone();
        self.connect_to(host, Target::Listed(session, Box::new(listing)), done, cx);
    }

    /// Connect to the machine `host` itself (`ms-switcher-ui`: a hollow or
    /// red pick in the machine switcher, which names no project): its
    /// listing decides as [`Self::connect`]'s does, and its link checks the
    /// project the listing names first. Joins a connect already in the air,
    /// as any connect does.
    pub fn connect_machine(&mut self, host: &str, done: Waiter, cx: &mut Context<Self>) {
        self.connect_to(host.to_string(), Target::Machine(host.to_string()), done, cx);
    }

    /// Try `host` again now (a red pick in the switcher): a held link is
    /// probed at once; a machine whose connect never got through connects
    /// again. Nothing happens while a connect or probe is already in the
    /// air (it answers sooner), or for one connected now.
    pub fn retry(&mut self, host: &str, cx: &mut Context<Self>) {
        self.note_asked_again(host);
        match self.machines.get(host) {
            Some(machine) if machine.flight.is_some() => {}
            Some(machine) if machine.remote.is_some() => {
                if !matches!(machine.life.status(), MachineStatus::Connected) {
                    self.probe_now(host, cx);
                }
            }
            _ => self.connect_machine(host, Box::new(|_, _| {}), cx),
        }
    }

    fn connect_to(&mut self, host: String, target: Target, done: Waiter, cx: &mut Context<Self>) {
        let now = self.clock.now();
        self.note_asked_again(&host);
        let machine = self.machines.entry(host).or_insert_with(|| Machine::new(now));
        machine.waiters.push(done);
        match machine.flight {
            Some(Flight::Connect(_)) => {}
            // It starts when the probe lands (the first ask's target).
            Some(Flight::Probe(_)) => {
                machine.connect_next.get_or_insert(target);
            }
            None => self.start_connect(target, cx),
        }
        cx.notify();
    }

    fn start_connect(&mut self, target: Target, cx: &mut Context<Self>) {
        let now = self.clock.now();
        let host = match &target {
            Target::Session(session) | Target::Listed(session, _) => session.host.clone(),
            Target::Machine(host) => host.clone(),
        };
        let offline = self.offline(&host);
        let Some(machine) = self.machines.get_mut(&host) else {
            return;
        };
        if offline.is_some() {
            machine.life.tailnet_says(offline, now);
        }
        let Some(attempt) = machine.life.begin_connect(now) else {
            return;
        };
        machine.flight = Some(Flight::Connect(attempt));
        #[cfg(test)]
        {
            *self.connects.entry(host.clone()).or_default() += 1;
        }
        let connector = crate::platform::launch::services(cx).remote;
        let links = crate::views::remote_session::host_links(cx);
        let reach = cx.background_executor().spawn({
            let connector = connector.clone();
            async move {
                use crate::views::remote_session::{reach_listed, reach_machine, reach_with};
                match target {
                    Target::Session(session) => {
                        let reached = reach_with(&session, connector, &*links.0);
                        (reached, Some(session))
                    }
                    Target::Listed(session, listing) => {
                        let reached = reach_listed(&session, *listing, connector, &*links.0);
                        (reached, Some(session))
                    }
                    Target::Machine(host) => reach_machine(&host, connector, &*links.0),
                }
            }
        });
        cx.spawn(async move |this, cx| {
            let (reached, session) = reach.await;
            this.update(cx, |this, cx| this.connect_landed(&host, session, connector, attempt, reached, cx))
                .ok();
        })
        .detach();
        self.ensure_looking(cx);
    }

    /// A connect for `session` landed with `reached`.
    fn connect_landed(
        &mut self,
        host: &str,
        session: Option<RemoteSession>,
        connector: Arc<dyn shelbi_app::launch::remote::RemoteConnector>,
        attempt: Attempt,
        reached: Reached,
        cx: &mut Context<Self>,
    ) {
        let now = self.clock.now();
        let host = host.to_string();
        let Some(machine) = self.machines.get_mut(&host) else {
            return;
        };
        if machine.flight != Some(Flight::Connect(attempt)) {
            return;
        }
        machine.flight = None;
        let answered = match &reached {
            Reached::Native { .. } | Reached::NotNative { .. } => true,
            Reached::Failed { error, .. } => came_from_the_machine(error),
        };
        let held = match &reached {
            Reached::Native { listing, link } => {
                // A native reach always checked a project's session.
                let session = session.expect("a native reach names its session");
                let landed = machine.life.connected(attempt, now);
                if landed {
                    if !machine.holds(link) {
                        self.visits += 1;
                        machine.visit = self.visits;
                    }
                    machine.setup = None;
                    machine.not_native = None;
                    let session = RemoteWindow::session_from(session, listing);
                    machine.remote = Some(RemoteWindow::new(session, listing.clone(), link.clone(), connector));
                    machine.next_probe = None;
                    remember(&host, cx);
                }
                landed
            }
            Reached::NotNative { notice, listing } => {
                machine.not_native = Some(listing.clone());
                let notice = notice.clone().unwrap_or_else(|| {
                    format!(
                        "Shelbi on {} doesn't open in the full window here.",
                        shelbi_app::remote_window::bare_host(&host)
                    )
                });
                machine.life.not_native(attempt, notice, now)
            }
            Reached::Failed { error, .. } => machine.life.failed(attempt, error, now),
        };
        machine.sync_link();
        tracing::info!(host, status = ?machine.life.status(), "a machine connect landed");
        if answered {
            note_answer(&host, self.clock.wall().into(), self.watching, cx);
        }
        let waiters = std::mem::take(&mut machine.waiters);
        let told = held.then_some(reached);
        for waiter in waiters {
            let told = told.clone();
            cx.defer(move |cx| waiter(told, cx));
        }
        if held {
            cx.emit(MachineEvent::Listed(host.clone()));
        }
        let is_held = machine.remote.is_some();
        self.find_out_more(&host, cx);
        if is_held {
            self.ensure_watch(&host, cx);
        } else {
            // A first connect that failed: let go if no window is on it now.
            cx.defer(sweep);
        }
        cx.notify();
    }

    /// A window took `remote` in without connecting through here (a tab
    /// dragged in or torn off, a test's window): the registry holds it too,
    /// so the host has its one watch. A host already held over the same link
    /// keeps its state (a stopped daemon, a change) and takes the newer listing; one
    /// over another link, or not held, starts over connected.
    pub fn adopt(&mut self, remote: &RemoteWindow, cx: &mut Context<Self>) {
        let now = self.clock.now();
        let host = remote.host().to_string();
        let machine = self.machines.entry(host.clone()).or_insert_with(|| Machine::new(now));
        let same_link = machine.holds(&remote.link);
        if !same_link {
            self.visits += 1;
            machine.visit = self.visits;
        }
        match &mut machine.remote {
            Some(held) if same_link => {
                held.listing = remote.listing.clone();
                held.session.user = remote.session.user.clone();
                held.session.project = remote.session.project.clone();
            }
            _ => machine.remote = Some(remote.bare()),
        }
        if !(same_link && machine.life.status().is_held()) && machine.flight.is_none() {
            if let Some(attempt) = machine.life.begin_connect(now) {
                machine.life.connected(attempt, now);
                machine.next_probe = None;
            }
        }
        machine.sync_link();
        if let Some(sessions) = remote.sessions() {
            add_pane(machine, sessions);
        }
        self.ensure_watch(&host, cx);
        self.ensure_looking(cx);
        cx.notify();
    }

    /// A window made a pane connector for one of `host`'s projects (it shows
    /// that project now): the watch reads what its reconnects were refused.
    pub fn add_panes(&mut self, host: &str, sessions: &Arc<RemoteSessionConnector>) {
        if let Some(machine) = self.machines.get_mut(host) {
            add_pane(machine, sessions);
        }
    }

    // ----- the watch -----

    fn ensure_watch(&mut self, host: &str, cx: &mut Context<Self>) {
        if !self.watching {
            return;
        }
        let Some(machine) = self.machines.get_mut(host) else {
            return;
        };
        if machine.watch.is_some() || machine.remote.is_none() {
            return;
        }
        let host = host.to_string();
        machine.watch = Some(cx.spawn(async move |this, cx| loop {
            let Ok(Some(wait)) = this.update(cx, |this, cx| this.watch_step(&host, cx)) else {
                return;
            };
            cx.background_executor().timer(wait).await;
        }));
    }

    /// One look at `host`'s link: notice a wake (every held link is probed
    /// at once), let the grace run out, and probe when it's due. `None` ends
    /// the watch (the machine was let go); else how long until the next look.
    fn watch_step(&mut self, host: &str, cx: &mut Context<Self>) -> Option<Duration> {
        let (now, wall) = (self.clock.now(), self.clock.wall());
        if self.wake.tick(now, wall) {
            tracing::info!("the clock jumped (a wake from sleep?): probing every held link");
            self.woke(cx);
        }
        let machine = self.machines.get_mut(host)?;
        if !machine.life.status().is_held() || machine.remote.is_none() {
            machine.watch = None;
            return None;
        }
        if machine.life.tick(now) {
            tracing::info!(host, "a dropped link stayed down past the grace");
            cx.notify();
            self.find_out_more(host, cx);
        }
        let machine = self.machines.get_mut(host)?;
        if machine.flight.is_none() && machine.note_lost(host, now) {
            cx.notify();
        }
        let the_daemons = self.tailnet.daemon && machine.life.status().offline().is_some();
        let due = machine.next_probe.is_none_or(|at| now >= at) && !the_daemons;
        if due && machine.watched() {
            self.start_probe(host, cx);
        }
        Some(REMOTE_WATCH)
    }

    /// Check `host`'s held link off the UI thread, unless a connect or probe
    /// is in the air: a link found down turns the machine yellow at once and
    /// is brought back once the host checks out (never starting its daemon).
    fn start_probe(&mut self, host: &str, cx: &mut Context<Self>) {
        let now = self.clock.now();
        let Some(machine) = self.machines.get_mut(host) else {
            return;
        };
        if machine.flight.is_some() {
            return;
        }
        let Some(remote) = machine.remote.clone() else {
            return;
        };
        if machine.note_lost(host, now) {
            cx.notify();
        }
        let Some(attempt) = machine.life.begin_connect(now) else {
            return;
        };
        machine.flight = Some(Flight::Probe(attempt));
        #[cfg(test)]
        {
            *self.probes.entry(host.to_string()).or_default() += 1;
        }
        let probe = cx.background_executor().spawn(async move {
            RemoteWindow::probe(&remote.link, remote.remote.as_ref(), &remote.session)
        });
        let host = host.to_string();
        cx.spawn(async move |this, cx| {
            let probed = probe.await;
            this.update(cx, |this, cx| this.probed(&host, attempt, probed, cx)).ok();
        })
        .detach();
    }

    /// A probe of `host` came back with `probed`: `Ok(true)` the link was
    /// down and is up again, `Ok(false)` it was up (a pane may still have
    /// found the far daemon stopped), `Err` why it couldn't come back.
    fn probed(&mut self, host: &str, attempt: Attempt, probed: Result<bool, RemoteError>, cx: &mut Context<Self>) {
        let now = self.clock.now();
        let Some(machine) = self.machines.get_mut(host) else {
            return;
        };
        if machine.flight != Some(Flight::Probe(attempt)) {
            return;
        }
        machine.flight = None;
        let before = machine.life.status().clone();
        let mut relist = false;
        // A link that was up all along says nothing new: the next look asks
        // when it was last heard.
        let answered = match &probed {
            Ok(reconnected) => *reconnected,
            Err(error) => came_from_the_machine(error),
        };
        match probed {
            Ok(reconnected) => {
                let refused = if reconnected { None } else { machine.pane_refusal() };
                match refused {
                    Some(error) => machine.life.failed(attempt, &error, now),
                    None => machine.life.connected(attempt, now),
                };
                if reconnected {
                    tracing::info!(host, "a held link is back up");
                    cx.emit(MachineEvent::Reconnected(host.to_string()));
                }
                // Projects may have come or gone while it was down.
                relist = reconnected;
            }
            Err(error) => {
                machine.life.failed(attempt, &error, now);
            }
        }
        machine.next_probe = machine
            .life
            .retries_on_its_own()
            .then(|| now + machine.life.retry_delay());
        machine.sync_link();
        if *machine.life.status() != before {
            tracing::info!(host, status = ?machine.life.status(), "a held machine's status changed");
        }
        if answered {
            note_answer(host, self.clock.wall().into(), self.watching, cx);
        }
        let next = machine.connect_next.take();
        let recheck = next.is_none() && std::mem::take(&mut machine.recheck);
        self.find_out_more(host, cx);
        if let Some(target) = next {
            self.start_connect(target, cx);
        } else if recheck {
            self.start_probe(host, cx);
        }
        if relist {
            self.refresh_listing(host, cx);
        }
        cx.notify();
    }

    /// Read `host`'s listing again (off the UI thread: `ssh`), when it's
    /// held: its projects may have come or gone. One that loads replaces the
    /// held listing and tells the windows ([`MachineEvent::Listed`]); one
    /// that fails changes nothing (a window drops no tab for it). One read
    /// at a time per host; a later ask while one is in the air is the same
    /// read.
    pub fn refresh_listing(&mut self, host: &str, cx: &mut Context<Self>) {
        let Some(machine) = self.machines.get_mut(host) else {
            return;
        };
        let Some(remote) = machine.remote.clone() else {
            return;
        };
        if machine.listing_read {
            return;
        }
        machine.listing_read = true;
        #[cfg(test)]
        {
            *self.listings.entry(host.to_string()).or_default() += 1;
        }
        let read = cx.background_executor().spawn({
            let (connector, host) = (remote.remote.clone(), host.to_string());
            async move { connector.listing(&host) }
        });
        let host = host.to_string();
        cx.spawn(async move |this, cx| {
            let listing = read.await;
            this.update(cx, |this, cx| this.listing_landed(&host, &remote.link, listing, cx))
                .ok();
        })
        .detach();
    }

    /// `project` on `host` was renamed from here: the held listing says so at
    /// once, and the windows take it ([`MachineEvent::Listed`]).
    pub fn relabel_project(&mut self, host: &str, project: &str, label: &str, cx: &mut Context<Self>) {
        let held = self.machines.get_mut(host).and_then(|m| m.remote.as_mut());
        let Some(listed) = held.and_then(|r| r.listing.projects.iter_mut().find(|p| p.name == project)) else {
            return;
        };
        listed.label = Some(label.to_string());
        cx.emit(MachineEvent::Listed(host.to_string()));
        cx.notify();
    }

    /// A listing read for `host` over `link` came back.
    fn listing_landed(
        &mut self,
        host: &str,
        link: &Arc<shelbi_app::launch::link::HostLink>,
        listing: Result<shelbi_app::launch::RemoteListing, RemoteError>,
        cx: &mut Context<Self>,
    ) {
        let Some(machine) = self.machines.get_mut(host) else {
            return;
        };
        machine.listing_read = false;
        // Let go (or held over another link) meanwhile: not this hold's.
        let Some(held) = machine.remote.as_mut().filter(|held| Arc::ptr_eq(&held.link, link)) else {
            return;
        };
        match listing {
            Ok(listing) => {
                held.listing = listing;
                note_answer(host, self.clock.wall().into(), self.watching, cx);
                cx.emit(MachineEvent::Listed(host.to_string()));
                cx.notify();
            }
            Err(error) => tracing::info!(host, %error, "a listing refresh failed: the tabs stay as they are"),
        }
    }

    /// The machine woke from sleep (a clock jump, or the OS said so): every
    /// held link is probed now rather than at its next turn, and one that
    /// was retrying gets a fresh grace.
    pub fn woke(&mut self, cx: &mut Context<Self>) {
        let now = self.clock.now();
        let due: Vec<String> = self
            .machines
            .iter_mut()
            .filter(|(_, m)| m.remote.is_some() && m.flight.is_none())
            .filter_map(|(host, m)| {
                let probe = m.life.woke(now);
                if probe {
                    m.next_probe = None;
                    m.sync_link();
                }
                probe.then(|| host.clone())
            })
            .collect();
        // What Tailscale said before the sleep is old news.
        self.tailnet.woke = true;
        self.tailnet.ask_at = None;
        self.ensure_looking(cx);
        for host in due {
            self.start_probe(&host, cx);
        }
        cx.notify();
    }

    /// Probe `host` now (Try Now), when it's held.
    pub fn probe_now(&mut self, host: &str, cx: &mut Context<Self>) {
        if let Some(machine) = self.machines.get_mut(host) {
            machine.next_probe = None;
        }
        self.start_probe(host, cx);
    }

    // ----- Tailscale -----

    /// A view lists machines for as long as it keeps what this returns: what
    /// Tailscale says is kept up to date for it, held machines or not.
    pub fn show_machines(&mut self, cx: &mut Context<Self>) -> Rc<()> {
        let shown = self.tailnet.shown.upgrade().unwrap_or_default();
        self.tailnet.shown = Rc::downgrade(&shown);
        // It may have been installed since.
        self.tailnet.ask_at = None;
        self.ensure_looking(cx);
        shown
    }

    fn ensure_looking(&mut self, cx: &mut Context<Self>) {
        if !self.watching || self.tailnet.looking.is_some() {
            return;
        }
        self.tailnet.looking = Some(cx.spawn(async move |this, cx| loop {
            let Ok(Some(look)) = this.update(cx, |this, cx| this.tailnet_look(cx)) else {
                return;
            };
            let looked = look.await;
            if this.update(cx, |this, cx| this.tailnet_looked(looked, cx)).is_err() {
                return;
            }
            cx.background_executor().timer(REMOTE_WATCH).await;
        }));
    }

    /// Note which machines just answered, then read what every process says,
    /// off the UI thread. `None` ends the loop: nothing shows a machine.
    fn tailnet_look(&mut self, cx: &mut Context<Self>) -> Option<Task<Looked>> {
        let is_held = self.machines.values().any(|m| m.life.status().is_held());
        if !is_held && self.tailnet.shown.strong_count() == 0 {
            self.tailnet.looking = None;
            return None;
        }
        let links: Vec<_> = self
            .machines
            .iter()
            .filter_map(|(host, m)| Some((host.clone(), m.remote.as_ref()?.link.clone())))
            .collect();
        let (reader, wall) = (self.tailnet.reader.clone(), self.wall());
        Some(cx.background_executor().spawn(async move {
            for (host, link) in links {
                // The keepalive hears from it every 10 seconds, so one look in
                // each of those finds it just heard from.
                if let Some(silent) = link.silent_for().filter(|silent| *silent <= REMOTE_WATCH) {
                    tailnet::note_answer_at(&host, wall - silent);
                }
            }
            Looked {
                file: reader.lock().unwrap_or_else(|e| e.into_inner()).read_at(wall),
                daemon: shelbi_state::daemon_lock_held(),
            }
        }))
    }

    /// A look came back: every held machine hears what Tailscale says, and
    /// one that is no longer offline is tried at once.
    fn tailnet_looked(&mut self, looked: Looked, cx: &mut Context<Self>) {
        let now = self.clock.now();
        let is_same = match (&self.tailnet.file, &looked.file) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            (None, None) => true,
            _ => false,
        };
        self.tailnet.file = looked.file;
        self.tailnet.daemon = looked.daemon;
        let mut changed = !is_same;
        let mut back = Vec::new();
        let held = self.held();
        for host in held {
            let offline = self.offline(&host);
            let Some(machine) = self.machines.get_mut(&host) else {
                continue;
            };
            let before = machine.life.status().clone();
            if machine.life.tailnet_says(offline, now) {
                back.push(host.clone());
            }
            let status = machine.life.status();
            if *status == before {
                continue;
            }
            changed = true;
            if before.offline().is_none() && status.offline().is_some() {
                machine.next_probe = Some(now + machine.life.retry_delay());
            }
            tracing::info!(host, ?status, "Tailscale changed a machine's status");
            machine.sync_link();
        }
        for host in back {
            if self.remote(&host).is_some() {
                self.probe_now(&host, cx);
            } else {
                self.start_connect(Target::Machine(host.clone()), cx);
                cx.emit(MachineEvent::CameBack(host));
            }
        }
        if changed {
            cx.notify();
        }
        self.ask_tailscale(cx);
    }

    /// Read Tailscale's status when it's due and no daemon does. However many
    /// windows or apps are open, it runs once (`refresh_if_due`).
    fn ask_tailscale(&mut self, cx: &mut Context<Self>) {
        let now = self.clock.now();
        if self.tailnet.daemon {
            self.tailnet.woke = false;
            return;
        }
        if self.tailnet.asking || self.tailnet.ask_at.is_some_and(|at| now < at) {
            return;
        }
        self.tailnet.asking = true;
        let woke = std::mem::take(&mut self.tailnet.woke);
        let ask = cx.background_executor().spawn(async move {
            let asked = if woke { tailnet::refresh_after_wake() } else { tailnet::refresh_if_due() };
            // It may say to sign in to a machine another way.
            shelbi_orchestrator::tailscale_ssh::settle_without_daemon();
            match asked {
                Ok(refresh) => refresh.wait(),
                Err(error) => {
                    tracing::debug!(%error, "couldn't read Tailscale's status");
                    tailnet::POLL
                }
            }
        });
        cx.spawn(async move |this, cx| {
            let wait = ask.await;
            this.update(cx, |this, _| {
                this.tailnet.asking = false;
                // After a wake meanwhile, it is asked again at once.
                if !this.tailnet.woke {
                    this.tailnet.ask_at = Some(this.clock.now() + wait);
                }
            })
            .ok();
        })
        .detach();
    }

    // ----- the user's actions -----

    /// What Install Shelbi or Update Shelbi would do on `host`, when its error
    /// is one of those fixes.
    fn setup_kind(&self, host: &str) -> Option<SetupKind> {
        self.cause(host)
            .and_then(RemoteError::setup)
            .or_else(|| self.not_native_listing(host).and_then(RemoteListing::setup))
    }

    /// Install Shelbi or Update Shelbi on `host`: only ever for a press of
    /// that button on its machine screen. One at a time.
    pub fn begin_setup(&mut self, host: &str, cx: &mut Context<Self>) {
        let Some(kind) = self.setup_kind(host) else {
            return;
        };
        let Some(machine) = self.machines.get_mut(host).filter(|m| m.setup.is_none()) else {
            return;
        };
        let (setup, changed) = crate::views::host_setup::begin(host, kind, cx);
        let host = host.to_string();
        let follow = cx.spawn(async move |this, cx| loop {
            crate::views::host_setup::turn(&changed, cx.background_executor()).await;
            if !this.update(cx, |this, cx| this.setup_moved(&host, cx)).unwrap_or(false) {
                return;
            }
        });
        machine.setup = Some((setup, follow));
        cx.notify();
    }

    /// `host`'s setup changed, or its clock ran. Once it's done the host is
    /// connected again. Returns whether there's still one to follow.
    fn setup_moved(&mut self, host: &str, cx: &mut Context<Self>) -> bool {
        let Some(machine) = self.machines.get_mut(host) else {
            return false;
        };
        let Some((setup, _)) = &machine.setup else {
            return false;
        };
        setup.tick(Instant::now());
        cx.notify();
        if *setup.flow().phase() != Phase::Done {
            return true;
        }
        if let Some((_, follow)) = machine.setup.take() {
            // This is that task: it ends by itself.
            follow.detach();
        }
        self.retry(host, cx);
        cx.emit(MachineEvent::SetUp(host.to_string()));
        false
    }

    /// `host`'s setup as its machine screen shows it.
    pub fn setup(&self, host: &str) -> Option<SetupFlow> {
        Some(self.machines.get(host)?.setup.as_ref()?.0.flow())
    }

    /// The setup's clock, with its last look long ago.
    #[cfg(test)]
    pub fn setup_look_now(&self, host: &str) {
        let setup = self.machines.get(host).and_then(|m| m.setup.as_ref()).expect("a setup");
        setup.0.tick(Instant::now() + shelbi_app::launch::setup::IDLE_POLL);
    }

    /// A button of `host`'s checklist. Returns what Copy Details copies.
    pub fn press_setup(&mut self, host: &str, press: SetupPress) -> Option<String> {
        self.machines.get(host)?.setup.as_ref()?.0.press(press)
    }

    /// Start Shelbi on `host` (only ever on the user's say-so: the machine
    /// screen's button), then bring its link back up. A machine whose first
    /// connect found the daemon stopped (nothing held yet) only has it
    /// started: the window that asked connects again once it's up. `None`
    /// for a host the registry doesn't know.
    pub fn start_daemon(&mut self, host: &str, cx: &mut Context<Self>) -> Option<Task<Result<(), RemoteError>>> {
        let Some(remote) = self.remote(host).cloned() else {
            let connector = crate::platform::launch::services(cx).remote;
            let machine = self.machines.get_mut(host)?;
            machine.acting += 1;
            cx.notify();
            let host = host.to_string();
            let work = cx.background_executor().spawn({
                let host = host.clone();
                async move { connector.start_daemon(&host) }
            });
            return Some(cx.spawn(async move |this, cx| {
                let result = work.await;
                let _ = this.update(cx, |this, cx| {
                    if let Some(machine) = this.machines.get_mut(&host) {
                        machine.acting = machine.acting.saturating_sub(1);
                    }
                    if result.is_ok() {
                        note_answer(&host, this.clock.wall().into(), this.watching, cx);
                    }
                    cx.notify();
                });
                result
            }));
        };
        let work = cx.background_executor().spawn(async move {
            remote.remote.start_daemon(&remote.session.host)?;
            remote
                .link
                .connect(&|| shelbi_app::remote_window::reconnect_check(remote.remote.as_ref(), &remote.session, &remote.link))
                .map(|_| ())
        });
        Some(self.after_action(host, work, cx))
    }

    /// Sign In: the user wants `host` again after refusing a sign-in, so its
    /// link may ask once more. `None` when it isn't held.
    pub fn sign_in(&mut self, host: &str, cx: &mut Context<Self>) -> Option<Task<Result<(), RemoteError>>> {
        let remote = self.remote(host)?.clone();
        let work = cx.background_executor().spawn(async move {
            remote.link.allow_sign_in();
            remote
                .link
                .connect(&|| shelbi_app::remote_window::reconnect_check(remote.remote.as_ref(), &remote.session, &remote.link))
                .map(|_| ())
        });
        Some(self.after_action(host, work, cx))
    }

    /// A far action on `host` that brings its link back up: its outcome sets
    /// the machine's state (green, or what still stands in the way), and the
    /// result is handed on (the window that asked says so).
    fn after_action(
        &mut self,
        host: &str,
        work: Task<Result<(), RemoteError>>,
        cx: &mut Context<Self>,
    ) -> Task<Result<(), RemoteError>> {
        if let Some(machine) = self.machines.get_mut(host) {
            machine.acting += 1;
        }
        cx.notify();
        let host = host.to_string();
        cx.spawn(async move |this, cx| {
            let result = work.await;
            let _ = this.update(cx, |this, cx| {
                if let Some(machine) = this.machines.get_mut(&host) {
                    machine.acting = machine.acting.saturating_sub(1);
                }
                this.action_landed(&host, &result, cx);
                cx.notify();
            });
            result
        })
    }

    fn action_landed(&mut self, host: &str, result: &Result<(), RemoteError>, cx: &mut Context<Self>) {
        let now = self.clock.now();
        if result.as_ref().err().is_none_or(came_from_the_machine) {
            note_answer(host, self.clock.wall().into(), self.watching, cx);
        }
        let Some(machine) = self.machines.get_mut(host) else {
            return;
        };
        if !machine.life.status().is_held() {
            return;
        }
        if machine.flight.is_some() {
            // What's in the air started before the action: look again after.
            machine.recheck = true;
            if result.is_ok() {
                cx.emit(MachineEvent::Reconnected(host.to_string()));
            }
            return;
        }
        let Some(attempt) = machine.life.begin_connect(now) else {
            return;
        };
        match result {
            Ok(()) => {
                machine.life.connected(attempt, now);
                machine.next_probe = None;
                cx.emit(MachineEvent::Reconnected(host.to_string()));
            }
            Err(error) => {
                machine.life.failed(attempt, error, now);
            }
        }
        machine.sync_link();
        cx.notify();
    }

    /// Disconnect: let `host` go. Its link is no longer held here (it ends
    /// once no window's tab holds it either: every window drops its hold on
    /// [`MachineEvent::Released`]), its watch stops, a connect in flight is
    /// dropped when it lands, and it's a recent machine again (hollow). Far
    /// agents and sessions keep running.
    pub fn disconnect(&mut self, host: &str, cx: &mut Context<Self>) {
        self.release(host, cx);
    }

    fn release(&mut self, host: &str, cx: &mut Context<Self>) {
        let now = self.clock.now();
        let Some(machine) = self.machines.get_mut(host) else {
            return;
        };
        tracing::info!(host, "a machine was let go");
        machine.life.release(now);
        machine.sync_link();
        machine.remote = None;
        machine.panes.clear();
        machine.flight = None;
        machine.connect_next = None;
        machine.recheck = false;
        machine.next_probe = None;
        machine.watch = None;
        machine.not_native = None;
        machine.diagnosis = None;
        if let Some((setup, _)) = machine.setup.take() {
            setup.cancel();
        }
        for waiter in std::mem::take(&mut machine.waiters) {
            cx.defer(move |cx| waiter(None, cx));
        }
        cx.emit(MachineEvent::Released(host.to_string()));
        cx.notify();
    }

    /// Let go of each held machine that never connected in this hold and
    /// whose host isn't `in_use` by any window (its tabs all went). One whose
    /// first connect is still in the air is left to land: it turns green if
    /// it gets through, and is let go then if it doesn't
    /// ([`Self::connect_landed`] sweeps again).
    fn sweep(&mut self, in_use: &std::collections::BTreeSet<String>, cx: &mut Context<Self>) {
        let unused: Vec<String> = self
            .machines
            .iter()
            .filter(|(host, m)| {
                m.life.status().is_held()
                    && !m.life.was_up()
                    && m.remote.is_none()
                    && m.flight.is_none()
                    // An install runs to its end, and says how it went.
                    && !m.setup.as_ref().is_some_and(|(s, _)| s.flow().running())
                    && !in_use.contains(*host)
            })
            .map(|(host, _)| host.clone())
            .collect();
        for host in unused {
            self.release(&host, cx);
        }
    }

    /// Hold `host` with its dot `dot` and no link, for a visual check's
    /// switcher (`--visual-figma`: nothing there reaches a host). Green is
    /// connected, yellow connecting, red can't connect (a hollow machine is
    /// a recent one, never held). A red one is offline when Tailscale says so
    /// ([`Self::stage_tailnet`]).
    #[cfg(any(test, feature = "visual-check"))]
    pub fn stage(&mut self, host: &str, dot: shelbi_app::launch::machines::Dot, cx: &mut Context<Self>) {
        use shelbi_app::launch::machines::Dot;
        let now = self.clock.now();
        let offline = self.offline(host);
        let machine = self.machines.entry(host.to_string()).or_insert_with(|| Machine::new(now));
        machine.life = MachineLife::new(now);
        machine.life.tailnet_says(offline, now);
        if dot == Dot::Hollow {
            self.machines.remove(host);
            cx.notify();
            return;
        }
        let Some(attempt) = machine.life.begin_connect(now) else {
            return;
        };
        match dot {
            Dot::Green => {
                machine.life.connected(attempt, now);
            }
            Dot::Red => {
                let error = RemoteError::Unreachable { host: host.into(), reason: "timed out".into() };
                machine.life.failed(attempt, &error, now);
            }
            Dot::Yellow | Dot::Hollow => {}
        }
        cx.notify();
    }

    /// What Tailscale says from here on, with nothing read or run: a visual
    /// check's, or a test's that isn't watching.
    #[cfg(any(test, feature = "visual-check"))]
    pub fn stage_tailnet(&mut self, file: Option<TailnetFile>, cx: &mut Context<Self>) {
        self.tailnet.file = file.map(Arc::new);
        cx.notify();
    }

    /// Stop reading what Tailscale says, with or without a `daemon` running
    /// from here on (a test's): what each machine was last told stands.
    #[cfg(test)]
    pub fn stop_looking(&mut self, daemon: bool) {
        self.tailnet.looking = None;
        self.tailnet.daemon = daemon;
    }

    /// The last reading of what Tailscale says.
    #[cfg(test)]
    pub fn tailnet_file(&self) -> Option<&TailnetFile> {
        self.tailnet.file.as_deref()
    }

    /// `host`'s link checked out now, as a probe would have found it (a
    /// test's).
    #[cfg(test)]
    pub fn connected_now(&mut self, host: &str, cx: &mut Context<Self>) {
        let now = self.clock.now();
        let Some(machine) = self.machines.get_mut(host) else {
            return;
        };
        if let Some(attempt) = machine.life.begin_connect(now) {
            machine.life.connected(attempt, now);
            cx.notify();
        }
    }

    /// `host` failed with `error` now, as a probe would have found it (a
    /// test's).
    #[cfg(test)]
    pub fn fail_now(&mut self, host: &str, error: RemoteError, cx: &mut Context<Self>) {
        let now = self.clock.now();
        let Some(machine) = self.machines.get_mut(host) else {
            return;
        };
        let Some(attempt) = machine.life.begin_connect(now) else {
            return;
        };
        machine.life.failed(attempt, &error, now);
        cx.notify();
    }
}

/// What Tailscale says when each of `offline` was last seen that many hours
/// ago and each of `online` is online, for [`MachineRegistry::stage_tailnet`].
#[cfg(any(test, feature = "visual-check"))]
pub fn staged_tailnet(offline: &[(&str, i64)], online: &[&str], now: DateTime<Utc>) -> TailnetFile {
    let gone = offline.iter().map(|(host, hours)| {
        let seen = now - chrono::TimeDelta::hours(*hours);
        (host.to_string(), serde_json::json!({ "peer": host, "tailscale": "offline", "last_seen": seen }))
    });
    let here = online
        .iter()
        .map(|host| (host.to_string(), serde_json::json!({ "peer": host, "tailscale": "online" })));
    let hosts: serde_json::Map<String, serde_json::Value> = gone.chain(here).collect();
    serde_json::from_value(serde_json::json!({
        "version": 1, "checked_at": now, "every_secs": 3600, "backend": "running", "hosts": hosts,
    }))
    .expect("a file of the current version")
}

/// Whether `error` is the machine's own answer: a command ran there.
fn came_from_the_machine(error: &RemoteError) -> bool {
    match error {
        RemoteError::InvalidHost(_)
        | RemoteError::Unreachable { .. }
        | RemoteError::AuthFailed { .. }
        | RemoteError::NeedsApproval { .. }
        | RemoteError::HostKey { .. } => false,
        RemoteError::NoShelbi { .. }
        | RemoteError::VersionMismatch { .. }
        | RemoteError::DaemonStopped { .. }
        | RemoteError::NoLongerNative { .. }
        | RemoteError::Failed(_) => true,
    }
}

/// Tell every Shelbi process that `host` just answered (off the UI thread: a
/// file). Only from a registry that's `watching`, as only that one reads the
/// file: a test's that isn't may have another test's home mounted.
fn note_answer(host: &str, at: DateTime<Utc>, watching: bool, cx: &mut App) {
    if !watching {
        return;
    }
    let host = host.to_string();
    cx.background_executor()
        .spawn(async move { tailnet::note_answer_at(&host, at) })
        .detach();
}

fn add_pane(machine: &mut Machine, sessions: &Arc<RemoteSessionConnector>) {
    machine.panes.retain(|pane| pane.strong_count() > 0);
    if !machine.panes.iter().any(|pane| pane.as_ptr() == Arc::as_ptr(sessions)) {
        machine.panes.push(Arc::downgrade(sessions));
    }
}

/// Remember `host` as a recent machine (off the UI thread: a file write),
/// in the store the app's launch services name (a test's: none, or its own).
fn remember(host: &str, cx: &mut App) {
    let recents = crate::platform::launch::services(cx).recents;
    let host = host.to_string();
    cx.background_executor()
        .spawn(async move {
            if let Err(error) = recents.remember_machine(&host, chrono::Utc::now()) {
                tracing::warn!(host, %error, "couldn't remember a recent machine");
            }
        })
        .detach();
}
