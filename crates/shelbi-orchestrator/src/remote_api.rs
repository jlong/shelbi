//! The hub's end of the remote API (`shelbi_remote_api`): what the relay's
//! `remote` service runs for each connection (`shelbi relay` injects
//! [`handler`]).
//!
//! One connection, start to end ([`serve`]):
//!
//! 1. The client's hello. The two sides take the highest protocol number both
//!    know; with none, the hub answers a refusal naming the side to update,
//!    and closes.
//! 2. The welcome: every feature this hub knows, each available or missing
//!    with its reason ([`FeaturePolicy`]: turned off on this machine, or not
//!    allowed for this device).
//! 3. Requests, each answered on a thread of its own so a slow read never
//!    holds up the rest. Every request is checked here, whatever the lists
//!    said ([`Gate`]): a feature this hub didn't list as available, or that
//!    the client didn't say it has, is refused with why; so is a method it
//!    doesn't know, and, on a connection opened for one project, anything
//!    about another project or the machine as a whole.
//! 4. Alongside: the policy is read again every [`HubConfig::recheck`], and
//!    a changed list is sent down; and when both sides have
//!    `changes.notify`, the backend's change notes go down too.
//!
//! The reads and writes themselves are a [`RemoteBackend`]'s: [`local`] on a
//! real hub, built from the readers the windows use and the daemon's
//! mutations; a fake in tests.
//!
//! What a remote window may never do from another machine (quit Shelbi,
//! detach every client, touch another project) has no method here, and a
//! method this hub doesn't know is refused ([`ErrorKind::UnknownMethod`]). A
//! known method whose arguments don't read is [`ErrorKind::BadRequest`].
//!
//! No reply goes past [`HubConfig::max_message`]: a review's diff is cut short
//! to fit, saying so, and any other answer that large is refused as
//! [`ErrorKind::TooLarge`], so the client is never left waiting for one.

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use shelbi_client::{RemoteConn, RemoteHandler, RemoteOutbox};
use shelbi_remote_api::features::{self, CHANGES_NOTIFY};
use shelbi_remote_api::{
    choose_protocol, decode, Answer, Call, ChangeNote, ClientHello, ClientMessage, ErrorKind, HubFeature,
    HubMessage, Missing, MissingFeature, Refusal, RemoteError, Reply, Request, ReviewDiff, Welcome,
    MAX_MESSAGE_LEN, METHODS, PROTOCOLS,
};

pub mod local;
pub mod policy;

pub use policy::{FeaturePolicy, PolicyReader};

/// How long the hub waits for the client's hello before giving up on it.
pub const HELLO_WAIT: Duration = Duration::from_secs(30);

/// How often a connection reads the policy again, by default.
pub const RECHECK: Duration = Duration::from_secs(5);

/// The reads and writes behind the remote API. Called after the [`Gate`]:
/// only with calls whose feature is agreed and whose project the connection
/// may touch. Blocking; each call runs on a thread of its own.
pub trait RemoteBackend: Send + Sync {
    /// Answer `call`. A write checks the state it names and refuses a stale
    /// one ([`RemoteError::stale_issue`]).
    fn call(&self, call: &Call) -> Result<Answer, RemoteError>;

    /// Send a note down `notes` whenever something changes, until the
    /// returned guard is dropped.
    fn watch(&self, notes: Sender<ChangeNote>) -> Box<dyn Send>;
}

/// Reads the policy for the connection's device (`None`: this machine's own
/// user, over a plain SSH key or Tailscale SSH).
pub type PolicySource = Arc<dyn Fn(Option<&str>) -> FeaturePolicy + Send + Sync>;

/// One hub's settings for its remote API.
#[derive(Clone)]
pub struct HubConfig {
    /// The machine, as its user knows it.
    pub machine: String,
    /// This Shelbi's version.
    pub shelbi_version: String,
    /// The features this hub knows. [`features::ALL`] on a real hub; fewer or
    /// more in a test that plays an older or newer one.
    pub features: Vec<String>,
    /// The device the relay was started for (`shelbi relay --device`).
    pub device: Option<String>,
    pub policy: PolicySource,
    /// How often the policy is read again while connected.
    pub recheck: Duration,
    /// The largest message the hub sends, in bytes of JSON:
    /// [`MAX_MESSAGE_LEN`] (the relay's limit too); less in a test.
    pub max_message: usize,
}

/// The hub's list for now, and what it says about the list as a whole.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Offer {
    pub features: Vec<HubFeature>,
    pub notice: Option<String>,
}

impl HubConfig {
    /// This machine's hub: its name, this build's version, every feature, and
    /// the policy in `remote.yaml`.
    pub fn live(device: Option<String>) -> HubConfig {
        let reader = Arc::new(PolicyReader::live());
        HubConfig {
            machine: shelbi_client::hostname(),
            shelbi_version: env!("CARGO_PKG_VERSION").to_string(),
            features: features::ALL.iter().map(|f| f.to_string()).collect(),
            device,
            policy: Arc::new(move |device| reader.read_for(device)),
            recheck: RECHECK,
            max_message: MAX_MESSAGE_LEN,
        }
    }

    /// The hub's list for now: every feature it knows, each available or
    /// missing with its reason, and why nothing is offered when the policy
    /// can't be read.
    pub fn offer(&self) -> Offer {
        let policy = (self.policy)(self.device.as_deref());
        let features = self
            .features
            .iter()
            .map(|name| match policy.why_missing(name) {
                None => HubFeature::available(name.clone()),
                Some(why) => HubFeature::missing(name.clone(), why),
            })
            .collect();
        Offer {
            features,
            notice: policy.unsettled,
        }
    }
}

/// The `remote` service's handler for `shelbi relay`: this machine's hub, the
/// policy for `device`, the local backend.
pub fn handler(device: Option<String>) -> RemoteHandler {
    let config = HubConfig::live(device);
    let backend: Arc<dyn RemoteBackend> = Arc::new(local::LocalBackend::default());
    Arc::new(move |conn| serve(conn, config.clone(), backend.clone()))
}

/// What the hub checks each request against: its list now, what the client
/// said it has, and the project the connection is for.
pub struct Gate {
    pub list: Vec<HubFeature>,
    /// What the hub says about the list as a whole.
    pub notice: Option<String>,
    pub client: BTreeSet<String>,
    pub project: Option<String>,
    pub machine: String,
    pub shelbi_version: String,
}

impl Gate {
    /// `Ok` when the hub may answer `call` on this connection, else why not.
    pub fn check(&self, call: &Call) -> Result<(), RemoteError> {
        let Some(feature) = call.feature() else {
            return Err(RemoteError::new(
                ErrorKind::UnknownMethod,
                format!("Shelbi on {} doesn't know this request.", self.machine),
            ));
        };
        let missing = |reason| {
            RemoteError::missing(MissingFeature {
                feature: feature.to_string(),
                reason,
                machine: self.machine.clone(),
                shelbi_version: self.shelbi_version.clone(),
            })
        };
        match self.list.iter().find(|f| f.name == feature) {
            None => return Err(missing(Missing::Unsupported)),
            Some(HubFeature { missing: Some(why), .. }) => return Err(missing(*why)),
            Some(_) => {}
        }
        if !self.client.contains(feature) {
            return Err(RemoteError::new(
                ErrorKind::BadRequest,
                format!("This app didn't say it can use `{feature}`, so Shelbi won't answer it."),
            ));
        }
        if let Some(mine) = &self.project {
            match call.project() {
                Some(theirs) if theirs == mine => {}
                Some(theirs) => {
                    return Err(RemoteError::new(
                        ErrorKind::NotAllowed,
                        format!("This connection is for project `{mine}`, not `{theirs}`."),
                    ))
                }
                None => {
                    return Err(RemoteError::new(
                        ErrorKind::NotAllowed,
                        format!("This connection is for project `{mine}` only, not the whole machine."),
                    ))
                }
            }
        }
        Ok(())
    }

    /// Whether the hub offers `feature` now.
    fn offers(&self, feature: &str) -> bool {
        self.list.iter().any(|f| f.name == feature && f.missing.is_none())
    }
}

/// Send one message down. `false` once the stream is gone.
fn send(outbox: &RemoteOutbox, message: &HubMessage) -> bool {
    match serde_json::to_vec(message) {
        Ok(json) => outbox.send(&json).is_ok(),
        Err(_) => false,
    }
}

/// Serve one connection until the client goes.
pub fn serve(conn: RemoteConn, config: HubConfig, backend: Arc<dyn RemoteBackend>) {
    let RemoteConn { project, inbox, outbox } = conn;

    // 1. The hello.
    let hello: ClientHello = match inbox.recv_timeout(HELLO_WAIT) {
        Ok(payload) => match decode::<ClientMessage>(&payload) {
            Ok(ClientMessage::Hello(hello)) => hello,
            _ => return,
        },
        Err(_) => return,
    };
    let protocol = match choose_protocol(&hello.protocols, PROTOCOLS) {
        Ok(protocol) => protocol,
        Err(update) => {
            let refusal = Refusal::new(update, &config.shelbi_version, &config.machine);
            send(&outbox, &HubMessage::Refused(refusal));
            return;
        }
    };

    // 2. The welcome.
    let offer = config.offer();
    let gate = Arc::new(Mutex::new(Gate {
        list: offer.features,
        notice: offer.notice,
        client: hello.features.iter().cloned().collect(),
        project: project.clone(),
        machine: config.machine.clone(),
        shelbi_version: config.shelbi_version.clone(),
    }));
    let (features, notice) = {
        let gate = gate.lock().unwrap();
        (gate.list.clone(), gate.notice.clone())
    };
    let welcome = Welcome {
        protocol,
        shelbi_version: config.shelbi_version.clone(),
        machine: config.machine.clone(),
        features,
        project: project.clone(),
        notice,
    };
    if !send(&outbox, &HubMessage::Welcome(welcome)) {
        return;
    }

    // 4. Alongside: the policy read again, and change notes.
    let stop = Arc::new(AtomicBool::new(false));
    let recheck = {
        let (gate, outbox, stop, config) = (gate.clone(), outbox.clone(), stop.clone(), config.clone());
        std::thread::spawn(move || follow_policy(&config, &gate, &outbox, &stop))
    };
    let watching = if hello.features.iter().any(|f| f == CHANGES_NOTIFY) {
        let (tx, rx) = channel::<ChangeNote>();
        let guard = backend.watch(tx);
        let (gate, outbox, stop) = (gate.clone(), outbox.clone(), stop.clone());
        let scope = project.clone();
        std::thread::spawn(move || {
            while !stop.load(Ordering::SeqCst) {
                let note = match rx.recv_timeout(Duration::from_millis(250)) {
                    Ok(note) => note,
                    Err(RecvTimeoutError::Timeout) => continue,
                    Err(RecvTimeoutError::Disconnected) => return,
                };
                // Only notes this connection may see, and only while the
                // feature is still on.
                let in_scope = match (&scope, &note.project) {
                    (None, _) => true,
                    (Some(mine), Some(theirs)) => mine == theirs,
                    (Some(_), None) => false,
                };
                if in_scope && gate.lock().unwrap().offers(CHANGES_NOTIFY) && !send(&outbox, &HubMessage::Changed(note)) {
                    return;
                }
            }
        });
        Some(guard)
    } else {
        None
    };

    // 3. Requests, until the client goes.
    while let Ok(payload) = inbox.recv() {
        let Request { id, call } = match decode::<ClientMessage>(&payload) {
            Ok(ClientMessage::Request(request)) => request,
            // A second hello, or a kind this hub doesn't know: ignored.
            Ok(_) => continue,
            // A request this hub can't read: a method it knows with arguments
            // that don't read, or a method it doesn't know (a newer client's
            // of a shape this hub can't take).
            Err(e) => match unreadable_request(&payload) {
                Some((id, method)) => {
                    let error = match method.filter(|m| METHODS.contains(&m.as_str())) {
                        Some(method) => RemoteError::new(
                            ErrorKind::BadRequest,
                            format!("The `{method}` request didn't read: {e}."),
                        ),
                        None => gate.lock().unwrap().check(&Call::Unknown).unwrap_err(),
                    };
                    send(&outbox, &HubMessage::Reply(Reply::error(id, error)));
                    continue;
                }
                None => continue,
            },
        };
        if let Err(error) = gate.lock().unwrap().check(&call) {
            send(&outbox, &HubMessage::Reply(Reply::error(id, error)));
            continue;
        }
        let (backend, outbox, max) = (backend.clone(), outbox.clone(), config.max_message);
        std::thread::spawn(move || {
            let reply = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| backend.call(&call))) {
                Ok(Ok(answer)) => Reply::ok(id, answer),
                Ok(Err(error)) => Reply::error(id, error),
                Err(_) => Reply::error(id, RemoteError::failed("Shelbi hit a bug answering this.")),
            };
            send(&outbox, &HubMessage::Reply(fit_reply(reply, max)));
        });
    }
    stop.store(true, Ordering::SeqCst);
    drop(watching);
    let _ = recheck.join();
}

/// The `id` of a request whose call didn't read, so it can still be
/// answered, and the method it names, if any.
fn unreadable_request(payload: &[u8]) -> Option<(u64, Option<String>)> {
    let value: serde_json::Value = serde_json::from_slice(payload).ok()?;
    if value.get("type")?.as_str()? != "request" {
        return None;
    }
    let id = value.get("id")?.as_u64()?;
    let method = value.get("call").and_then(|c| c.get("method")).and_then(|m| m.as_str()).map(str::to_string);
    Some((id, method))
}

fn json_len<T: serde::Serialize>(value: &T) -> usize {
    serde_json::to_vec(value).map(|json| json.len()).unwrap_or(usize::MAX)
}

/// `reply` as it can go down: at most `max` bytes of JSON. A review's diff
/// past it is cut short, the files left out named and a note saying so; any
/// other answer past it becomes an [`ErrorKind::TooLarge`] error.
pub fn fit_reply(mut reply: Reply, max: usize) -> Reply {
    let len = json_len(&HubMessage::Reply(reply.clone()));
    if len <= max {
        return reply;
    }
    let id = reply.id;
    if let Some(Answer::ReviewDiff(diff)) = reply.ok.as_deref_mut() {
        if cut_diff(diff, id, max) {
            return reply;
        }
    }
    let mb = |bytes: usize| bytes.div_ceil(1024 * 1024);
    Reply::error(
        reply.id,
        RemoteError::new(
            ErrorKind::TooLarge,
            format!(
                "Shelbi's answer is too large to send ({} MB; the most it sends is {} MB).",
                mb(len),
                mb(max)
            ),
        ),
    )
}

/// Leave files off the end of `diff` until its reply (to request `id`) fits
/// in `max` bytes, naming them in `omitted` and saying so in `note`. `false`
/// when even none of its files fits.
fn cut_diff(diff: &mut ReviewDiff, id: u64, max: usize) -> bool {
    let len = |diff: &ReviewDiff| json_len(&HubMessage::Reply(Reply::ok(id, Answer::ReviewDiff(diff.clone()))));
    let mut cut = 0;
    while !diff.files.is_empty() {
        // Leave out enough at once for the excess, then check again.
        let excess = len(diff).saturating_sub(max);
        let mut freed = 0;
        while freed <= excess {
            let Some(file) = diff.files.pop() else { break };
            freed += json_len(&file).saturating_sub(file.file.path.len() + 4);
            diff.omitted.push(file.file.path);
            cut += 1;
        }
        diff.note = Some(format!(
            "This diff is too large to send whole: {cut} {} left out.",
            if cut == 1 { "file is" } else { "files are" }
        ));
        if len(diff) <= max {
            return true;
        }
    }
    false
}

/// Read the policy every [`HubConfig::recheck`] until `stop`, and send the
/// list down when it changed.
fn follow_policy(config: &HubConfig, gate: &Mutex<Gate>, outbox: &RemoteOutbox, stop: &AtomicBool) {
    let slice = Duration::from_millis(50).min(config.recheck);
    let mut waited = Duration::ZERO;
    while !stop.load(Ordering::SeqCst) {
        std::thread::sleep(slice);
        waited += slice;
        if waited < config.recheck {
            continue;
        }
        waited = Duration::ZERO;
        let Offer { features, notice } = config.offer();
        let changed = {
            let mut gate = gate.lock().unwrap();
            let changed = gate.list != features || gate.notice != notice;
            gate.list = features.clone();
            gate.notice = notice.clone();
            changed
        };
        if changed && !send(outbox, &HubMessage::Features { features, notice }) {
            return;
        }
    }
}
