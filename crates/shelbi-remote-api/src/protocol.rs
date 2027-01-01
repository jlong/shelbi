//! The basics: framing, the first messages, and the protocol number.
//!
//! ## Framing
//!
//! Each message either way is one JSON object framed `[len: u32 BE][json]`,
//! at most [`MAX_MESSAGE_LEN`] bytes: the framing of the relay's other
//! request/response services. [`encode`] frames one, [`take_frame`] takes the
//! next whole one off a buffer, [`decode`] reads its JSON.
//!
//! ## The first messages
//!
//! The client speaks first, with a [`ClientHello`]. The hub answers a
//! [`Welcome`] (the protocol chosen, its features) or a [`Refusal`] (no
//! protocol in common, and which side to update). After that either side may
//! send at any time: the client [`Request`]s, the hub [`Reply`]s (each
//! carrying its request's id, in any order), [`HubMessage::Features`] and
//! [`ChangeNote`]s.
//!
//! **Frozen, whatever the protocol number:** the framing of the hello and of
//! the hub's answer to it, the `type` tag, the hello's `protocols`, and the
//! refusal's `type`, `hub_protocols`, `update` and `message`. A future
//! protocol number may change anything else, and only from the message after
//! the welcome.
//!
//! A message of a `type` this build doesn't know decodes as `Unknown` and is
//! ignored, so a newer peer may add kinds of message within a protocol.

use serde::{Deserialize, Serialize};

use crate::calls::Call;
use crate::error::RemoteError;
use crate::features::HubFeature;
use crate::models::Answer;

/// The protocol numbers this build speaks, lowest first. Each covers only the
/// basics (the first message and the framing); adding a field, a method or a
/// feature never adds one.
pub const PROTOCOLS: &[u16] = &[1];

/// The first Shelbi release with the remote API. A hub older than this has no
/// `remote` relay service, which a client names in its message.
pub const FIRST_SHELBI_VERSION: &str = "0.19.0";

/// The largest message either side sends or takes: a review's diff is the
/// biggest answer.
pub const MAX_MESSAGE_LEN: usize = 32 * 1024 * 1024;

/// Why a frame couldn't be taken or made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FrameError {
    /// Its length is past [`MAX_MESSAGE_LEN`]: the stream can't be trusted
    /// after it.
    TooLong(usize),
    /// Its JSON didn't read as the message.
    Json(String),
}

impl std::fmt::Display for FrameError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            FrameError::TooLong(len) => write!(f, "a message of {len} bytes is past the limit"),
            FrameError::Json(e) => write!(f, "a message didn't read: {e}"),
        }
    }
}

impl std::error::Error for FrameError {}

/// `message` as JSON, framed.
pub fn encode<T: Serialize>(message: &T) -> Result<Vec<u8>, FrameError> {
    let json = serde_json::to_vec(message).map_err(|e| FrameError::Json(e.to_string()))?;
    if json.len() > MAX_MESSAGE_LEN {
        return Err(FrameError::TooLong(json.len()));
    }
    let mut out = Vec::with_capacity(4 + json.len());
    out.extend_from_slice(&(json.len() as u32).to_be_bytes());
    out.extend_from_slice(&json);
    Ok(out)
}

/// Take the next whole frame's payload off the front of `buf`: `None` until
/// one is there.
pub fn take_frame(buf: &mut Vec<u8>) -> Result<Option<Vec<u8>>, FrameError> {
    if buf.len() < 4 {
        return Ok(None);
    }
    let len = u32::from_be_bytes([buf[0], buf[1], buf[2], buf[3]]) as usize;
    if len > MAX_MESSAGE_LEN {
        return Err(FrameError::TooLong(len));
    }
    if buf.len() < 4 + len {
        return Ok(None);
    }
    let payload = buf[4..4 + len].to_vec();
    buf.drain(..4 + len);
    Ok(Some(payload))
}

/// Read one payload's JSON as `T`.
pub fn decode<T: for<'de> Deserialize<'de>>(payload: &[u8]) -> Result<T, FrameError> {
    serde_json::from_slice(payload).map_err(|e| FrameError::Json(e.to_string()))
}

/// What the client sends.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ClientMessage {
    /// The first message, and only the first.
    Hello(ClientHello),
    /// A read or a write.
    Request(Request),
    /// A kind this build doesn't know (a newer client's): ignored.
    #[serde(other)]
    Unknown,
}

/// The client's first message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClientHello {
    /// The protocol numbers the client speaks ([`PROTOCOLS`]). Frozen.
    pub protocols: Vec<u16>,
    /// The client's Shelbi version, to show and to explain. Never decides
    /// what works.
    #[serde(default)]
    pub shelbi_version: String,
    /// What the client is, for the hub's log (`Shelbi Remote 1.0 (iOS)`).
    #[serde(default)]
    pub client: String,
    /// The features the client has.
    #[serde(default)]
    pub features: Vec<String>,
}

impl ClientHello {
    /// A hello from this build: [`PROTOCOLS`], `shelbi_version`, and the
    /// features the client has.
    pub fn new(client: impl Into<String>, shelbi_version: impl Into<String>, features: &[&str]) -> Self {
        ClientHello {
            protocols: PROTOCOLS.to_vec(),
            shelbi_version: shelbi_version.into(),
            client: client.into(),
            features: features.iter().map(|f| f.to_string()).collect(),
        }
    }
}

/// One request: `id` is the client's, unique on the connection, and comes
/// back on its [`Reply`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Request {
    pub id: u64,
    pub call: Call,
}

/// What the hub sends.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum HubMessage {
    /// The answer to the hello: the protocol chosen, and the hub's features.
    Welcome(Welcome),
    /// The answer to a hello the hub shares no protocol with. The hub closes
    /// the stream after it.
    Refused(Refusal),
    /// The answer to one request.
    Reply(Reply),
    /// The hub's features again, because they changed (a setting). The client
    /// agrees again and follows the new list.
    Features {
        #[serde(default)]
        features: Vec<HubFeature>,
        /// What the hub says about the list as a whole ([`Welcome::notice`]).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        notice: Option<String>,
    },
    /// Something changed: the client reads it again.
    Changed(ChangeNote),
    /// A kind this build doesn't know (a newer hub's): ignored.
    #[serde(other)]
    Unknown,
}

/// The hub's answer to a hello it can speak.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Welcome {
    /// The protocol number chosen: the highest both sides know.
    pub protocol: u16,
    /// The hub's Shelbi version, to show and to explain.
    #[serde(default)]
    pub shelbi_version: String,
    /// The hub's machine, by the name its user knows it by, for messages
    /// ("Shelbi on devbox ...").
    #[serde(default)]
    pub machine: String,
    /// Every feature the hub knows, each available or missing with its reason.
    #[serde(default)]
    pub features: Vec<HubFeature>,
    /// The one project this connection may touch, when it was opened for one
    /// (a remote window's). `None`: every project on the machine.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    /// What the hub says about its list as a whole, for a banner: why every
    /// feature is missing when its settings can't be read. `None`: nothing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notice: Option<String>,
}

/// Which side has to update for two sides with no protocol in common.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Update {
    /// The hub's Shelbi is too old for the client.
    Hub,
    /// The client is too old for the hub.
    Client,
    /// A value this build doesn't know.
    #[serde(other)]
    Other,
}

/// The hub's answer to a hello it shares no protocol with.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Refusal {
    /// The protocol numbers the hub speaks. Frozen.
    pub hub_protocols: Vec<u16>,
    /// Which side has to update. Frozen.
    pub update: Update,
    /// The same as a sentence a person understands. Frozen.
    pub message: String,
    /// The hub's Shelbi version.
    #[serde(default)]
    pub shelbi_version: String,
    /// The hub's machine.
    #[serde(default)]
    pub machine: String,
}

/// The protocol both `ours` and `theirs` know, the highest; or, when they
/// share none, which side has to update: the one whose newest is older.
pub fn choose_protocol(client: &[u16], hub: &[u16]) -> Result<u16, Update> {
    if let Some(shared) = client.iter().filter(|p| hub.contains(p)).max() {
        return Ok(*shared);
    }
    let newest = |list: &[u16]| list.iter().copied().max().unwrap_or(0);
    if newest(client) < newest(hub) {
        Err(Update::Client)
    } else {
        Err(Update::Hub)
    }
}

impl Refusal {
    /// The hub's refusal of a client it shares no protocol with: who updates,
    /// in words.
    pub fn new(update: Update, shelbi_version: &str, machine: &str) -> Refusal {
        let message = match update {
            Update::Hub => format!(
                "Shelbi on {machine} ({shelbi_version}) is too old for this app. Update Shelbi on {machine}."
            ),
            Update::Client | Update::Other => format!(
                "This app is too old for Shelbi on {machine} ({shelbi_version}). Update the app."
            ),
        };
        Refusal {
            hub_protocols: PROTOCOLS.to_vec(),
            update,
            message,
            shelbi_version: shelbi_version.to_string(),
            machine: machine.to_string(),
        }
    }
}

/// The answer to one request: `ok` or `error`, exactly one of them.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Reply {
    /// The request's id.
    pub id: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ok: Option<Box<Answer>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<Box<RemoteError>>,
}

impl Reply {
    /// A successful reply.
    pub fn ok(id: u64, answer: Answer) -> Reply {
        Reply {
            id,
            ok: Some(Box::new(answer)),
            error: None,
        }
    }

    /// A failed reply.
    pub fn error(id: u64, error: RemoteError) -> Reply {
        Reply {
            id,
            ok: None,
            error: Some(Box::new(error)),
        }
    }

    /// The reply as a result. One with neither (a hub's bug) is an error.
    pub fn into_result(self) -> Result<Answer, Box<RemoteError>> {
        match (self.ok, self.error) {
            (_, Some(error)) => Err(error),
            (Some(answer), None) => Ok(*answer),
            (None, None) => Err(Box::new(RemoteError::failed("The hub answered with nothing."))),
        }
    }
}

/// Something changed on the hub. It says what, roughly; the client reads it
/// again with the calls it already has.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ChangeNote {
    /// The project it is in. `None`: the machine as a whole (a project added
    /// or removed).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    /// What changed. Empty, or only kinds this build doesn't know: read
    /// everything about the project again.
    #[serde(default)]
    pub topics: Vec<Topic>,
}

/// What a [`ChangeNote`] is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Topic {
    /// The machine's projects.
    Projects,
    /// A project's issues.
    Board,
    /// A project's sessions: an agent started, stopped, or needs you.
    Sessions,
    /// A project's jobs.
    Jobs,
    /// A project's Zen Mode.
    Zen,
    /// A kind this build doesn't know.
    #[serde(other)]
    Other,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_round_trip_and_wait_for_the_whole_message() {
        let framed = encode(&ClientMessage::Hello(ClientHello::new("t", "0.19.0", &["board.read"]))).unwrap();
        let mut buf = framed[..framed.len() - 1].to_vec();
        assert_eq!(take_frame(&mut buf), Ok(None));
        buf.push(*framed.last().unwrap());
        buf.extend_from_slice(&framed[..2]);
        let payload = take_frame(&mut buf).unwrap().unwrap();
        assert_eq!(buf.len(), 2, "the start of the next frame stays");
        let back: ClientMessage = decode(&payload).unwrap();
        assert!(matches!(back, ClientMessage::Hello(h) if h.features == ["board.read"]));
        let mut huge = ((MAX_MESSAGE_LEN + 1) as u32).to_be_bytes().to_vec();
        assert!(matches!(take_frame(&mut huge), Err(FrameError::TooLong(_))));
    }

    #[test]
    fn the_highest_shared_protocol_wins() {
        assert_eq!(choose_protocol(&[1, 2, 3], &[2, 3, 4]), Ok(3));
        assert_eq!(choose_protocol(&[1], &[1]), Ok(1));
    }

    #[test]
    fn with_none_shared_the_older_side_updates() {
        assert_eq!(choose_protocol(&[1], &[2, 3]), Err(Update::Client));
        assert_eq!(choose_protocol(&[4, 5], &[1, 2]), Err(Update::Hub));
        assert_eq!(choose_protocol(&[], &[1]), Err(Update::Client));
    }

    #[test]
    fn a_refusal_names_the_side_to_update() {
        let r = Refusal::new(Update::Hub, "0.19.0", "devbox");
        assert_eq!(r.message, "Shelbi on devbox (0.19.0) is too old for this app. Update Shelbi on devbox.");
        let r = Refusal::new(Update::Client, "0.25.0", "devbox");
        assert_eq!(r.message, "This app is too old for Shelbi on devbox (0.25.0). Update the app.");
    }

    #[test]
    fn unknown_message_kinds_and_fields_are_ignored() {
        let msg: HubMessage = decode(br#"{"type":"hologram","depth":3}"#).unwrap();
        assert_eq!(msg, HubMessage::Unknown);
        let msg: ClientMessage = decode(br#"{"type":"wave"}"#).unwrap();
        assert_eq!(msg, ClientMessage::Unknown);
        let msg: HubMessage = decode(
            br#"{"type":"changed","project":"web","topics":["board","weather"],"urgency":"high"}"#,
        )
        .unwrap();
        assert_eq!(
            msg,
            HubMessage::Changed(ChangeNote {
                project: Some("web".into()),
                topics: vec![Topic::Board, Topic::Other],
            })
        );
    }

    #[test]
    fn the_frozen_hello_reads_from_any_protocol() {
        // A future client's hello: more numbers, fields we've never heard of.
        let hello: ClientMessage =
            decode(br#"{"type":"hello","protocols":[1,2,7],"shelbi_version":"3.0.0","avatar":"x"}"#).unwrap();
        let ClientMessage::Hello(hello) = hello else { panic!() };
        assert_eq!(hello.protocols, [1, 2, 7]);
        assert!(hello.features.is_empty());
    }
}
