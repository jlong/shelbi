//! Simulators on another machine (`sim-relay`): what a window asks of that
//! machine's relay about them, and how it watches one.
//!
//! The relay's `simulator` service ([`shelbi_proto::RelayService::Simulator`])
//! serves both. A stream without `attach` takes [`SimRequest`]s, each framed
//! as a `query`'s and answered by one [`SimReply`]; the far CLI answers them
//! from its own store (`shelbi_orchestrator::sim_far`). A stream with
//! `attach` is one simulator's host, spoken to with the simulator protocol
//! through a [`SimLink`](crate::sim_pane::link::SimLink) that says what it
//! has had, so the relay can pace it.
//!
//! The machine that runs a simulator keeps it: its store, its limit, its
//! setup. A window only asks.

use std::time::Duration;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer, Serialize};
use shelbi_client::{ClientError, QueryStream, RelayStream};
use shelbi_proto::SessionOpenError;
use shelbi_state::awareness::JobPlace;
use shelbi_state::simulators::{SimInventory, Simulator};

/// What a window asks of a machine about its simulators.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum SimRequest {
    /// The project's simulators there. With `care`, the hub's tick: the hosts
    /// of those are looked after too (one that died is launched again), as
    /// the hub's own are each tick.
    List {
        #[serde(default)]
        care: bool,
    },
    /// What Simulator › offers there.
    Menu,
    /// Start a simulator of `device` for the project there, its pill on the
    /// pane at `started_in` of the asking window.
    Start {
        device: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        started_in: Option<JobPlace>,
    },
    /// End simulator `id`.
    Stop { id: String },
    /// Give simulator `id`, opened in a pane from `place`, its pill there,
    /// unless it has one already on a pane that is `known`.
    PillOn { id: String, place: JobPlace, known: Vec<String> },
    /// Its worker's issue is in review, by the hub's board: it is kept until
    /// the issue leaves review.
    Review { id: String },
    /// A request from a newer window.
    #[serde(other)]
    Unknown,
}

/// The answer to a [`SimRequest`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "reply", rename_all = "snake_case")]
pub enum SimReply {
    Listed {
        #[serde(deserialize_with = "readable")]
        simulators: Vec<Simulator>,
        /// The project's on its other machines, as this one's hub last heard
        /// of them, each with that machine's name in its `machine`: a remote
        /// window lists them too. Left out of an answer to the hub's tick.
        #[serde(default, skip_serializing_if = "Vec::is_empty", deserialize_with = "readable")]
        elsewhere: Vec<Simulator>,
    },
    /// The project's simulators there, and what the tools have (`why` instead,
    /// when they couldn't be asked). The devices another project's simulators
    /// hold are left out.
    Menu {
        simulators: Vec<Simulator>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        inventory: Option<SimInventory>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        why: Option<String>,
    },
    Started {
        simulator: Box<Simulator>,
    },
    /// Simulators aren't set up there: the limit is that machine's to choose.
    NeedsSetup,
    Done,
    Failed {
        message: String,
    },
    /// An answer from a newer machine.
    #[serde(other)]
    Unknown,
}

/// `mac2:s3` for simulator `s3` on the project's machine `mac2`, plain `s3`
/// for one on the project's hub: what a pane, a pill and a menu go by.
pub fn key(machine: Option<&str>, id: &str) -> String {
    match machine {
        Some(machine) => format!("{machine}:{id}"),
        None => id.to_string(),
    }
}

/// The machine and id of a [`key`]. An id never has a `:`.
pub fn split_key(key: &str) -> (Option<&str>, &str) {
    match key.rsplit_once(':') {
        Some((machine, id)) => (Some(machine), id),
        None => (None, key),
    }
}

/// Where a simulator runs, or one is to start: the project, and the
/// project's machine when it isn't the hub.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub struct SimOn {
    pub project: String,
    pub machine: Option<String>,
}

impl SimOn {
    pub fn new(project: impl Into<String>, machine: Option<String>) -> Self {
        SimOn { project: project.into(), machine }
    }

    /// Simulator `id` there.
    pub fn sim(&self, id: impl Into<String>) -> SimRef {
        SimRef { on: self.clone(), id: id.into() }
    }
}

/// One simulator: where it runs, and its id in that machine's store.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub struct SimRef {
    pub on: SimOn,
    pub id: String,
}

impl SimRef {
    /// What its pane and pill go by ([`key`]).
    pub fn key(&self) -> String {
        key(self.on.machine.as_deref(), &self.id)
    }

    /// `s3`, or `s3 on mac2`, for the user.
    pub fn name(&self) -> String {
        match &self.on.machine {
            Some(machine) => format!("{} on {machine}", self.id),
            None => self.id.clone(),
        }
    }
}

/// What a machine's relay says when a simulator's host isn't listening yet
/// (it was just started): the pane waits for it rather than give up.
pub const HOST_NOT_UP: &str = "Its host isn't up yet.";

/// What a far Shelbi that doesn't know a request answers.
pub const UNKNOWN_REQUEST: &str = "That machine's Shelbi doesn't know this simulator request; update Shelbi there.";

/// What a window says to an answer it doesn't know.
pub const UNKNOWN_ANSWER: &str = "That machine's Shelbi is newer than this one; update Shelbi here.";

/// A list from another Shelbi, less the entries this build can't read: a newer
/// one may have a platform or a state this one doesn't know, and one such
/// simulator must not take the rest, or the sidebar they came in, with it.
pub(crate) fn readable<'de, D: Deserializer<'de>, T: DeserializeOwned>(from: D) -> Result<Vec<T>, D::Error> {
    let entries = Vec::<serde_json::Value>::deserialize(from)?;
    Ok(entries.into_iter().filter_map(|entry| serde_json::from_value(entry).ok()).collect())
}

/// What a relay answers when the project's machine a stream was for, another
/// one still, can't be reached from it now: the window tries again
/// ([`unreachable_said`]) rather than take the simulator for gone.
pub fn unreachable(why: impl Into<String>) -> String {
    SessionOpenError::Unreachable { message: why.into() }.to_wire()
}

/// Why the machine behind the relay can't be reached, when that is what
/// `error` says ([`unreachable`]).
pub fn unreachable_said(error: &ClientError) -> Option<String> {
    match error {
        ClientError::Relay(said) => match SessionOpenError::from_wire(said) {
            SessionOpenError::Unreachable { message } => Some(message),
            _ => None,
        },
        _ => None,
    }
}

/// Ask `request` on `stream`, an open `simulator` stream without `attach`.
/// Blocking, for as long as the machine takes: a person waits on it.
pub fn ask(stream: RelayStream, request: &SimRequest) -> Result<SimReply, ClientError> {
    ask_within(stream, request, None)
}

/// [`ask`], giving up after `limit` ([`ClientError::NoReply`]) when there is
/// one: what the hub asks for itself, so a machine that is connected but
/// doesn't answer holds up nothing else.
pub fn ask_within(stream: RelayStream, request: &SimRequest, limit: Option<Duration>) -> Result<SimReply, ClientError> {
    let mut stream = QueryStream::new(stream)?;
    let payload = serde_json::to_vec(request).map_err(|e| ClientError::Relay(e.to_string()))?;
    let answer = match limit {
        Some(limit) => stream.call_within(&payload, limit)?,
        None => stream.call(&payload)?,
    };
    serde_json::from_slice(&answer).map_err(|error| {
        tracing::info!(%error, "a machine's answer about its simulators can't be read");
        ClientError::Relay(UNKNOWN_ANSWER.to_string())
    })
}

/// What `machine` says when `error` kept a request from it, for the user.
pub fn failure(machine: &str, error: &ClientError) -> String {
    match error {
        ClientError::RelaySimulatorsUnsupported { .. } | ClientError::RelayServicesUnsupported { .. } => too_old(machine),
        ClientError::Relay(why) if why == shelbi_proto::UNKNOWN_SERVICE => too_old(machine),
        ClientError::NotAgreed(why) => why.clone(),
        ClientError::Relay(why) => unreachable_said(error).unwrap_or_else(|| why.clone()),
        other => format!("Couldn't reach {machine}: {other}."),
    }
}

/// `machine`'s Shelbi is from before simulators: the version it needs is this
/// one's, which is also what a remote project's window needs of it.
fn too_old(machine: &str) -> String {
    let version = env!("CARGO_PKG_VERSION");
    format!("{machine}'s Shelbi is too old to show its simulators here. Update Shelbi there to {version} or later.")
}

/// What a start that needs setup there says: the limit is that machine's own,
/// chosen there.
pub fn needs_setup_there(machine: &str) -> String {
    format!(
        "Simulators aren't set up on {machine} yet. Run `shelbi sim setup` there, in a terminal of its own, to \
         choose how many may run at once."
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_and_replies_keep_their_shape_and_newer_ones_are_unknown() {
        let start = SimRequest::Start { device: "iPhone 17".into(), started_in: Some(JobPlace::Pane("k3".into())) };
        let wire = serde_json::to_string(&start).unwrap();
        assert_eq!(wire, r#"{"op":"start","device":"iPhone 17","started_in":{"pane":"k3"}}"#);
        assert_eq!(serde_json::from_str::<SimRequest>(&wire).unwrap(), start);
        assert_eq!(serde_json::from_str::<SimRequest>(r#"{"op":"list"}"#).unwrap(), SimRequest::List { care: false });
        assert_eq!(serde_json::from_str::<SimRequest>(r#"{"op":"fold"}"#).unwrap(), SimRequest::Unknown);
        assert_eq!(serde_json::from_str::<SimReply>(r#"{"reply":"later"}"#).unwrap(), SimReply::Unknown);
    }

    #[test]
    fn a_key_names_the_machine_only_when_there_is_one() {
        assert_eq!(key(None, "s3"), "s3");
        assert_eq!(key(Some("mac2"), "s3"), "mac2:s3");
        assert_eq!(split_key("mac2:s3"), (Some("mac2"), "s3"));
        assert_eq!(split_key("s3"), (None, "s3"));
    }

    #[test]
    fn an_older_machine_is_named_as_too_old() {
        let old = failure("mac2", &ClientError::RelaySimulatorsUnsupported { version: 3 });
        assert!(old.contains("mac2's Shelbi is too old"), "{old}");
        assert!(old.contains(concat!("to ", env!("CARGO_PKG_VERSION"), " or later")), "it says which it needs: {old}");
        let unknown = failure("mac2", &ClientError::Relay(shelbi_proto::UNKNOWN_SERVICE.into()));
        assert_eq!(unknown, old);
        assert!(needs_setup_there("mac2").contains("shelbi sim setup"));
    }

    #[test]
    fn a_machine_out_of_reach_of_the_host_is_told_from_one_that_answered() {
        let away = ClientError::Relay(unreachable("Couldn't reach mac2: no route to host."));
        assert_eq!(unreachable_said(&away).as_deref(), Some("Couldn't reach mac2: no route to host."));
        assert_eq!(failure("devbox", &away), "Couldn't reach mac2: no route to host.", "said in words");
        assert_eq!(unreachable_said(&ClientError::Relay(HOST_NOT_UP.into())), None);
        assert_eq!(unreachable_said(&ClientError::RelayUnreachable), None);
    }

    #[test]
    fn a_newer_machines_simulator_this_build_cant_read_leaves_the_rest() {
        let sim = |id: &str, platform: &str| {
            serde_json::json!({
                "id": id, "project": "demo", "machine": "mac2", "platform": platform,
                "device": { "udid": "U", "name": "iPhone 17", "model": "", "runtime": "", "os": "iOS 26.3" },
                "state": "running",
                "started_at": "2026-12-30T10:00:00Z", "launched_at": "2026-12-30T10:00:00Z",
            })
        };
        let answer = serde_json::json!({
            "reply": "listed",
            "simulators": [sim("s1", "ios"), sim("s2", "watch"), sim("s3", "android")],
            "elsewhere": [sim("s9", "watch")],
        });
        let SimReply::Listed { simulators, elsewhere } = serde_json::from_value(answer).unwrap() else {
            panic!("a list");
        };
        assert_eq!(simulators.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(), ["s1", "s3"]);
        assert!(elsewhere.is_empty());
        // An older one says nothing of its other machines.
        let older: SimReply = serde_json::from_str(r#"{"reply":"listed","simulators":[]}"#).unwrap();
        assert_eq!(older, SimReply::Listed { simulators: vec![], elsewhere: vec![] });
    }
}
