//! What a kind of device can do, behind one interface: iOS simulators
//! ([`ios`]), Android emulators ([`android`]), and pretend ones for tests
//! ([`fake`]).
//!
//! A [`Backend`] is the machine's devices: listing, making, starting, stopping.
//! A [`Link`] is the open connection to one that is on: its screen and its
//! touch. The host ([`crate::host`]) decides *whether* a device may be stopped or
//! deleted. A backend just does it.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use async_trait::async_trait;
use shelbi_proto::sim::{Picture, SimButton, SimOrientation, SimScreen, SimTextSize, SimView, TouchPhase};
use shelbi_state::simulators::{SimDevice, SimInventory, SimPlatform, SimSupport};

pub mod android;
pub mod fake;
pub mod ios;

/// The devices of one platform on this machine.
#[async_trait]
pub trait Backend: Send + Sync {
    fn platform(&self) -> SimPlatform;

    /// Its devices, the models one can be made of, and what works here. A
    /// platform whose tools aren't installed has none, and says why.
    async fn inventory(&self) -> Result<SimInventory>;

    /// What works here.
    async fn support(&self) -> SimSupport;

    /// The devices there are now that can be used.
    async fn devices(&self) -> Result<Vec<SimDevice>>;

    /// The id of the device Shelbi made as `name`, if there is one. `udid` is
    /// its id as written down, and empty when its making was cut short. Where
    /// the platform can tell, also one that can't be used any more.
    async fn made(&self, name: &str, udid: &str) -> Result<Option<String>> {
        let ours = |d: &SimDevice| if udid.is_empty() { d.name == name } else { d.udid == udid };
        Ok(self.devices().await?.into_iter().find(ours).map(|d| d.udid))
    }

    /// The ids of devices Shelbi made that no simulator has any more. Only where
    /// it is certain that they are Shelbi's.
    async fn leftovers(&self) -> Result<Vec<String>> {
        Ok(Vec::new())
    }

    /// What identifies the run the device `udid` is in: the same for as long as
    /// it stays on, and never the same again once it has been off. `None` when it
    /// is off.
    async fn run_of(&self, udid: &str) -> Result<Option<String>>;

    /// Turn the device on, with no window. Done when the tools have started it,
    /// which is before it can be used ([`Self::wait_booted`]).
    async fn boot(&self, udid: &str) -> Result<Boot>;

    /// Wait for a device that is on to be ready for use.
    async fn wait_booted(&self, udid: &str) -> Result<()>;

    /// Make a new device of `like`'s model and system, called `name`. Returns its id.
    async fn make(&self, like: &SimDevice, name: &str) -> Result<String>;

    /// Turn the device off. Fine if it is off already.
    async fn shutdown(&self, udid: &str) -> Result<()>;

    /// Delete the device and everything on it.
    async fn delete(&self, udid: &str) -> Result<()>;

    /// Open the connection to a device that is on. `dir` is the simulator's own
    /// directory, for a socket or a log.
    async fn connect(&self, udid: &str, dir: &Path) -> Result<Arc<dyn Link>>;

    /// End whatever an earlier host's connection left running for the simulator
    /// whose directory is `dir`.
    async fn clear_leftovers(&self, dir: &Path);

    /// Install the app at `app` on the device `udid`, which is on. Returns the
    /// app's id (`com.example.app`) when the app says it.
    async fn install(&self, udid: &str, app: &Path) -> Result<Option<String>>;

    /// Open the app `bundle` on the device `udid`, quitting it first if it is
    /// open, and pass it `args`. Returns its process id when the tools say it.
    async fn launch(&self, udid: &str, bundle: &str, args: &[String]) -> Result<Option<u32>>;

    /// The command that prints the device's log, as `ask` says, to its stdout.
    async fn logs(&self, udid: &str, ask: &LogAsk) -> Result<tokio::process::Command>;
}

/// Which of a device's log to print.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogAsk {
    /// Only what the app with this id writes.
    pub app: Option<String>,
    /// Go on printing what comes, instead of what came.
    pub follow: bool,
    /// How far back to start, when not following.
    pub last: Duration,
}

impl Default for LogAsk {
    fn default() -> Self {
        LogAsk { app: None, follow: false, last: Duration::from_secs(300) }
    }
}

/// How a [`Backend::boot`] went.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Boot {
    Started,
    /// It was on already, so it wasn't this that started it.
    AlreadyOn,
}

/// An open connection to a device. Its host is the only one there is.
#[async_trait]
pub trait Link: Send + Sync {
    /// What this connection can do.
    fn view(&self) -> SimView;

    /// The screen as it is to be shown, the way the device is held now.
    async fn screen(&self) -> Result<SimScreen>;

    /// Start the live screen, at `scale` of the device's own pixels or more. The
    /// first picture needs no earlier one.
    async fn watch(&self, scale: f64) -> Result<Box<dyn Pictures>>;

    /// Open the way in for touches and keys. Only one may be open at a time.
    async fn open_input(&self) -> Result<Box<dyn InputStream>>;

    /// Hold the device another way.
    async fn rotate(&self, to: SimOrientation) -> Result<()>;

    /// The screen now, as a PNG.
    async fn screenshot(&self) -> Result<Vec<u8>>;

    /// Change one of the device's settings. Needs no touch: a device shown as
    /// screenshots takes it too.
    async fn set_ui(&self, ui: Ui) -> Result<()>;

    /// Returns when the connection is gone, with why.
    async fn ended(&self) -> String;

    /// Close it. Everything opened from it has been closed before.
    async fn close(&self);
}

/// A setting of the device's own, as Settings has it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ui {
    Appearance { dark: bool },
    TextSize(SimTextSize),
}

/// The live screen, while it is being captured.
#[async_trait]
pub trait Pictures: Send {
    /// The next picture, once the screen changes. `None` when there are no more.
    /// Safe to drop while waiting.
    async fn next(&mut self) -> Option<Result<Picture>>;

    /// End the capture. Always called: idb goes on encoding for a client that
    /// leaves without a word.
    async fn stop(self: Box<Self>);
}

/// The way in for touches and keys.
#[async_trait]
pub trait InputStream: Send {
    async fn send(&mut self, event: Event) -> Result<()>;

    /// Close it. `Ok` once the device has taken everything that was sent.
    async fn finish(self: Box<Self>) -> Result<()>;
}

/// A character a keyboard can't type, by its place in the text: what an
/// [`InputStream`] that refused [`Event::Text`] for it fails with. Nothing of
/// the text was typed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Untypeable {
    /// Which character, counted in characters from the start.
    pub at: usize,
}

impl std::fmt::Display for Untypeable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "the character at {} can't be typed on the device's keyboard", self.at)
    }
}

impl std::error::Error for Untypeable {}

/// One thing sent to the device. Positions are in points on the device held
/// upright, or on the screen as shown where the device takes them so
/// ([`crate::turn`]).
#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    Touch { phase: TouchPhase, x: f64, y: f64 },
    /// Two fingers at once.
    TwoTouch { phase: TouchPhase, at: [(f64, f64); 2] },
    Swipe { from: (f64, f64), to: (f64, f64), millis: u32 },
    Pinch { x: f64, y: f64, scale: f64, millis: u32 },
    Text(String),
    Key { code: u32, down: bool },
    Button { button: SimButton, down: bool },
}
