//! # shelbi-mobile-core
//!
//! Shelbi Remote's shared core: everything the phone app does that isn't
//! drawing. The iPhone app (`mobile/ios`) draws it through UniFFI, and the
//! Android app will draw the same core.
//!
//! - [`store`]: the machines this phone knows, kept in one file in protected
//!   storage. Nothing from a project is kept beyond each machine's last
//!   summary.
//! - [`code`]: reading a pairing code (or a Tailscale SSH machine's details)
//!   into what the confirm sheet shows.
//! - [`keys`]: the phone's keys, which live in the platform's keystore (the
//!   Secure Enclave on an iPhone). The core only ever asks for a signature.
//! - [`ssh`]: reaching a machine, checking its host key against the one the
//!   pairing gave, signing in, and running one command over one channel.
//! - [`pair`]: the one exchange with the pairing command that puts the
//!   phone's key on the machine.
//! - [`link`]: a live connection to one machine's Shelbi: SSH, then
//!   `shelbi relay`, then the remote API, agreed by feature.
//! - [`state`]: what each machine's connection is doing, and how a failure
//!   reads (asleep, too old, removed, wrong host key, ...).
//! - [`core`]: the object the app holds ([`Core`]).
//!
//! Nothing here stays connected in the background. The app calls
//! [`Core::connect_all`] when it comes to the front and
//! [`Core::disconnect_all`] when it leaves; sessions keep running on the
//! machines.

pub mod code;
pub mod core;
pub mod error;
pub mod hostkey;
pub mod keys;
pub mod link;
pub mod pair;
pub mod reach;
pub mod ssh;
pub mod state;
pub mod store;

pub use crate::core::{Core, CoreListener};
pub use error::CoreError;
pub use keys::{KeyError, PhoneKeys};

uniffi::setup_scaffolding!();
