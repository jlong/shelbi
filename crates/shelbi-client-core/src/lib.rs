//! # shelbi-client-core
//!
//! The portable half of the session client: a [`Connection`] to one session
//! over any byte stream, the background [`reader`] that turns its output into
//! [`SessionEvent`]s, and the hub's end of a relay ([`RelayChannel`]), which
//! carries every session on a machine, and its services, over one channel.
//!
//! It is what a phone needs from `shelbi-client`, so it depends on nothing that
//! a phone can't have: no `shelbi-session`, no process starting, no PTY, no
//! local Shelbi home, no C code. Its dependencies are `shelbi-proto`,
//! `shelbi-remote-api` (the remote API's messages, types only) and
//! `thiserror`. It builds for `aarch64-apple-ios` and `aarch64-linux-android`
//! (CI checks both). `shelbi-client` re-exports all of it, so desktop callers
//! name these types through `shelbi_client` as before.
//!
//! ## Any byte stream
//!
//! A [`Connection`] is opened over a [`Transport`]: anything that splits into
//! a blocking read half and write half. A relay stream
//! ([`RelayStream`]) is one; a [`RelayChannel`] in turn runs over any pair of
//! blocking [`Read`](std::io::Read)/[`Write`](std::io::Write) halves, such as
//! an SSH channel bridged out of an async library.
//!
//! ## The `local` feature
//!
//! Sessions on this machine are reached over their local socket
//! (`~/.shelbi/sessions/<short-id>/sock`). That needs `shelbi-core`'s
//! cross-platform `UnixStream`, so it sits behind the `local` feature:
//! `LocalTransport`, `Connection::open` and `Connection::handshake` (with
//! their `_with_timeout` forms), and `probe_handshake`. `shelbi-client` turns
//! it on; a phone leaves it off.
//!
//! ## Runtime-agnostic by design
//!
//! No tokio and no async runtime: the request API is blocking and output
//! arrives on a plain OS thread over channels. A caller that wants async (gpui,
//! or a phone's runtime) wraps the blocking API itself.
//!
//! ## Modules
//!
//! - [`connect`]: open a connection, perform the hello handshake, and issue
//!   blocking requests; capability-gated, with frozen-core fallbacks.
//! - [`reader`]: the background reader that turns the output/event stream into
//!   channel messages.
//! - [`relay`]: the hub's end of `shelbi relay`, and the framing of its
//!   request/response service streams.
//! - [`remote`]: the client end of the remote API: a phone's reads and
//!   writes on a hub, agreed by feature rather than by version.
//! - [`transport`]: the [`Transport`] seam a connection runs over.
//! - [`colors`]: the colors this process draws sessions in, told to each one
//!   it shows.
//! - [`error`]: the crate's error type.

pub mod colors;
pub mod connect;
pub mod error;
pub mod reader;
pub mod relay;
pub mod remote;
pub mod transport;

#[cfg(feature = "local")]
pub use connect::probe_handshake;
pub use connect::{Connection, SessionEvents};
pub use error::ClientError;
pub use reader::SessionEvent;
pub use relay::{link_lost, QueryStream, RelayChannel, RelayStream};
pub use remote::{CallError, RemoteClient, RemoteEvent, RemoteOpenError};
#[cfg(feature = "local")]
pub use transport::LocalTransport;
pub use transport::Transport;
