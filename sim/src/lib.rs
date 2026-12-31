//! `shelbi-sim`: runs one simulator, in a process of its own that outlives the
//! app and the hub, and shares its screen and its touch over a local socket.
//! See `sim/README.md` for how the pieces fit.
//!
//! - [`cli`]: the commands.
//! - [`host`]: one simulator from start to end.
//! - `licenses`: what `shelbi-sim licenses` prints.
//! - [`teardown`]: letting a device go, and the only code that stops or deletes one.
//! - [`live`]: the screen, captured once for everyone who watches.
//! - [`input`]: everyone's touches, one at a time.
//! - [`screen`]: how big the screen is and which way it is turned.
//! - [`server`]: the socket.
//! - [`backend`]: the devices themselves.

/// Say something in the simulator's log: its host's stderr.
#[macro_export]
macro_rules! log {
    ($($arg:tt)*) => {
        eprintln!("{} {}", chrono::Utc::now().format("%Y-%m-%dT%H:%M:%S%.3fZ"), format_args!($($arg)*))
    };
}

pub mod backend;
pub mod cli;
pub mod h264;
pub mod host;
pub mod input;
mod licenses;
pub mod live;
pub mod screen;
pub mod server;
pub mod teardown;
pub mod turn;

use std::sync::Arc;

use tokio::sync::watch;

/// The connection to the device, for the parts that use it. `None` while there
/// is none: before it is up, and between a lost connection and the next.
pub type LinkNow = watch::Receiver<Option<Arc<dyn backend::Link>>>;
