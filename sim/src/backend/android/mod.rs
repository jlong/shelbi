//! Android emulators, on a Mac with Apple Silicon. The SDK's own `emulator` runs
//! them, with no window. Their screen, touch and typing go through the interface
//! it has for that ([`emulator`]), and apps and logs through `adb` ([`adb`]).
//!
//! What the spike found it needs (`docs:Research/simulator-panes-spike.md`):
//!
//! - The options in [`run`] that keep an emulator cheap, private and mortal.
//! - Everything in a folder of Shelbi's own ([`avd`]). The user's devices, their
//!   list of running emulators and their `adb` are never touched.
//! - Pictures come turned as the device is, and touches go to it held upright.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use async_trait::async_trait;
use shelbi_proto::sim::{SimOrientation, SimScreen, SimView};
use shelbi_state::simulators::{ListedDevice, SimDevice, SimInventory, SimPlatform, SimSupport, SupportLevel};
use tokio::time::Instant;

use super::{Backend, Boot, InputStream, Link, LogAsk, Pictures, Ui};

mod adb;
mod apk;
mod avd;
pub mod emulator;
mod encode;
mod run;
mod sdk;
mod video;

#[cfg(test)]
#[path = "../../../tests/common/pretend_sdk.rs"]
mod pretend_sdk;

use adb::Adb;
use avd::Own;
use emulator::Emulator;
use run::{Run, Runs};
use sdk::{Facts, Sdk, Shape};
use video::{Kept, Video};

/// How often the emulator is called, so it knows someone has it.
const CALL_EVERY: Duration = Duration::from_secs(5);
/// How many of those calls in a row may fail before the connection counts as gone.
const CALLS_LOST: u32 = 3;
/// How long Android gets to start. The first start of a device takes longest.
const START: Duration = Duration::from_secs(300);

pub struct Android;

/// The tools and the folder, for something that is about to use them.
struct Tools {
    sdk: Sdk,
    own: Own,
}

impl Tools {
    fn find() -> Result<Tools> {
        let sdk = Facts::of_tools(&env).sdk.context("the Android SDK isn't there any more")?;
        Ok(Tools { sdk, own: Own::resolve()? })
    }

    fn runs(&self) -> Runs<'_> {
        Runs { own: &self.own }
    }

    fn adb(&self, run: &Run) -> Adb {
        Adb::new(&self.own, &self.sdk, run.serial())
    }

    /// The `adb` of the device `udid`, which has to be on.
    fn adb_of(&self, udid: &str) -> Result<Adb> {
        Ok(self.adb(&self.runs().now(udid).context("the device is off")?))
    }
}

fn env(key: &str) -> Option<PathBuf> {
    std::env::var_os(key).filter(|v| !v.is_empty()).map(PathBuf::from)
}

/// Do something that blocks.
async fn blocking<T: Send + 'static>(work: impl FnOnce(Tools) -> Result<T> + Send + 'static) -> Result<T> {
    tokio::task::spawn_blocking(move || work(Tools::find()?)).await?
}

/// Do something that blocks and goes by Shelbi's own files, with or without the
/// tools: a device has to be let go of after they are gone, too.
async fn by_files<T: Send + 'static>(work: impl FnOnce(Own, Option<Sdk>) -> Result<T> + Send + 'static) -> Result<T> {
    tokio::task::spawn_blocking(move || work(Own::resolve()?, Facts::of_tools(&env).sdk)).await?
}

#[async_trait]
impl Backend for Android {
    fn platform(&self) -> SimPlatform {
        SimPlatform::Android
    }

    async fn support(&self) -> SimSupport {
        Facts::gather().await.support()
    }

    async fn inventory(&self) -> Result<SimInventory> {
        let facts = Facts::gather().await;
        let support = facts.support();
        let Some(sdk) = facts.sdk.as_ref().filter(|_| support.level != SupportLevel::None) else {
            return Ok(SimInventory { support: vec![support], ..Default::default() });
        };
        let own = Own::resolve()?;
        let runs = Runs { own: &own };
        let listed = |device: SimDevice| {
            let in_use = runs.now(&device.udid).is_some();
            ListedDevice { platform: SimPlatform::Android, device, in_use, copy_only: false }
        };
        let mut devices: Vec<ListedDevice> = own.devices(sdk).into_iter().map(listed).collect();
        devices.extend(avd::users(sdk, &env));
        Ok(SimInventory { devices, models: facts.models(), support: vec![support] })
    }

    /// Only Shelbi's own, and of those the ones that can run.
    async fn devices(&self) -> Result<Vec<SimDevice>> {
        blocking(|tools| Ok(tools.own.devices(&tools.sdk))).await
    }

    async fn made(&self, name: &str, _udid: &str) -> Result<Option<String>> {
        // Its id is its name, in the letters a file may have.
        Ok(Own::resolve()?.find(name))
    }

    async fn leftovers(&self) -> Result<Vec<String>> {
        by_files(|own, _| own.leftovers(|| Ok(shelbi_state::simulators::read_simulators()?))).await
    }

    async fn run_of(&self, udid: &str) -> Result<Option<String>> {
        let udid = udid.to_string();
        by_files(move |own, _| Ok(Runs { own: &own }.now(&udid).map(|run| run.id()))).await
    }

    async fn boot(&self, udid: &str) -> Result<Boot> {
        let support = self.support().await;
        if support.level == SupportLevel::None {
            bail!(support.why.unwrap_or_default());
        }
        let udid = udid.to_string();
        blocking(move |tools| tools.runs().boot(&tools.sdk, &udid)).await
    }

    async fn wait_booted(&self, udid: &str) -> Result<()> {
        let tools = Tools::find()?;
        let until = Instant::now() + START;
        let mut emulator = None;
        loop {
            // Asked for anew each time: this is also what says it is still on.
            let Some(run) = tools.runs().now(udid) else {
                bail!("the emulator ended while Android was starting. {}", tools.runs().last_words(udid));
            };
            if emulator.is_none() {
                emulator = Emulator::connect(&run).await.ok();
            }
            // Each look is also the call that keeps it going.
            let up = match &emulator {
                Some(emulator) => emulator.booted().await.unwrap_or(false),
                None => false,
            };
            let adb = tools.adb(&run);
            if up && adb.booted().await {
                adb.prepare().await;
                return Ok(());
            }
            if Instant::now() >= until {
                bail!("Android didn't start within {} minutes", START.as_secs() / 60);
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    }

    async fn make(&self, like: &SimDevice, name: &str) -> Result<String> {
        let (like, name) = (like.clone(), name.to_string());
        blocking(move |tools| tools.own.make(&tools.sdk, &like, &name)).await
    }

    async fn shutdown(&self, udid: &str) -> Result<()> {
        let udid = udid.to_string();
        by_files(move |own, sdk| Runs { own: &own }.shutdown(sdk.as_ref(), &udid)).await
    }

    async fn delete(&self, udid: &str) -> Result<()> {
        let udid = udid.to_string();
        by_files(move |own, _| {
            if (Runs { own: &own }).now(&udid).is_some() {
                bail!("the device is still on");
            }
            own.delete(&udid)
        })
        .await
    }

    async fn connect(&self, udid: &str, _dir: &Path) -> Result<Arc<dyn Link>> {
        let tools = Tools::find()?;
        let run = tools.runs().now(udid).context("the device is off")?;
        let shape = tools.own.shape(udid)?;
        let emulator = Emulator::connect(&run).await?;
        let turned = emulator.turned().await?;
        let encoder = Kept::default();
        encoder.warm(shape);
        let adb = tools.adb(&run);
        Ok(Arc::new(Live { emulator, adb, shape, encoder, tmp: tools.own.tmp(), turned: Mutex::new(turned) }))
    }

    /// A host leaves nothing running: the emulator goes on, to be taken over.
    async fn clear_leftovers(&self, _dir: &Path) {}

    async fn install(&self, udid: &str, app: &Path) -> Result<Option<String>> {
        Tools::find()?.adb_of(udid)?.install(app).await
    }

    async fn launch(&self, udid: &str, bundle: &str, args: &[String]) -> Result<Option<u32>> {
        Tools::find()?.adb_of(udid)?.launch(bundle, args).await
    }

    async fn logs(&self, udid: &str, ask: &LogAsk) -> Result<tokio::process::Command> {
        Tools::find()?.adb_of(udid)?.logs(ask).await
    }
}

struct Live {
    emulator: Emulator,
    adb: Adb,
    shape: Shape,
    encoder: Kept,
    tmp: PathBuf,
    /// How far the device is turned, as last seen.
    turned: Mutex<u16>,
}

/// The turn of a device held `held`, in the emulator's degrees.
fn degrees(held: SimOrientation) -> Result<u16> {
    match held {
        SimOrientation::Portrait => Ok(0),
        SimOrientation::LandscapeLeft => Ok(90),
        SimOrientation::LandscapeRight => Ok(270),
        // Android phones don't turn their screen over.
        SimOrientation::PortraitUpsideDown => Err(anyhow!("an Android device can't be held upside down")),
    }
}

fn screen(shape: Shape, turned: u16) -> SimScreen {
    let (width, height) = (f64::from(shape.width) / shape.scale(), f64::from(shape.height) / shape.scale());
    let (width, height) = if turned % 180 == 90 { (height, width) } else { (width, height) };
    // The pictures are turned already.
    SimScreen { width, height, scale: shape.scale(), turn: 0 }
}

#[async_trait]
impl Link for Live {
    fn view(&self) -> SimView {
        SimView { video: true, input: true, why: None }
    }

    async fn screen(&self) -> Result<SimScreen> {
        let turned = self.emulator.turned().await?;
        *self.turned.lock().unwrap() = turned;
        Ok(screen(self.shape, turned))
    }

    async fn watch(&self, scale: f64) -> Result<Box<dyn Pictures>> {
        Ok(Box::new(Video::start(&self.emulator, self.encoder.clone(), self.shape, scale, &self.tmp).await?))
    }

    async fn open_input(&self) -> Result<Box<dyn InputStream>> {
        // Each gesture is measured on a screen that was just looked at.
        let turned = *self.turned.lock().unwrap();
        Ok(Box::new(self.emulator.open_input(self.shape, turned)))
    }

    async fn rotate(&self, to: SimOrientation) -> Result<()> {
        self.emulator.turn(degrees(to)?).await
    }

    async fn screenshot(&self) -> Result<Vec<u8>> {
        self.emulator.screenshot().await
    }

    async fn set_ui(&self, ui: Ui) -> Result<()> {
        self.adb.set_ui(ui).await
    }

    async fn ended(&self) -> String {
        let mut lost = 0;
        loop {
            tokio::time::sleep(CALL_EVERY).await;
            match self.emulator.booted().await {
                Ok(_) => lost = 0,
                Err(e) => {
                    lost += 1;
                    if lost >= CALLS_LOST {
                        return format!("{e:#}");
                    }
                }
            }
        }
    }

    async fn close(&self) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_screen_is_measured_in_androids_points_and_turns() {
        let shape = Shape { width: 1080, height: 2400, density: 420 };
        let upright = screen(shape, 0);
        assert_eq!((upright.width.round(), upright.height.round(), upright.scale), (411.0, 914.0, 2.625));
        let turned = screen(shape, 270);
        assert_eq!((turned.width, turned.height, turned.turn), (upright.height, upright.width, 0));
        assert!(degrees(SimOrientation::PortraitUpsideDown).is_err());
    }
}
