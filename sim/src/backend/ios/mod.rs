//! iOS simulators. Apple's `simctl` lists, makes, starts and stops them. Their
//! screen and touch go through `idb_companion` where it is supported, and are
//! screenshots with no touch where it isn't.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{anyhow, bail, Result};
use async_trait::async_trait;
use shelbi_proto::sim::{Codec, Picture, SimOrientation, SimScreen, SimView};
use shelbi_state::simulators::{SimDevice, SimInventory, SimPlatform, SimSupport, SupportLevel};

use super::{Backend, Boot, InputStream, Link, LogAsk, Pictures, Ui};
use crate::turn;

mod companion;
pub mod idb;
mod simctl;

use companion::Companion;
use idb::Idb;

/// Names the `idb_companion` to use, over the one in the settings.
const COMPANION_ENV: &str = "SHELBI_IDB_COMPANION";
/// The first Xcode whose picture turns with the device, and that takes touches
/// as shown. Before it both stay upright.
const TURNS_ITSELF: u32 = 27;
const OLDEST_XCODE: u32 = 26;
const OLDEST_MACOS: u32 = 15;
/// How often a screen shown as screenshots is looked at.
const SCREENSHOT_EVERY: Duration = Duration::from_secs(1);

pub struct Ios;

/// What decides how a simulator can be shown.
#[derive(Debug, Clone, Default)]
struct Facts {
    xcode: Option<String>,
    macos: String,
    apple_silicon: bool,
    companion: Option<PathBuf>,
}

impl Facts {
    async fn gather() -> Facts {
        let first_line = |out: Vec<u8>| String::from_utf8_lossy(&out).lines().next().unwrap_or("").trim().to_string();
        let limit = Duration::from_secs(60);
        let (xcode, macos, arm) = tokio::join!(
            simctl::run("xcodebuild", &["-version"], limit),
            simctl::run("sw_vers", &["-productVersion"], limit),
            // Not this program's own architecture, which Rosetta can hide.
            simctl::run("sysctl", &["-n", "hw.optional.arm64"], limit),
        );
        Facts {
            xcode: xcode.ok().map(first_line).and_then(|line| line.strip_prefix("Xcode ").map(str::to_string)),
            macos: macos.map(first_line).unwrap_or_default(),
            apple_silicon: arm.map(first_line).is_ok_and(|arm| arm == "1"),
            companion: companion_path(),
        }
    }

    fn xcode_major(&self) -> u32 {
        self.xcode.as_deref().map_or(0, major)
    }

    fn support(&self) -> SimSupport {
        let (level, why) = self.judge();
        let tools = self.xcode.as_ref().map(|version| format!("Xcode {version}"));
        let wants_companion = level == SupportLevel::Screenshots && self.supported() && !self.has_companion();
        let wants_tools = level == SupportLevel::None && cfg!(target_os = "macos");
        SimSupport { platform: SimPlatform::Ios, level, why, tools, wants_companion, wants_tools }
    }

    /// Whether this Mac and its Xcode can show live video, given a companion.
    fn supported(&self) -> bool {
        self.xcode.is_some()
            && self.apple_silicon
            && major(&self.macos) >= OLDEST_MACOS
            && self.xcode_major() >= OLDEST_XCODE
    }

    fn has_companion(&self) -> bool {
        self.companion.as_deref().is_some_and(Path::is_file)
    }

    fn judge(&self) -> (SupportLevel, Option<String>) {
        const ONLY: &str = "Only screenshots are shown, with no touch.";
        let Some(xcode) = &self.xcode else {
            let why = if cfg!(target_os = "macos") {
                "Xcode isn't installed, or `xcode-select` doesn't point at it."
            } else {
                "iOS simulators run only on a Mac."
            };
            return (SupportLevel::None, Some(why.into()));
        };
        let screenshots = |why: String| (SupportLevel::Screenshots, Some(format!("{why} {ONLY}")));
        if !self.apple_silicon {
            return screenshots("Live video needs a Mac with Apple Silicon.".into());
        }
        if major(&self.macos) < OLDEST_MACOS {
            return screenshots(format!("Live video needs macOS {OLDEST_MACOS} or later, and this is {}.", self.macos));
        }
        if self.xcode_major() < OLDEST_XCODE {
            return screenshots(format!("Live video needs Xcode {OLDEST_XCODE} or later, and this is {xcode}."));
        }
        match &self.companion {
            None => screenshots("Live video needs `idb_companion`, which isn't set up.".into()),
            Some(path) if !path.is_file() => {
                screenshots(format!("Live video needs `idb_companion`, and there is none at {}.", path.display()))
            }
            Some(_) => (SupportLevel::Live, None),
        }
    }
}

fn major(version: &str) -> u32 {
    simctl::numbers(version).first().copied().unwrap_or(0)
}

fn companion_path() -> Option<PathBuf> {
    if let Some(named) = std::env::var_os(COMPANION_ENV).filter(|p| !p.is_empty()) {
        return Some(named.into());
    }
    shelbi_state::load_user_config().ok()?.simulators.idb_companion
}

#[async_trait]
impl Backend for Ios {
    fn platform(&self) -> SimPlatform {
        SimPlatform::Ios
    }

    async fn support(&self) -> SimSupport {
        Facts::gather().await.support()
    }

    async fn inventory(&self) -> Result<SimInventory> {
        let support = self.support().await;
        if support.level == SupportLevel::None {
            return Ok(SimInventory { support: vec![support], ..Default::default() });
        }
        let list = simctl::list().await?;
        Ok(SimInventory { devices: list.devices(), models: list.models(), support: vec![support] })
    }

    async fn devices(&self) -> Result<Vec<SimDevice>> {
        Ok(simctl::list().await?.devices().into_iter().map(|d| d.device).collect())
    }

    async fn made(&self, name: &str, udid: &str) -> Result<Option<String>> {
        Ok(simctl::list().await?.made(name, udid))
    }

    async fn run_of(&self, udid: &str) -> Result<Option<String>> {
        simctl::run_of(udid).await
    }

    async fn boot(&self, udid: &str) -> Result<Boot> {
        simctl::boot(udid).await
    }

    async fn wait_booted(&self, udid: &str) -> Result<()> {
        simctl::wait_booted(udid).await
    }

    async fn make(&self, like: &SimDevice, name: &str) -> Result<String> {
        simctl::create(name, &like.model, &like.runtime).await
    }

    async fn shutdown(&self, udid: &str) -> Result<()> {
        simctl::shutdown(udid).await
    }

    async fn delete(&self, udid: &str) -> Result<()> {
        simctl::delete(udid).await
    }

    async fn connect(&self, udid: &str, dir: &Path) -> Result<Arc<dyn Link>> {
        let facts = Facts::gather().await;
        let support = facts.support();
        let shots = |why| Arc::new(Screenshots { udid: udid.to_string(), why }) as Arc<dyn Link>;
        let companion = match (support.level, &facts.companion) {
            (SupportLevel::Live, Some(companion)) => companion,
            (SupportLevel::None, _) => bail!(support.why.unwrap_or_default()),
            _ => return Ok(shots(support.why.unwrap_or_default())),
        };
        let mut started = Companion::start(companion, udid, dir).await;
        if let Err(e) = &started {
            // Once more, or one slow moment would cost the simulator its video
            // for as long as it runs.
            crate::log!("no live video, trying again: {e:#}");
            started = Companion::start(companion, udid, dir).await;
        }
        match started {
            Ok((companion, idb, described)) => {
                let held = idb.orientation().await.unwrap_or_default();
                let turns_itself = facts.xcode_major() >= TURNS_ITSELF;
                Ok(Arc::new(Live { udid: udid.to_string(), companion, idb, turns_itself, described, held: Mutex::new(held) }))
            }
            // The device itself is fine, and can still be looked at.
            Err(e) => {
                crate::log!("no live video: {e:#}");
                Ok(shots(format!("Live video didn't start: {e:#}. Only screenshots are shown, with no touch.")))
            }
        }
    }

    async fn clear_leftovers(&self, dir: &Path) {
        companion::clear_leftovers(dir).await;
    }

    async fn install(&self, udid: &str, app: &Path) -> Result<Option<String>> {
        simctl::install(udid, app).await
    }

    async fn launch(&self, udid: &str, bundle: &str, args: &[String]) -> Result<Option<u32>> {
        simctl::launch(udid, bundle, args).await
    }

    async fn logs(&self, udid: &str, ask: &LogAsk) -> Result<tokio::process::Command> {
        let program = match &ask.app {
            Some(bundle) => Some(simctl::app_program(udid, bundle).await?),
            None => None,
        };
        Ok(simctl::log_command(udid, ask, program.as_deref()))
    }
}

// ---------------------------------------------------------------------------
// Live, through idb_companion

struct Live {
    udid: String,
    companion: Companion,
    idb: Idb,
    turns_itself: bool,
    described: idb::Described,
    /// How the device is held, as Shelbi last held it.
    held: Mutex<SimOrientation>,
}

#[async_trait]
impl Link for Live {
    fn view(&self) -> SimView {
        SimView { video: true, input: true, why: None }
    }

    async fn screen(&self) -> Result<SimScreen> {
        if self.turns_itself {
            let now = self.idb.describe().await?;
            return Ok(SimScreen { width: now.now.0, height: now.now.1, scale: now.scale, turn: 0 });
        }
        let (width, height) = self.described.upright;
        let held = *self.held.lock().unwrap();
        Ok(turn::shown(width, height, self.described.scale, turn::of(held)))
    }

    async fn watch(&self, scale: f64) -> Result<Box<dyn Pictures>> {
        Ok(Box::new(self.idb.video(scale).await?))
    }

    async fn open_input(&self) -> Result<Box<dyn InputStream>> {
        Ok(Box::new(self.idb.open_input()))
    }

    async fn rotate(&self, to: SimOrientation) -> Result<()> {
        self.idb.rotate(to).await?;
        *self.held.lock().unwrap() = to;
        Ok(())
    }

    async fn screenshot(&self) -> Result<Vec<u8>> {
        self.idb.screenshot().await
    }

    async fn set_ui(&self, ui: Ui) -> Result<()> {
        simctl::ui(&self.udid, ui).await
    }

    async fn ended(&self) -> String {
        self.companion.ended().await
    }

    async fn close(&self) {
        self.companion.close().await;
    }
}

// ---------------------------------------------------------------------------
// Screenshots, through simctl

struct Screenshots {
    udid: String,
    why: String,
}

#[async_trait]
impl Link for Screenshots {
    fn view(&self) -> SimView {
        SimView { video: false, input: false, why: Some(self.why.clone()) }
    }

    /// In pixels, a picture being all there is to go by.
    async fn screen(&self) -> Result<SimScreen> {
        let (width, height) = png_size(&self.screenshot().await?).ok_or_else(|| anyhow!("not a PNG"))?;
        Ok(SimScreen { width: width.into(), height: height.into(), scale: 1.0, turn: 0 })
    }

    async fn watch(&self, _scale: f64) -> Result<Box<dyn Pictures>> {
        Ok(Box::new(Shots { udid: self.udid.clone(), last: Vec::new() }))
    }

    async fn open_input(&self) -> Result<Box<dyn InputStream>> {
        Err(anyhow!("{}", self.why))
    }

    async fn rotate(&self, _to: SimOrientation) -> Result<()> {
        Err(anyhow!("{}", self.why))
    }

    async fn screenshot(&self) -> Result<Vec<u8>> {
        simctl::screenshot(&self.udid).await
    }

    async fn set_ui(&self, ui: Ui) -> Result<()> {
        simctl::ui(&self.udid, ui).await
    }

    /// Nothing is open that could end. The host notices the device going.
    async fn ended(&self) -> String {
        std::future::pending().await
    }

    async fn close(&self) {}
}

struct Shots {
    udid: String,
    last: Vec<u8>,
}

#[async_trait]
impl Pictures for Shots {
    async fn next(&mut self) -> Option<Result<Picture>> {
        loop {
            if !self.last.is_empty() {
                tokio::time::sleep(SCREENSHOT_EVERY).await;
            }
            match simctl::screenshot(&self.udid).await {
                Ok(png) if png == self.last => {}
                Ok(png) => {
                    self.last.clone_from(&png);
                    return Some(Ok(Picture { codec: Codec::Png, keyframe: true, millis: 0, bytes: png }));
                }
                Err(e) => return Some(Err(e)),
            }
        }
    }

    async fn stop(self: Box<Self>) {}
}

/// Width and height out of a PNG's header.
fn png_size(png: &[u8]) -> Option<(u32, u32)> {
    let number = |at: usize| png.get(at..at + 4).map(|b| u32::from_be_bytes(b.try_into().expect("four bytes")));
    png.starts_with(b"\x89PNG\r\n\x1a\n").then_some(())?;
    Some((number(16)?, number(20)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn facts(xcode: Option<&str>, macos: &str, apple_silicon: bool, companion: Option<&str>) -> Facts {
        Facts { xcode: xcode.map(Into::into), macos: macos.into(), apple_silicon, companion: companion.map(Into::into) }
    }

    #[test]
    fn whatever_idb_cant_do_gets_screenshots_and_says_why() {
        let here = file!();
        let here = Path::new(env!("CARGO_MANIFEST_DIR")).join(here).to_string_lossy().into_owned();
        assert_eq!(facts(Some("27.2"), "26.6.2", true, Some(&here)).judge(), (SupportLevel::Live, None));
        assert_eq!(facts(Some("26.0"), "15.0", true, Some(&here)).judge().0, SupportLevel::Live);
        for (facts, says) in [
            (facts(Some("27.2"), "26.6", false, Some(&here)), "Apple Silicon"),
            (facts(Some("27.2"), "14.7", true, Some(&here)), "macOS 15 or later, and this is 14.7"),
            (facts(Some("16.4"), "26.6", true, Some(&here)), "Xcode 26 or later, and this is 16.4"),
            (facts(Some("27.2"), "26.6", true, None), "isn't set up"),
            (facts(Some("27.2"), "26.6", true, Some("/no/such")), "none at /no/such"),
        ] {
            let (level, why) = facts.judge();
            let why = why.unwrap();
            assert_eq!(level, SupportLevel::Screenshots, "{why}");
            assert!(why.contains(says) && why.contains("Only screenshots"), "{why}");
        }
        assert_eq!(facts(None, "26.6", true, Some(&here)).judge().0, SupportLevel::None);
    }

    #[test]
    fn setup_offers_the_companion_only_where_it_is_all_that_is_missing() {
        let here = Path::new(env!("CARGO_MANIFEST_DIR")).join(file!()).to_string_lossy().into_owned();
        let wants = |f: Facts| f.support().wants_companion;
        assert!(wants(facts(Some("27.2"), "26.6", true, None)));
        assert!(wants(facts(Some("26.2"), "15.0", true, Some("/no/such"))));
        assert!(!wants(facts(Some("27.2"), "26.6", true, Some(&here))), "it is there");
        assert!(!wants(facts(Some("27.2"), "26.6", false, None)), "an Intel Mac can't run it");
        assert!(!wants(facts(Some("27.2"), "14.7", true, None)), "nor an older macOS");
        assert!(!wants(facts(Some("16.4"), "26.6", true, None)), "nor an older Xcode");
        assert!(!wants(facts(None, "26.6", true, None)), "nor no Xcode");
    }

    #[test]
    fn a_pngs_size_is_in_its_header() {
        let mut png = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
        png.extend(1206u32.to_be_bytes());
        png.extend(2622u32.to_be_bytes());
        assert_eq!(png_size(&png), Some((1206, 2622)));
        assert_eq!(png_size(b"GIF89a"), None);
        assert_eq!(png_size(&png[..20]), None);
    }
}
