//! [`Core`]: the one object the app holds.
//!
//! It owns the store, the tokio runtime and each machine's connection. The
//! app reads [`Core::machines`] to draw, and hears [`CoreListener`] when
//! anything changed. Calls that wait on a machine (adding one, probing a
//! Tailscale SSH machine's key) block, so the app makes them off its main
//! thread; everything else returns at once and reports through the listener.
//!
//! The app calls [`Core::connect_all`] when it comes to the front and
//! [`Core::disconnect_all`] when it leaves. Nothing stays connected in the
//! background: iOS would suspend it within seconds anyway, and the sessions
//! keep running on the machines.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use shelbi_client_core::{RemoteClient, RemoteEvent};
use shelbi_remote_api::pairing::{PairRequest, PairingCode};
use shelbi_remote_api::{ClientHello, ZenState};
use tokio::runtime::{Handle, Runtime};
use tokio_util::sync::CancellationToken;

use crate::code::{self, PairingOffer};
use crate::error::CoreError;
use crate::hostkey::KnownKey;
use crate::keys::PhoneKeys;
use crate::link::{self, Link, Progress, Reads};
use crate::pair::{self, PairError};
use crate::reach;
use crate::ssh;
use crate::state::{state_for, About, ConnectStep, ConnectionState, Failure, NEEDS, USES};
use crate::store::{Machine, ProjectSummary, Store, Summary};

/// Told when anything the app draws has changed: read [`Core::machines`]
/// again. Called from any thread.
#[uniffi::export(with_foreign)]
pub trait CoreListener: Send + Sync {
    fn machines_changed(&self);
}

/// One machine, as the app draws it.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct MachineView {
    pub id: String,
    pub name: String,
    pub user: String,
    pub port: u16,
    /// The address it last answered at, or the best one.
    pub address: String,
    /// How it is reached, in words ("Tailscale", "Local network").
    pub reach: String,
    pub tailscale_ssh: bool,
    /// Likely a Mac (a `.local` address): it has to be awake with Remote
    /// Login on.
    pub looks_like_mac: bool,
    pub state: ConnectionState,
    /// When it last answered, Unix seconds.
    pub last_answered: Option<i64>,
    pub shelbi_version: Option<String>,
    /// Its last summary. Current when `state` is connected; otherwise what
    /// it last sent.
    pub summary: Option<SummaryView>,
    /// The name it knows this phone by. Empty on Tailscale SSH.
    pub device: String,
    /// Its host key, shortened.
    pub host_key: String,
}

/// A machine's summary.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct SummaryView {
    /// When it was read, Unix seconds.
    pub at: i64,
    pub daemon_running: bool,
    pub working: u32,
    pub needs_you: u32,
    pub projects: Vec<ProjectView>,
}

/// One project in a summary.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct ProjectView {
    pub name: String,
    pub label: String,
    pub zen: Zen,
    pub working: u32,
    pub needs_you: u32,
    pub in_review: u32,
    pub running_jobs: u32,
    /// It couldn't be read on the machine.
    pub unreadable: bool,
}

/// Zen Mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum Zen {
    Off,
    On,
    Paused,
}

/// A connection's bookkeeping. `generation` changes with every new attempt
/// (and every stop), so a late result from an older one is dropped.
#[derive(Default)]
struct Live {
    state: Option<ConnectionState>,
    generation: u64,
    cancel: CancellationToken,
    link: Option<Link>,
    connected_at: Option<Instant>,
    /// Reconnects in a row after a connection dropped soon after opening.
    retries: u32,
}

/// Reconnects tried on their own after a connection drops, before the app
/// waits for the user (or its next time in front).
const MAX_RETRIES: u32 = 3;

struct Shared {
    store: Mutex<Store>,
    live: Mutex<HashMap<String, Live>>,
    keys: Arc<dyn PhoneKeys>,
    listener: Arc<dyn CoreListener>,
    phone_name: String,
    hello: ClientHello,
    rt: Handle,
    foreground: AtomicBool,
    adding: Mutex<CancellationToken>,
    next_tag: AtomicU64,
    /// Every attempt's generation, across machines, so an attempt's late
    /// result never matches another one's, even after its machine was
    /// removed and added again under the same id.
    generations: AtomicU64,
}

/// The core.
#[derive(uniffi::Object)]
pub struct Core {
    shared: Arc<Shared>,
    // Last, so it is dropped after everything that spawns on it.
    _rt: Runtime,
}

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

#[uniffi::export]
impl Core {
    /// Open the core over the store in `data_dir`. `phone_name` is what a
    /// machine lists this phone as; `client` and `app_version` go in the
    /// hello (to show on the hub, never to decide what works).
    #[uniffi::constructor]
    pub fn new(
        data_dir: String,
        phone_name: String,
        client: String,
        app_version: String,
        keys: Arc<dyn PhoneKeys>,
        listener: Arc<dyn CoreListener>,
    ) -> Result<Arc<Core>, CoreError> {
        let store = Store::open(data_dir)?;
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("shelbi-core")
            .enable_all()
            .build()
            .map_err(|e| CoreError::Storage {
                message: format!("The app couldn't start its connections: {e}"),
            })?;
        let shared = Arc::new(Shared {
            store: Mutex::new(store),
            live: Mutex::new(HashMap::new()),
            keys,
            listener,
            phone_name,
            hello: ClientHello::new(client, app_version, USES),
            rt: rt.handle().clone(),
            foreground: AtomicBool::new(false),
            adding: Mutex::new(CancellationToken::new()),
            next_tag: AtomicU64::new(0),
            generations: AtomicU64::new(0),
        });
        Ok(Arc::new(Core { shared, _rt: rt }))
    }

    /// Every machine, in the order they were added.
    pub fn machines(&self) -> Vec<MachineView> {
        let store = self.shared.store.lock().unwrap();
        let live = self.shared.live.lock().unwrap();
        store
            .machines()
            .iter()
            .map(|m| view(m, live.get(&m.id)))
            .collect()
    }

    /// One machine.
    pub fn machine(&self, id: String) -> Option<MachineView> {
        let store = self.shared.store.lock().unwrap();
        let live = self.shared.live.lock().unwrap();
        store.get(&id).map(|m| view(m, live.get(&m.id)))
    }

    /// Read a pairing code (scanned or pasted) into what the confirm sheet
    /// shows.
    pub fn read_code(&self, text: String) -> Result<PairingOffer, CoreError> {
        let store = self.shared.store.lock().unwrap();
        code::offer(&text, now(), store.machines())
    }

    /// A Tailscale SSH machine by what was typed: reach it, read the host key
    /// it presents, and offer it with that key to check. Blocks.
    pub fn tailnet_offer(
        &self,
        address: String,
        user: String,
        port: u16,
    ) -> Result<PairingOffer, CoreError> {
        code::check_tailnet_details(&address, &user, port)?;
        let cancel = self.shared.new_add_token();
        let addresses = vec![address.trim().to_string()];
        let probed = self
            .shared
            .rt
            .block_on(ssh::probe_host_key(&addresses, port, &cancel));
        let (key, _) = probed.map_err(|f| connection_error(&f, address.trim()))?;
        let url = code::tailnet_code(&address, &user, port, &key);
        let mut offer = self.read_code(url)?;
        offer.confirm_host_key = true;
        Ok(offer)
    }

    /// Add the machine `offer` describes: on a code with a one-time key,
    /// make this phone's key for it and pair; on Tailscale SSH, just keep
    /// it. Then connect, if the app is still in front (otherwise it connects
    /// with the rest when it comes back). Blocks until paired; answers the
    /// machine's id.
    ///
    /// A machine it replaces goes in the same write that saves the new one,
    /// so a failed save keeps the old one as it was.
    pub fn add(&self, offer: PairingOffer) -> Result<String, CoreError> {
        let shared = &self.shared;
        let code = PairingCode::parse(&offer.code).map_err(|e| CoreError::BadCode {
            message: e.to_string(),
        })?;
        let name = code::name_of(&code);
        if code.is_expired(now().max(0) as u64) {
            return Err(CoreError::Expired {
                message: format!("This code has expired. Show a new one on {name}."),
            });
        }
        let mut machine = Machine {
            id: String::new(),
            name: name.clone(),
            user: code.user.clone(),
            port: code.port,
            addresses: code.addresses.clone(),
            host_keys: code.host_keys.iter().map(KnownKey::from).collect(),
            tailscale_ssh: code.tailscale_ssh,
            device: String::new(),
            key_tag: String::new(),
            public_key: String::new(),
            added_at: now(),
            last_answered: None,
            last_address: None,
            shelbi_version: None,
            summary: None,
        };
        if !code.tailscale_ssh {
            let tag = format!(
                "shelbi-remote.{}.{}",
                now(),
                shared.next_tag.fetch_add(1, Ordering::Relaxed)
            );
            let public = shared
                .keys
                .create(tag.clone())
                .map_err(|e| CoreError::Key {
                    message: e.to_string(),
                })?;
            let request = PairRequest {
                name: shared.phone_name.clone(),
                key: public.clone(),
            };
            let cancel = shared.new_add_token();
            let paired = shared.rt.block_on(pair::pair(&code, &request, &cancel));
            let (answer, address) = match paired {
                Ok(ok) => ok,
                Err(e) => {
                    shared.keys.delete(tag);
                    return Err(pair_error(e, &name));
                }
            };
            machine.device = answer.device;
            if !answer.user.is_empty() {
                machine.user = answer.user;
            }
            machine.key_tag = tag;
            machine.public_key = public;
            machine.last_address = Some(address);
            machine.shelbi_version = Some(answer.shelbi_version).filter(|v| !v.is_empty());
        }
        let key_tag = machine.key_tag.clone();
        let saved = shared
            .store
            .lock()
            .unwrap()
            .add_replacing(machine, offer.replaces.as_deref());
        let (id, replaced) = match saved {
            Ok(saved) => saved,
            Err(e) => {
                if !key_tag.is_empty() {
                    shared.keys.delete(key_tag);
                }
                return Err(e);
            }
        };
        if let Some(old) = replaced {
            shared.stop(&old.id, None);
            if old.id != id {
                shared.live.lock().unwrap().remove(&old.id);
            }
            if !old.key_tag.is_empty() {
                shared.keys.delete(old.key_tag);
            }
        }
        shared.notify();
        if shared.foreground.load(Ordering::SeqCst) {
            Shared::connect(shared, &id);
        }
        Ok(id)
    }

    /// Stop adding a machine: a pairing or a probe that is waiting.
    pub fn cancel_add(&self) {
        self.shared.adding.lock().unwrap().cancel();
    }

    /// Read again what couldn't be read when the core opened (the phone was
    /// locked). The app calls this each time it comes to the front, before
    /// it reads [`Core::app_lock`]. Answers whether anything was read.
    pub fn reload(&self) -> bool {
        let read = self.shared.store.lock().unwrap().reload();
        if read {
            self.shared.notify();
        }
        read
    }

    /// The app came to the front: connect every machine that isn't.
    pub fn connect_all(&self) {
        self.shared.foreground.store(true, Ordering::SeqCst);
        self.reload();
        let ids: Vec<String> = self
            .shared
            .store
            .lock()
            .unwrap()
            .machines()
            .iter()
            .map(|m| m.id.clone())
            .collect();
        for id in ids {
            let skip = {
                let live = self.shared.live.lock().unwrap();
                live.get(&id)
                    .and_then(|l| l.state.as_ref())
                    .is_some_and(|s| s.is_busy() || *s == ConnectionState::Connected)
            };
            if !skip {
                Shared::connect(&self.shared, &id);
            }
        }
    }

    /// Connect one machine again (Try Again).
    pub fn connect(&self, id: String) {
        self.shared.foreground.store(true, Ordering::SeqCst);
        Shared::connect(&self.shared, &id);
    }

    /// The app is leaving the front: close every connection. Sessions keep
    /// running on the machines.
    pub fn disconnect_all(&self) {
        self.shared.foreground.store(false, Ordering::SeqCst);
        let ids: Vec<String> = self.shared.live.lock().unwrap().keys().cloned().collect();
        for id in ids {
            self.shared.stop(&id, None);
        }
        self.shared.notify();
    }

    /// Stop a connection that is on its way (one waiting for Tailscale's
    /// approval, say).
    pub fn cancel(&self, id: String) {
        self.shared.stop(&id, None);
        self.shared.notify();
    }

    /// Remove a machine from this phone, and its key. Nothing changes on the
    /// machine: remove the phone there in Settings ▸ Phones.
    pub fn remove(&self, id: String) -> Result<(), CoreError> {
        self.shared.stop(&id, None);
        self.shared.live.lock().unwrap().remove(&id);
        let removed = self.shared.store.lock().unwrap().remove(&id)?;
        if !removed.key_tag.is_empty() {
            self.shared.keys.delete(removed.key_tag);
        }
        self.shared.notify();
        Ok(())
    }

    /// Whether the app asks for Face ID, Touch ID or the passcode when it
    /// opens.
    pub fn app_lock(&self) -> bool {
        self.shared.store.lock().unwrap().settings().app_lock
    }

    pub fn set_app_lock(&self, on: bool) -> Result<(), CoreError> {
        self.shared.store.lock().unwrap().set_app_lock(on)
    }

    /// Whether this phone's keys are made in hardware (false on a
    /// simulator).
    pub fn keys_hardware_backed(&self) -> bool {
        self.shared.keys.hardware_backed()
    }
}

impl Shared {
    fn notify(&self) {
        self.listener.machines_changed();
    }

    fn next_generation(&self) -> u64 {
        self.generations.fetch_add(1, Ordering::SeqCst) + 1
    }

    fn new_add_token(&self) -> CancellationToken {
        let token = CancellationToken::new();
        *self.adding.lock().unwrap() = token.clone();
        token
    }

    fn is_current(&self, id: &str, generation: u64) -> bool {
        self.live
            .lock()
            .unwrap()
            .get(id)
            .is_some_and(|l| l.generation == generation)
    }

    /// Set `id`'s state, when `generation` is still its latest attempt.
    fn set_state_if(&self, id: &str, generation: u64, state: ConnectionState) {
        {
            let mut live = self.live.lock().unwrap();
            let Some(l) = live.get_mut(id).filter(|l| l.generation == generation) else {
                return;
            };
            l.state = Some(state);
        }
        self.notify();
    }

    /// End `id`'s connection or attempt, and set its state (idle when
    /// `None`).
    fn stop(&self, id: &str, state: Option<ConnectionState>) {
        let mut live = self.live.lock().unwrap();
        let Some(l) = live.get_mut(id) else { return };
        l.generation = self.next_generation();
        l.cancel.cancel();
        if let Some(link) = l.link.take() {
            link.close(&self.rt);
        }
        l.connected_at = None;
        l.state = Some(state.unwrap_or(ConnectionState::Idle));
    }

    /// Start a new attempt for `id`, ending any before it.
    fn connect(shared: &Arc<Shared>, id: &str) {
        let Some(machine) = shared.store.lock().unwrap().get(id).cloned() else {
            return;
        };
        let first = link::ordered_addresses(&machine)
            .into_iter()
            .next()
            .unwrap_or_default();
        let (generation, cancel) = {
            let mut live = shared.live.lock().unwrap();
            let l = live.entry(id.to_string()).or_default();
            l.generation = shared.next_generation();
            l.cancel.cancel();
            l.cancel = CancellationToken::new();
            if let Some(link) = l.link.take() {
                link.close(&shared.rt);
            }
            l.connected_at = None;
            l.state = Some(ConnectionState::Connecting {
                step: ConnectStep::Reaching { address: first },
            });
            (l.generation, l.cancel.clone())
        };
        shared.notify();
        let s = shared.clone();
        let id = id.to_string();
        shared.rt.spawn(async move {
            let progress: Progress = {
                let s = s.clone();
                let id = id.clone();
                Arc::new(move |state| s.set_state_if(&id, generation, state))
            };
            let result =
                link::open(&machine, s.keys.clone(), s.hello.clone(), progress, &cancel).await;
            Shared::finish(&s, &id, generation, &machine, result);
        });
    }

    fn finish(
        shared: &Arc<Shared>,
        id: &str,
        generation: u64,
        machine: &Machine,
        result: Result<(Link, Receiver<RemoteEvent>, Reads), Failure>,
    ) {
        match result {
            Ok((link, events, reads)) => {
                if !shared.is_current(id, generation) {
                    link.close(&shared.rt);
                    return;
                }
                let address = link.address().to_string();
                let remote = link.remote.clone();
                let _ = shared.store.lock().unwrap().update(id, |m| {
                    m.last_address = Some(address);
                    save_reads(m, &reads);
                });
                {
                    let mut live = shared.live.lock().unwrap();
                    let Some(l) = live.get_mut(id).filter(|l| l.generation == generation) else {
                        link.close(&shared.rt);
                        return;
                    };
                    l.state = Some(ConnectionState::Connected);
                    l.link = Some(link);
                    l.connected_at = Some(Instant::now());
                }
                shared.notify();
                let s = shared.clone();
                let id = id.to_string();
                let _ = std::thread::Builder::new()
                    .name("shelbi-core-watch".into())
                    .spawn(move || Shared::watch(&s, &id, generation, remote, events));
            }
            Err(failure) => {
                let about = About {
                    name: &machine.name,
                    tailscale_ssh: machine.tailscale_ssh,
                    mac: reach::looks_like_mac(&machine.addresses),
                };
                let state = state_for(&failure, &about);
                // Removed there: keep nothing from it here, not even its last
                // summary, as the removed screen says.
                if matches!(state, ConnectionState::Removed { .. })
                    && shared.is_current(id, generation)
                {
                    let _ = shared
                        .store
                        .lock()
                        .unwrap()
                        .update(id, |m| m.summary = None);
                }
                shared.set_state_if(id, generation, state);
            }
        }
    }

    /// Follow a connection's change notes until it closes: read the summary
    /// again on each, and reconnect (a few times) if it drops while the app
    /// is in front.
    fn watch(
        shared: &Arc<Shared>,
        id: &str,
        generation: u64,
        remote: Arc<RemoteClient>,
        events: Receiver<RemoteEvent>,
    ) {
        loop {
            let event = events.recv();
            if !shared.is_current(id, generation) {
                return;
            }
            match event {
                Ok(RemoteEvent::Changed(_)) | Ok(RemoteEvent::Features) => {
                    // Several notes in a burst read once.
                    std::thread::sleep(Duration::from_millis(150));
                    let mut closed = false;
                    while let Ok(next) = events.try_recv() {
                        closed |= next == RemoteEvent::Closed;
                    }
                    let agreement = remote.agreement();
                    let missing: Vec<_> =
                        NEEDS.iter().filter_map(|f| agreement.missing(f)).collect();
                    if !missing.is_empty() {
                        let name = shared
                            .store
                            .lock()
                            .unwrap()
                            .get(id)
                            .map(|m| m.name.clone())
                            .unwrap_or_default();
                        let about = About {
                            name: &name,
                            tailscale_ssh: false,
                            mac: false,
                        };
                        let state = state_for(
                            &Failure::Missing {
                                missing,
                                notice: agreement.notice.clone(),
                            },
                            &about,
                        );
                        shared.stop(id, Some(state));
                        shared.notify();
                        return;
                    }
                    if let Ok(reads) = link::read_all(&remote) {
                        if shared.is_current(id, generation) {
                            let _ = shared
                                .store
                                .lock()
                                .unwrap()
                                .update(id, |m| save_reads(m, &reads));
                            shared.notify();
                        }
                    }
                    if closed {
                        Shared::dropped(shared, id, generation);
                        return;
                    }
                }
                Ok(RemoteEvent::Closed) | Err(_) => {
                    Shared::dropped(shared, id, generation);
                    return;
                }
            }
        }
    }

    /// The connection closed on its own.
    fn dropped(shared: &Arc<Shared>, id: &str, generation: u64) {
        let retry = {
            let mut live = shared.live.lock().unwrap();
            let Some(l) = live.get_mut(id).filter(|l| l.generation == generation) else {
                return;
            };
            let lasted = l.connected_at.map(|t| t.elapsed()).unwrap_or_default();
            l.retries = if lasted > Duration::from_secs(30) {
                0
            } else {
                l.retries + 1
            };
            if let Some(link) = l.link.take() {
                link.close(&shared.rt);
            }
            l.connected_at = None;
            l.state = Some(ConnectionState::Idle);
            shared.foreground.load(Ordering::SeqCst) && l.retries <= MAX_RETRIES
        };
        shared.notify();
        if retry {
            let s = shared.clone();
            let id = id.to_string();
            shared.rt.spawn(async move {
                tokio::time::sleep(Duration::from_secs(1)).await;
                if s.is_current(&id, generation) && s.foreground.load(Ordering::SeqCst) {
                    Shared::connect(&s, &id);
                }
            });
        }
    }
}

/// Keep what a connection read: when it answered, its version, and its
/// summary (counts and project names only).
fn save_reads(m: &mut Machine, reads: &Reads) {
    let at = now();
    m.last_answered = Some(at);
    if !reads.summary.shelbi_version.is_empty() {
        m.shelbi_version = Some(reads.summary.shelbi_version.clone());
    }
    m.summary = Some(Summary {
        at,
        daemon_running: reads.summary.daemon_running,
        working: reads.summary.working,
        needs_you: reads.summary.needs_you,
        projects: reads
            .projects
            .iter()
            .map(|p| ProjectSummary {
                name: p.name.clone(),
                label: p.label.clone(),
                zen: match p.zen {
                    ZenState::On => "on",
                    ZenState::Paused => "paused",
                    _ => "off",
                }
                .into(),
                working: p.working,
                needs_you: p.needs_you,
                in_review: p.in_review,
                running_jobs: p.running_jobs,
                unreadable: p.error.is_some(),
            })
            .collect(),
    });
}

fn view(m: &Machine, live: Option<&Live>) -> MachineView {
    MachineView {
        id: m.id.clone(),
        name: m.name.clone(),
        user: m.user.clone(),
        port: m.port,
        address: link::ordered_addresses(m)
            .into_iter()
            .next()
            .unwrap_or_default(),
        reach: reach::label(
            m.last_address
                .as_deref()
                .or(m.addresses.first().map(String::as_str))
                .unwrap_or(""),
            m.tailscale_ssh,
        ),
        tailscale_ssh: m.tailscale_ssh,
        looks_like_mac: reach::looks_like_mac(&m.addresses),
        state: live
            .and_then(|l| l.state.clone())
            .unwrap_or(ConnectionState::Idle),
        last_answered: m.last_answered,
        shelbi_version: m.shelbi_version.clone(),
        summary: m.summary.as_ref().map(|s| SummaryView {
            at: s.at,
            daemon_running: s.daemon_running,
            working: s.working,
            needs_you: s.needs_you,
            projects: s
                .projects
                .iter()
                .map(|p| ProjectView {
                    name: p.name.clone(),
                    label: if p.label.is_empty() {
                        p.name.clone()
                    } else {
                        p.label.clone()
                    },
                    zen: match p.zen.as_str() {
                        "on" => Zen::On,
                        "paused" => Zen::Paused,
                        _ => Zen::Off,
                    },
                    working: p.working,
                    needs_you: p.needs_you,
                    in_review: p.in_review,
                    running_jobs: p.running_jobs,
                    unreadable: p.unreadable,
                })
                .collect(),
        }),
        device: m.device.clone(),
        host_key: m.host_keys.first().map(KnownKey::short).unwrap_or_default(),
    }
}

fn connection_error(f: &Failure, name: &str) -> CoreError {
    let about = About {
        name,
        tailscale_ssh: false,
        mac: false,
    };
    let message = match state_for(f, &about) {
        ConnectionState::Asleep { detail } => format!("{name} didn't answer. {detail}"),
        ConnectionState::WrongHostKey { presented, .. } => format!(
            "{name} presented a different host key than its code names ({presented}). Nothing was sent to it. If \
             its SSH keys changed, show a new code on it."
        ),
        ConnectionState::Idle => "Cancelled.".into(),
        ConnectionState::Unavailable { title, message } => format!("{title}. {message}"),
        other => format!("{other:?}"),
    };
    CoreError::Connection { message }
}

fn pair_error(e: PairError, name: &str) -> CoreError {
    match e {
        PairError::Connection(f) => connection_error(&f, name),
        PairError::CodeRefused => CoreError::Expired {
            message: format!("{name} turned this code away: it was used, closed or has expired. Show a new one on {name}."),
        },
        PairError::Refused(why) => CoreError::Pairing { message: why },
        PairError::NoAnswer(why) => CoreError::Pairing { message: format!("{name} didn't finish pairing: {why}.") },
    }
}
