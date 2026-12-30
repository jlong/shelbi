//! Pretend devices, kept in a folder: what the tests of everything above a
//! backend run on, with real processes and real sockets.
//!
//! The folder ([`DIR_ENV`]) holds:
//!
//! - `devices.json`: the devices.
//! - `ops.log`: a line for everything done to one, `boot A`. Reading isn't
//!   listed, so a device that isn't in it was left alone.
//! - knobs a test sets by writing a file: `fail-<op>` (the op fails, saying what
//!   the file does), `slow-boot` (milliseconds), `unsupported` (why only
//!   screenshots work), `drop-link` (the connection is lost once), `flood`
//!   (pictures come as fast as they are taken), `slow-turn` (milliseconds the
//!   screen takes to turn), `sideways` (an app has turned the screen).
//! - `log`: what a device's log says, a line each.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context, Result};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use shelbi_proto::sim::{Codec, Picture, SimOrientation, SimScreen, SimView};
use shelbi_state::simulators::{ListedDevice, SimDevice, SimInventory, SimModel, SimPlatform, SimSupport, SupportLevel};

use super::{Backend, Boot, Event, InputStream, Link, LogAsk, Pictures};
use crate::turn;

pub const DIR_ENV: &str = "SHELBI_SIM_FAKE_DIR";

#[derive(Clone)]
pub struct Fake {
    dir: PathBuf,
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct FakeStore {
    pub devices: Vec<FakeDevice>,
    #[serde(default)]
    pub last: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct FakeDevice {
    #[serde(flatten)]
    pub device: SimDevice,
    /// The run it is in, when it is on.
    #[serde(default)]
    pub run: Option<u64>,
}

impl Fake {
    pub fn from_env() -> Result<Fake> {
        let dir = std::env::var_os(DIR_ENV).ok_or_else(|| anyhow!("{DIR_ENV} isn't set"))?;
        Ok(Fake::at(dir))
    }

    pub fn at(dir: impl Into<PathBuf>) -> Fake {
        Fake { dir: dir.into() }
    }

    /// Change the devices, as whoever uses the machine would.
    pub fn edit<R>(&self, f: impl FnOnce(&mut FakeStore) -> Result<R>) -> Result<R> {
        let path = self.dir.join("devices.json");
        let lock = std::fs::File::create(self.dir.join("devices.lock"))?;
        shelbi_core::platform::lock_file(&lock, shelbi_core::platform::LockKind::Exclusive)?;
        let mut store = match std::fs::read(&path) {
            Ok(text) => serde_json::from_slice(&text).context("devices.json")?,
            Err(_) => FakeStore::default(),
        };
        let out = f(&mut store)?;
        shelbi_state::atomic_write(&path, &serde_json::to_vec_pretty(&store)?)?;
        Ok(out)
    }

    pub fn all(&self) -> Result<Vec<FakeDevice>> {
        self.edit(|s| Ok(s.devices.clone()))
    }

    /// Start `udid` as someone who isn't Shelbi: not in `ops.log`.
    pub fn turn_on(&self, udid: &str) -> Result<()> {
        self.with(udid, |device, run| device.run = Some(run))
    }

    pub fn turn_off(&self, udid: &str) -> Result<()> {
        self.with(udid, |device, _| device.run = None)
    }

    fn with<R>(&self, udid: &str, f: impl FnOnce(&mut FakeDevice, u64) -> R) -> Result<R> {
        self.edit(|s| {
            s.last += 1;
            let run = s.last;
            let device = s.devices.iter_mut().find(|d| d.device.udid == udid);
            Ok(f(device.ok_or_else(|| anyhow!("no device {udid}"))?, run))
        })
    }

    pub fn log(&self, line: &str) {
        use std::io::Write;
        let file = std::fs::OpenOptions::new().create(true).append(true).open(self.dir.join("ops.log"));
        if let Ok(mut file) = file {
            let _ = file.write_all(format!("{line}\n").as_bytes());
        }
    }

    fn ops_done(&self) -> Vec<String> {
        let log = std::fs::read_to_string(self.dir.join("ops.log")).unwrap_or_default();
        log.lines().map(str::to_string).collect()
    }

    fn knob(&self, name: &str) -> Option<String> {
        std::fs::read_to_string(self.dir.join(name)).ok().map(|s| s.trim().to_string())
    }

    /// Do `op` to `udid`: in the log, unless a knob has it fail.
    fn op(&self, op: &str, udid: &str) -> Result<()> {
        if let Some(why) = self.knob(&format!("fail-{op}")) {
            self.log(&format!("{op} {udid} failed"));
            bail!("{why}");
        }
        self.log(&format!("{op} {udid}"));
        Ok(())
    }
}

#[async_trait]
impl Backend for Fake {
    fn platform(&self) -> SimPlatform {
        SimPlatform::Ios
    }

    async fn support(&self) -> SimSupport {
        let why = self.knob("unsupported");
        let level = if why.is_some() { SupportLevel::Screenshots } else { SupportLevel::Live };
        let wants_companion = why.is_some() && self.knob("wants_companion").is_some();
        SimSupport { platform: SimPlatform::Ios, level, why, tools: Some("Pretend 1.0".into()), wants_companion, wants_tools: false }
    }

    async fn inventory(&self) -> Result<SimInventory> {
        let listed = |d: FakeDevice| ListedDevice { platform: SimPlatform::Ios, in_use: d.run.is_some(), device: d.device, copy_only: false };
        let model = |name: &str| SimModel {
            platform: SimPlatform::Ios,
            name: name.into(),
            model: format!("model.{name}"),
            runtime: "runtime.27".into(),
            os: "iOS 27.2".into(),
        };
        Ok(SimInventory {
            devices: self.all()?.into_iter().map(listed).collect(),
            models: vec![model("iPhone 17"), model("iPad mini")],
            support: vec![self.support().await],
        })
    }

    async fn devices(&self) -> Result<Vec<SimDevice>> {
        Ok(self.all()?.into_iter().map(|d| d.device).collect())
    }

    async fn run_of(&self, udid: &str) -> Result<Option<String>> {
        let run = self.all()?.into_iter().find(|d| d.device.udid == udid).and_then(|d| d.run);
        Ok(run.map(|run| run.to_string()))
    }

    async fn boot(&self, udid: &str) -> Result<Boot> {
        if self.run_of(udid).await?.is_some() {
            return Ok(Boot::AlreadyOn);
        }
        self.op("boot", udid)?;
        self.turn_on(udid)?;
        Ok(Boot::Started)
    }

    async fn wait_booted(&self, _udid: &str) -> Result<()> {
        if let Some(millis) = self.knob("slow-boot") {
            tokio::time::sleep(Duration::from_millis(millis.parse()?)).await;
        }
        Ok(())
    }

    async fn make(&self, like: &SimDevice, name: &str) -> Result<String> {
        let udid = self.edit(|s| {
            s.last += 1;
            let udid = format!("MADE-{}", s.last);
            let device = SimDevice { udid: udid.clone(), name: name.into(), ..like.clone() };
            s.devices.push(FakeDevice { device, run: None });
            Ok(udid)
        })?;
        self.op("make", &udid)?;
        Ok(udid)
    }

    async fn shutdown(&self, udid: &str) -> Result<()> {
        if self.run_of(udid).await?.is_none() {
            return Ok(());
        }
        self.op("shutdown", udid)?;
        self.turn_off(udid)
    }

    async fn delete(&self, udid: &str) -> Result<()> {
        self.op("delete", udid)?;
        self.edit(|s| {
            s.devices.retain(|d| d.device.udid != udid);
            Ok(())
        })
    }

    async fn connect(&self, udid: &str, _dir: &Path) -> Result<Arc<dyn Link>> {
        self.op("connect", udid)?;
        let why = self.knob("unsupported");
        Ok(Arc::new(FakeLink { fake: self.clone(), udid: udid.into(), why, held: Mutex::default(), turned: Mutex::new(Instant::now()) }))
    }

    async fn clear_leftovers(&self, _dir: &Path) {}

    /// The app's id is the name of its folder, after `com.pretend.`.
    async fn install(&self, udid: &str, app: &Path) -> Result<Option<String>> {
        if !app.exists() {
            bail!("no app at {}", app.display());
        }
        self.op("install", &format!("{udid} {}", app.display()))?;
        let name = app.file_stem().unwrap_or_default().to_string_lossy();
        Ok(Some(format!("com.pretend.{name}")))
    }

    async fn launch(&self, udid: &str, bundle: &str, args: &[String]) -> Result<Option<u32>> {
        let installed = self.ops_done().iter().any(|op| {
            op.strip_prefix(&format!("install {udid} ")).and_then(|path| Path::new(path).file_stem())
                .is_some_and(|name| format!("com.pretend.{}", name.to_string_lossy()) == bundle)
        });
        if !installed {
            bail!("`{bundle}` isn't installed on this device");
        }
        self.op("launch", &[&[udid, bundle][..], &args.iter().map(String::as_str).collect::<Vec<_>>()].concat().join(" "))?;
        Ok(Some(4242))
    }

    /// `log`, or what is added to it from now on.
    async fn logs(&self, udid: &str, ask: &LogAsk) -> Result<tokio::process::Command> {
        self.op("logs", &format!("{udid}{}", if ask.follow { " following" } else { "" }))?;
        let log = self.dir.join("log");
        if !log.exists() {
            std::fs::write(&log, "")?;
        }
        let mut cmd = tokio::process::Command::new("tail");
        match ask.follow {
            true => cmd.args(["-n", "0", "-f"]),
            false => cmd.args(["-n", "+1"]),
        };
        cmd.arg(log).stdin(std::process::Stdio::null()).kill_on_drop(true);
        Ok(cmd)
    }
}

struct FakeLink {
    fake: Fake,
    udid: String,
    why: Option<String>,
    held: Mutex<SimOrientation>,
    turned: Mutex<Instant>,
}

#[async_trait]
impl Link for FakeLink {
    fn view(&self) -> SimView {
        let live = self.why.is_none();
        SimView { video: live, input: live, why: self.why.clone() }
    }

    /// Like Xcode 26: always upright, and turned by whoever shows it.
    async fn screen(&self) -> Result<SimScreen> {
        let slow = self.fake.knob("slow-turn").and_then(|millis| millis.parse().ok()).unwrap_or(0);
        if self.turned.lock().unwrap().elapsed() < Duration::from_millis(slow) {
            return Ok(turn::shown(400.0, 800.0, 3.0, 0));
        }
        if self.fake.knob("sideways").is_some() {
            return Ok(SimScreen { width: 800.0, height: 400.0, scale: 3.0, turn: 0 });
        }
        Ok(turn::shown(400.0, 800.0, 3.0, turn::of(*self.held.lock().unwrap())))
    }

    async fn watch(&self, scale: f64) -> Result<Box<dyn Pictures>> {
        self.fake.op("watch", &format!("{} at {scale}", self.udid))?;
        Ok(Box::new(FakePictures { fake: self.fake.clone(), udid: self.udid.clone(), sent: 0 }))
    }

    async fn open_input(&self) -> Result<Box<dyn InputStream>> {
        Ok(Box::new(FakeInput { fake: self.fake.clone(), sent: Vec::new(), texts: Vec::new() }))
    }

    async fn rotate(&self, to: SimOrientation) -> Result<()> {
        self.fake.op("rotate", &format!("{} {to:?}", self.udid))?;
        *self.held.lock().unwrap() = to;
        *self.turned.lock().unwrap() = Instant::now();
        Ok(())
    }

    async fn screenshot(&self) -> Result<Vec<u8>> {
        self.fake.op("screenshot", &self.udid)?;
        Ok(b"\x89PNG\r\n\x1a\npretend".to_vec())
    }

    async fn set_ui(&self, ui: super::Ui) -> Result<()> {
        self.fake.op("ui", &format!("{} {ui:?}", self.udid))
    }

    async fn ended(&self) -> String {
        while std::fs::remove_file(self.fake.dir.join("drop-link")).is_err() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        "the test dropped it".into()
    }

    async fn close(&self) {
        self.fake.log(&format!("close {}", self.udid));
    }
}

/// A keyframe, then a small picture 20 times a second, each ending with its
/// number.
struct FakePictures {
    fake: Fake,
    udid: String,
    sent: u32,
}

#[async_trait]
impl Pictures for FakePictures {
    async fn next(&mut self) -> Option<Result<Picture>> {
        let keyframe = self.sent == 0;
        let mut bytes = match keyframe {
            true => vec![0, 0, 0, 1, 0x67, 42, 0, 0, 0, 1, 0x65],
            false => vec![0, 0, 0, 1, 0x41],
        };
        if self.fake.knob("flood").is_some() {
            tokio::time::sleep(Duration::from_millis(1)).await;
            bytes.resize(20_000, 0xff);
        } else if !keyframe {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        self.sent += 1;
        bytes.extend(self.sent.to_be_bytes());
        Some(Ok(Picture { codec: Codec::H264, keyframe, millis: 0, bytes }))
    }

    async fn stop(self: Box<Self>) {
        self.fake.log(&format!("unwatch {}", self.udid));
    }
}

/// Logged as one line per gesture, once it is over.
struct FakeInput {
    fake: Fake,
    sent: Vec<String>,
    texts: Vec<String>,
}

#[async_trait]
impl InputStream for FakeInput {
    async fn send(&mut self, event: Event) -> Result<()> {
        if let Event::Text(text) = &event {
            self.texts.push(text.clone());
        }
        self.sent.push(match event {
            Event::Touch { phase, x, y } => format!("{phase:?}({x},{y})"),
            other => format!("{other:?}"),
        });
        Ok(())
    }

    /// Its keyboard has ASCII, and `ö` as the spike's did. Text with anything
    /// else is refused before any of it is typed, as idb does.
    async fn finish(self: Box<Self>) -> Result<()> {
        let typeable = |c: char| c.is_ascii() || c == 'ö';
        for text in &self.texts {
            if let Some(at) = text.chars().position(|c| !typeable(c)) {
                self.fake.log(&format!("input refused at {at}"));
                return Err(super::Untypeable { at }.into());
            }
        }
        self.fake.op("input", &self.sent.join(" "))
    }
}
