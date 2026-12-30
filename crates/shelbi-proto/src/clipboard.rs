//! Clipboard frames: a program in a pane and the clipboard of the device the
//! pane is shown on. NOT FROZEN (see [`crate::capability::CLIPBOARD`]).
//!
//! A request travels program → session → the **one** client that controls the
//! pane, and its reply the same way back. The session gives each hop its own
//! id, so a reply only ever answers the request it was made for.

use serde::{Deserialize, Serialize};

/// The most clipboard text one request or reply carries, in bytes of UTF-8.
pub const MAX_CLIPBOARD_BYTES: usize = 1024 * 1024;

/// Text on its way to or from a clipboard. Its `Debug` says only how long it
/// is, so logging a frame or an event never logs what the user copied.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ClipboardText(String);

impl ClipboardText {
    /// Wrap `text`.
    pub fn new(text: impl Into<String>) -> Self {
        Self(text.into())
    }

    /// The text itself.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The text itself, owned.
    pub fn into_string(self) -> String {
        self.0
    }

    /// Whether it is over [`MAX_CLIPBOARD_BYTES`].
    pub fn is_too_large(&self) -> bool {
        self.0.len() > MAX_CLIPBOARD_BYTES
    }
}

impl std::fmt::Debug for ClipboardText {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "ClipboardText({} bytes)", self.0.len())
    }
}

/// What a clipboard request asks for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "kebab-case")]
pub enum ClipboardOp {
    /// Put this text on the clipboard.
    Copy {
        /// The text.
        text: ClipboardText,
    },
    /// Read the clipboard's text. The client asks its user first.
    Read,
    /// Nothing to do but tell the user: the session turned down an OSC 52 the
    /// program printed, and the program has no way to hear why.
    Refused {
        /// What was turned down.
        what: Osc52Refusal,
    },
    /// An operation added by a newer peer.
    #[serde(other)]
    Unknown,
}

/// Why the session turned down an OSC 52.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Osc52Refusal {
    /// It asked to read the clipboard. A terminal's answer has no addressee:
    /// it is typed at whatever reads the PTY once the user has decided.
    Read,
    /// Its text was over [`MAX_CLIPBOARD_BYTES`].
    TooLarge,
    /// A reason added by a newer session.
    #[serde(other)]
    Unknown,
}

/// A clipboard request, from a program to its session or from the session to
/// the controlling client.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClipboardRequest {
    /// The sender's id for it, echoed in the [`ClipboardReply`].
    pub id: u64,
    /// What it asks for.
    #[serde(flatten)]
    pub op: ClipboardOp,
}

/// How a clipboard request ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ClipboardOutcome {
    /// Done: the text was copied, or is in the reply.
    Done,
    /// The user said no.
    Denied,
    /// The pane isn't the one the user is in, or stopped being it.
    NotInFront,
    /// No client controls the pane, or the one that did went away.
    NoClient,
    /// The client, or the terminal it runs in, can't do it.
    Unsupported,
    /// The text is over [`MAX_CLIPBOARD_BYTES`].
    TooLarge,
    /// Another request from the pane is still waiting for its answer.
    Busy,
    /// The clipboard holds no text.
    Empty,
    /// The request came from a process that doesn't run in the pane.
    NotThisPane,
    /// An outcome added by a newer peer.
    #[serde(other)]
    Unknown,
}

/// The answer to a [`ClipboardRequest`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClipboardReply {
    /// The request's id.
    pub id: u64,
    /// How it ended.
    pub outcome: ClipboardOutcome,
    /// The clipboard's text, for a read that was [`ClipboardOutcome::Done`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<ClipboardText>,
    /// Something for the user to know or do, when the client has it to say.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

impl ClipboardReply {
    /// A reply with neither text nor a note.
    pub fn new(id: u64, outcome: ClipboardOutcome) -> Self {
        Self { id, outcome, text: None, note: None }
    }

    /// A read's answer: `text`, or why it can't be given.
    pub fn read(id: u64, text: String) -> Self {
        let text = ClipboardText::new(text);
        if text.as_str().is_empty() {
            Self::new(id, ClipboardOutcome::Empty)
        } else if text.is_too_large() {
            Self::new(id, ClipboardOutcome::TooLarge)
        } else {
            Self { text: Some(text), ..Self::new(id, ClipboardOutcome::Done) }
        }
    }

    /// The same reply, saying `note` too.
    pub fn with_note(mut self, note: Option<String>) -> Self {
        self.note = note;
        self
    }
}

/// The session takes back a request it made of a client: the program that asked
/// is gone, or another client took control.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClipboardCancel {
    /// The request's id.
    pub id: u64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_never_shows_the_text() {
        let request = ClipboardRequest { id: 1, op: ClipboardOp::Copy { text: ClipboardText::new("hunter2") } };
        let reply = ClipboardReply::read(1, "hunter2".into());
        for shown in [format!("{request:?}"), format!("{reply:?}")] {
            assert!(!shown.contains("hunter2") && shown.contains("7 bytes"), "{shown}");
        }
    }

    #[test]
    fn a_read_is_bounded_and_an_empty_clipboard_says_so() {
        assert_eq!(ClipboardReply::read(1, String::new()).outcome, ClipboardOutcome::Empty);
        let most = ClipboardReply::read(1, "x".repeat(MAX_CLIPBOARD_BYTES));
        assert_eq!(most.outcome, ClipboardOutcome::Done);
        let over = ClipboardReply::read(1, "x".repeat(MAX_CLIPBOARD_BYTES + 1));
        assert_eq!((over.outcome, over.text), (ClipboardOutcome::TooLarge, None));
    }

    #[test]
    fn what_a_newer_peer_adds_still_decodes() {
        let request: ClipboardRequest = serde_json::from_str(r#"{"id":4,"op":"watch"}"#).unwrap();
        assert_eq!(request.op, ClipboardOp::Unknown);
        let reply: ClipboardReply = serde_json::from_str(r#"{"id":4,"outcome":"later"}"#).unwrap();
        assert_eq!(reply.outcome, ClipboardOutcome::Unknown);
    }
}
