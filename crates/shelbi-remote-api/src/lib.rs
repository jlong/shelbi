//! # shelbi-remote-api
//!
//! The messages of the **remote API**: a small way for a phone (Shelbi
//! Remote), and later a remote window on the desktop, to read and act on a
//! hub. The hub answers it with the `remote` relay service
//! (`shelbi_proto::RelayService::Remote`); the client end is
//! `shelbi_client_core::remote`. This crate holds the types and the pure rules
//! both ends share, and no I/O.
//!
//! It must work when the two sides run different versions: a phone updates from
//! a store on its own schedule. A remote window on the desktop speaks the
//! relay's `query` and `control` services instead of this API, and agrees on
//! features by the same rules ([`window`]).
//!
//! ## Features are the contract
//!
//! When they connect, each side says which [features](features) it has
//! (`issues.move`, `review.diff`, ...), and each uses only what both have
//! ([`Agreement`]). The Shelbi version travels too, but only to show and to
//! explain what is missing, never to decide what works. This follows the
//! session protocol's capabilities (`shelbi_proto::capability`).
//!
//! - **Within a feature, only add.** Fields are added, never changed or
//!   removed. Unknown fields, kinds and features are ignored (every enum a
//!   reader might meet a newer value of has an `Other` or `Unknown` variant).
//!   A change that can't be made that way is a new feature with a new name.
//! - **A missing feature comes with a reason** ([`Missing`]): that Shelbi
//!   doesn't have it, it is turned off there, or this device isn't allowed it.
//! - **The hub can send its list again** while connected
//!   ([`HubMessage::Features`]), and the client follows it.
//! - **`plugin.` names are kept for plugins** (`plugin.<name>.<feature>`, see
//!   [`features::plugin_feature`]). No built-in feature uses them.
//! - **A feature isn't a permission.** The hub checks every request, whatever
//!   the lists say.
//!
//! Nothing here is about phones: a remote window agrees the same way, on a list
//! of its own ([`window`]).
//!
//! ## One protocol number, for the basics only
//!
//! [`PROTOCOLS`] covers the first message and the framing, nothing else. The
//! client's [`ClientHello`] lists the numbers it knows, and the hub picks the
//! highest both know ([`choose_protocol`]). When they share none, the hub
//! answers a [`Refusal`] that names the side to update. Adding a field, a
//! method or a feature never changes the number. See [`protocol`].
//!
//! ## What travels
//!
//! - [`Call`]s are requests (reads and writes). Each belongs to one feature
//!   ([`Call::feature`]).
//! - Each write names the state it expects ([`IssueRevision`], or the Zen
//!   state it saw), and the hub refuses it with [`ErrorKind::Stale`] when that
//!   is out of date.
//! - A [`ChangeNote`] says something changed; the client reads again.
//! - Terminals don't go through this API. They use the session protocol.
//!
//! ## Pairing
//!
//! [`pairing`] is what comes before any of this: the code a machine shows and
//! the one exchange a phone has with it to put its own key there.
//!
//! ## Recorded answers
//!
//! `recorded/` holds what each release's hub answered and its client sent,
//! one folder per release (`current/` is this build). CI reads every answer
//! with the current client (`shelbi-client-core`'s `remote_recorded` test) and
//! sends every request to the current hub (`shelbi-orchestrator`'s
//! `remote_api_recorded`), checking nothing recorded is lost on the way
//! ([`replay::lost`]), so a change that breaks an older side fails before it
//! ships.

pub mod calls;
pub mod error;
pub mod features;
pub mod models;
pub mod pairing;
pub mod protocol;
pub mod replay;
pub mod window;

pub use calls::{Call, METHODS};
pub use error::{ErrorKind, RemoteError, Stale};
pub use features::{Agreement, HubFeature, Missing, MissingFeature};
pub use models::*;
pub use protocol::{
    choose_protocol, decode, encode, take_frame, ChangeNote, ClientHello, ClientMessage, FrameError, HubMessage,
    Refusal, Reply, Request, Topic, Update, Welcome, FIRST_SHELBI_VERSION, MAX_MESSAGE_LEN, PROTOCOLS,
};
