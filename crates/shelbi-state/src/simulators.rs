//! The simulators running on this machine: `<shelbi home>/simulators/`.
//!
//! `simulators.json` is the store: one [`Simulator`] per device Shelbi runs,
//! with who started it. It covers the machine, not a project, because devices
//! and memory are shared by every project here. Each simulator also has a
//! directory, `<id>/` ([`SimPaths`]), with its host's socket, lock and log.
//!
//! Three programs write it, each through [`update_simulators`]: whoever starts
//! one (`shelbi_orchestrator::simulators`, which also ends them with their
//! work), and the simulator's own `shelbi-sim` host, which says how the device
//! is doing and takes the entry out once the device is let go.
//!
//! **An entry is a claim on its device.** It is written, under the lock, before
//! anything is done to the device, and stays until the device is let go, so no
//! two owners get the same one. Two fields say what may be done to a device
//! afterwards, and nothing else does:
//!
//! - [`Simulator::made`]: Shelbi made this device, under exactly that name. Only
//!   such a device is ever deleted.
//! - [`Simulator::boot`]: Shelbi started the device, and this is what that run
//!   of it looks like. A device Shelbi didn't make is shut down only while it is
//!   still in that run.

use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use shelbi_core::platform::{self, LockKind};
use shelbi_core::{Error, Result};

use crate::awareness::{JobPlace, JobStarter};
use crate::{acquire_file_lock, atomic_write, ensure_dir, shelbi_home};

/// The store. Unknown fields a newer Shelbi wrote are dropped, but an entry is
/// never dropped for them.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SimulatorStore {
    /// The number of the last id given out. Ids aren't reused: a pane or an
    /// agent holding `s3` must not find another device under it later.
    #[serde(default)]
    pub last_id: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub simulators: Vec<Simulator>,
}

impl SimulatorStore {
    pub fn get(&self, id: &str) -> Option<&Simulator> {
        self.simulators.iter().find(|s| s.id == id)
    }

    pub fn get_mut(&mut self, id: &str) -> Option<&mut Simulator> {
        self.simulators.iter_mut().find(|s| s.id == id)
    }

    /// The simulators that hold a device, which is what a limit counts. One
    /// that failed has let its device go.
    pub fn holding(&self) -> impl Iterator<Item = &Simulator> {
        self.simulators.iter().filter(|s| s.holds_device())
    }

    /// Whether some simulator holds the device `udid`.
    pub fn claims(&self, udid: &str) -> bool {
        self.holding().any(|s| s.device.udid == udid)
    }
}

/// One simulator Shelbi runs.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Simulator {
    /// `s1`, `s2`, ...
    pub id: String,
    /// The project it was started in, and ends with.
    pub project: String,
    /// The machine it runs on, by its name in the project.
    pub machine: String,
    pub platform: SimPlatform,
    pub device: SimDevice,
    /// The name Shelbi gave the device, when it made one instead of using one
    /// that was there. Written before the device is made, so one whose making
    /// was cut short is still found, by this name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub made: Option<String>,
    /// The run of the device Shelbi started, as the tools identify it. `None`
    /// until Shelbi has started it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub boot: Option<String>,
    pub state: SimState,
    /// Set when it is to end. Its host lets the device go and removes the entry.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub stopping: bool,
    /// The worker that started it, as a job records it
    /// ([`crate::awareness::Job::started_by`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_by: Option<JobStarter>,
    /// Where one no worker started was started from: the orchestrator, or a
    /// split pane ([`crate::awareness::Job::started_in`]). Neither is someone's
    /// own terminal.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_in: Option<JobPlace>,
    /// Set once its worker's issue was seen in review. Leaving review ends it,
    /// whether the issue was accepted or sent back.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub in_review: bool,
    pub started_at: DateTime<Utc>,
    /// When its host process was last launched, and how many times in a row it
    /// has had to be launched again.
    pub launched_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub relaunches: u32,
}

fn is_zero(n: &u32) -> bool {
    *n == 0
}

impl Simulator {
    /// Who started it: `alpha (developer, fix-login)`, `orchestrator`, `split
    /// pane`, or `a terminal` (someone's own shell).
    pub fn owner(&self) -> String {
        match (&self.started_by, &self.started_in) {
            (Some(by), _) => by.describe(),
            (None, Some(JobPlace::Orchestrator)) => "orchestrator".into(),
            (None, Some(JobPlace::Pane(_))) => "split pane".into(),
            (None, None) => "a terminal".into(),
        }
    }

    /// Whether it holds a device: everything but a failed one, whose device
    /// was let go when it failed.
    pub fn holds_device(&self) -> bool {
        !matches!(self.state, SimState::Failed { .. })
    }

    /// Its files.
    pub fn paths(&self) -> Result<SimPaths> {
        SimPaths::resolve(&self.id)
    }
}

/// How a simulator is doing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SimState {
    Starting,
    Running,
    Failed { reason: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SimPlatform {
    Ios,
    Android,
}

impl SimPlatform {
    pub fn label(self) -> &'static str {
        match self {
            SimPlatform::Ios => "iOS",
            SimPlatform::Android => "Android",
        }
    }

    /// The platform of a device by its system as shown ([`SimDevice::os`]):
    /// `Android 17`, `iOS 27.2`.
    pub fn of(os: &str) -> SimPlatform {
        if os.starts_with(SimPlatform::Android.label()) { SimPlatform::Android } else { SimPlatform::Ios }
    }
}

/// A device: one the tools have, or (with no [`udid`](Self::udid)) one to make.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SimDevice {
    /// The tools' own id for it. Empty until a device to be made is made.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub udid: String,
    /// `iPhone 17`, or whatever its owner called it.
    pub name: String,
    /// The tools' id for the model, to make another like it.
    pub model: String,
    /// The tools' id for its system.
    pub runtime: String,
    /// Its system as shown: `iOS 27.2`.
    pub os: String,
}

/// A new name for a device Shelbi makes: `iPhone 17 (Shelbi s3 k3f9qa)`. The
/// random part keeps it from being taken for another Shelbi home's `s3`.
pub fn made_name(model: &str, id: &str) -> String {
    const LETTERS: &[u8] = b"abcdefghijkmnpqrstuvwxyz23456789";
    let mut random = [0u8; 6];
    let _ = platform::random_bytes(&mut random);
    let tag: String = random.iter().map(|b| char::from(LETTERS[usize::from(*b) % LETTERS.len()])).collect();
    format!("{model} (Shelbi {id} {tag})")
}

/// Whether `name` is one [`made_name`] gives. Only for leaving a device out of a
/// choice: what may be deleted is [`Simulator::made`]'s to say.
pub fn is_made_name(name: &str) -> bool {
    name.rsplit_once(" (Shelbi s").is_some_and(|(_, rest)| rest.ends_with(')'))
}

// ---------------------------------------------------------------------------
// What the tools have

/// What `shelbi-sim devices` prints: every device this machine has, the models
/// it could make, and what works here.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SimInventory {
    #[serde(default)]
    pub devices: Vec<ListedDevice>,
    #[serde(default)]
    pub models: Vec<SimModel>,
    #[serde(default)]
    pub support: Vec<SimSupport>,
}

/// A device the tools have.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListedDevice {
    pub platform: SimPlatform,
    #[serde(flatten)]
    pub device: SimDevice,
    /// Whether it is on, or on its way there or back: someone is using it.
    pub in_use: bool,
    /// It is never used itself: a start makes a copy of it. Android's own devices
    /// are so, because nothing says which program runs one.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub copy_only: bool,
}

/// A model a device can be made of, on the newest system that runs it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SimModel {
    pub platform: SimPlatform,
    /// `iPhone 17`.
    pub name: String,
    pub model: String,
    pub runtime: String,
    pub os: String,
}

/// What a platform's simulators can do on this machine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SimSupport {
    pub platform: SimPlatform,
    pub level: SupportLevel,
    /// What is missing, below [`SupportLevel::Live`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub why: Option<String>,
    /// The tools found: `Xcode 27.2`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tools: Option<String>,
    /// Only `idb_companion` is missing for live video: this machine and its
    /// Xcode are supported, so setup offers to install it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub wants_companion: bool,
    /// This machine is supported once its tools are installed or newer, so
    /// setup says how to get them.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub wants_tools: bool,
}

/// What setting simulators up found on this machine
/// (`shelbi_orchestrator::sim_setup::gather`), for the setup and Settings to
/// show.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SimSetupFacts {
    /// What iOS simulators can do here. `None` when the tools couldn't be
    /// asked ([`Self::problem`] says why).
    pub ios: Option<SimSupport>,
    /// The iOS versions there are simulators of, newest first: `iOS 27.2`.
    pub ios_systems: Vec<String>,
    /// What Android emulators can do here. `None` as for [`Self::ios`].
    pub android: Option<SimSupport>,
    /// The Android versions there are system images of, newest first:
    /// `Android 17`.
    pub android_systems: Vec<String>,
    /// This machine's memory, in bytes.
    pub memory: Option<u64>,
    /// How many may run at once, once chosen.
    pub limit: Option<u32>,
    /// The `idb_companion` simulators use, when one is set and there.
    pub companion: Option<PathBuf>,
    /// That companion is the one Shelbi installed, which it may remove.
    pub companion_is_shelbis: bool,
    /// Why the simulator tools couldn't be asked.
    pub problem: Option<String>,
    /// Where Shelbi would install `idb_companion`.
    pub companion_install_dir: Option<PathBuf>,
}

/// The `idb_companion` Shelbi installs, and its download's size in MB, as said
/// before it is downloaded. Its address and checksum are
/// `shelbi_orchestrator::sim_setup::COMPANION`'s.
pub const COMPANION_VERSION: &str = "1.8.0";
pub const COMPANION_DOWNLOAD_MB: u32 = 32;

/// The choices for how many simulators may run at once.
pub const LIMITS: [u32; 4] = [1, 2, 3, 4];

/// At most this much memory, one at a time is suggested. One iOS simulator
/// used 2.9 to 5.1 GB in the spike, an Android one about 4 GB.
const ONE_AT_MOST: u64 = 16 * 1024 * 1024 * 1024;

/// How many to suggest for a machine with `memory` bytes: 1 at 16 GB or less,
/// 2 above. The user still chooses.
pub fn suggested_limit(memory: Option<u64>) -> u32 {
    match memory {
        Some(bytes) if bytes <= ONE_AT_MOST => 1,
        _ => 2,
    }
}

/// `16 GB`, for `bytes` of memory.
pub fn gigabytes(bytes: u64) -> String {
    format!("{} GB", (bytes as f64 / (1024.0 * 1024.0 * 1024.0)).round() as u64)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SupportLevel {
    /// None can run.
    None,
    /// They run, and show as screenshots, with no touch.
    Screenshots,
    /// Live video, touch and typing.
    Live,
}

// ---------------------------------------------------------------------------
// Files

/// The directory of one simulator, `<shelbi home>/simulators/<id>/`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SimPaths {
    pub dir: PathBuf,
}

impl SimPaths {
    pub fn resolve(id: &str) -> Result<Self> {
        if !is_sim_id(id) {
            return Err(Error::Other(format!("`{id}` isn't a simulator id (they look like `s3`)")));
        }
        Ok(SimPaths { dir: simulators_dir()?.join(id) })
    }

    /// The socket clients connect to (`shelbi_proto::sim`).
    pub fn sock(&self) -> PathBuf {
        self.dir.join("sock")
    }

    /// Held by the host for as long as it runs.
    pub fn lock(&self) -> PathBuf {
        self.dir.join("lock")
    }

    /// What the host and its tools print.
    pub fn log(&self) -> PathBuf {
        self.dir.join("host.log")
    }

    /// Whether a host has this simulator now.
    pub fn host_alive(&self) -> bool {
        lock_is_held(&self.lock())
    }
}

/// Whether some process holds the lock at `path`. Asked with a shared lock, so
/// two who ask at once don't take each other for the holder.
fn lock_is_held(path: &Path) -> bool {
    let Ok(file) = std::fs::OpenOptions::new().read(true).write(true).open(path) else {
        return false;
    };
    match platform::try_lock_file(&file, LockKind::Shared) {
        Ok(true) => {
            let _ = platform::unlock_file(&file);
            false
        }
        _ => true,
    }
}

/// `s` and a number.
pub fn is_sim_id(id: &str) -> bool {
    id.strip_prefix('s').is_some_and(|n| !n.is_empty() && n.len() < 20 && n.bytes().all(|b| b.is_ascii_digit()))
}

pub fn simulators_dir() -> Result<PathBuf> {
    Ok(shelbi_home()?.join("simulators"))
}

pub fn simulators_path() -> Result<PathBuf> {
    Ok(simulators_dir()?.join("simulators.json"))
}

/// Read the store. No file is an empty store. Any other failure is an error: a
/// store that can't be read must not look like one with nothing running.
pub fn read_simulators() -> Result<SimulatorStore> {
    read_at(&simulators_path()?)
}

fn read_at(path: &Path) -> Result<SimulatorStore> {
    match std::fs::read(path) {
        Ok(text) => serde_json::from_slice(&text).map_err(|e| Error::Other(format!("{}: {e}", path.display()))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(SimulatorStore::default()),
        Err(e) => Err(Error::Io(e)),
    }
}

/// Locked read-modify-write on the store, written only when `f` changed it. An
/// `Err` from `f` writes nothing. `f` must not call back in here: the lock isn't
/// reentrant.
pub fn update_simulators<R>(f: impl FnOnce(&mut SimulatorStore) -> Result<R>) -> Result<R> {
    let path = simulators_path()?;
    ensure_dir(&simulators_dir()?)?;
    let _lock = acquire_file_lock(&crate::sibling_lock_path(&path))?;
    let mut store = read_at(&path)?;
    let before = store.clone();
    let out = f(&mut store)?;
    if store != before {
        let body = serde_json::to_vec_pretty(&store).map_err(|e| Error::Other(format!("simulators.json: {e}")))?;
        atomic_write(&path, &body)?;
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// Other machines' simulators, as the hub last heard of them

/// The simulators a project runs on its other machines, as the hub's tick last
/// heard from each machine's relay: what their pills show. The machine that
/// runs them keeps the store; this is only what was heard, by machine name.
/// One file per project, written only by the hub's tick for it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct FarSimulators {
    #[serde(default)]
    pub machines: std::collections::BTreeMap<String, FarMachineSims>,
}

/// One machine's, when they were heard.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FarMachineSims {
    pub heard_at: DateTime<Utc>,
    #[serde(default)]
    pub simulators: Vec<Simulator>,
}

impl FarSimulators {
    /// Every simulator heard of, with the machine it is on.
    pub fn all(&self) -> impl Iterator<Item = (&str, &Simulator)> {
        self.machines.iter().flat_map(|(machine, m)| m.simulators.iter().map(move |s| (machine.as_str(), s)))
    }

    /// Simulator `id` on `machine`.
    pub fn get(&self, machine: &str, id: &str) -> Option<&Simulator> {
        self.machines.get(machine)?.simulators.iter().find(|s| s.id == id)
    }
}

/// Where `project`'s [`FarSimulators`] are kept.
pub fn far_simulators_path(project: &str) -> Result<PathBuf> {
    let name: String =
        project.chars().map(|c| if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') { c } else { '_' }).collect();
    Ok(simulators_dir()?.join("far").join(format!("{name}.json")))
}

/// What the hub last heard of `project`'s simulators on its other machines.
/// Nothing heard is none.
pub fn read_far_simulators(project: &str) -> Result<FarSimulators> {
    let path = far_simulators_path(project)?;
    match std::fs::read(&path) {
        Ok(text) => serde_json::from_slice(&text).map_err(|e| Error::Other(format!("{}: {e}", path.display()))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(FarSimulators::default()),
        Err(e) => Err(Error::Io(e)),
    }
}

/// Every simulator the hub heard of on any project's other machines, by
/// machine name: Simulators…' rows past this machine's.
pub fn all_far_simulators() -> Vec<(String, Simulator)> {
    let Ok(dir) = simulators_dir().map(|d| d.join("far")) else {
        return Vec::new();
    };
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut all = Vec::new();
    for entry in entries.flatten() {
        let Ok(text) = std::fs::read(entry.path()) else { continue };
        let Ok(far) = serde_json::from_slice::<FarSimulators>(&text) else { continue };
        all.extend(far.all().map(|(machine, s)| (machine.to_string(), s.clone())));
    }
    all
}

/// Write down what `machine` said about `project`'s simulators there, or with
/// `None` forget it (the project no longer has that machine). Written only
/// when it changed, so a client reading it each tick reads the same file.
pub fn write_far_machine(project: &str, machine: &str, simulators: Option<Vec<Simulator>>) -> Result<()> {
    let path = far_simulators_path(project)?;
    let mut far = read_far_simulators(project).unwrap_or_default();
    let before = far.clone();
    match simulators {
        Some(simulators) => {
            let same = far.machines.get(machine).is_some_and(|m| m.simulators == simulators);
            if !same {
                far.machines.insert(machine.to_string(), FarMachineSims { heard_at: Utc::now(), simulators });
            }
        }
        None => {
            far.machines.remove(machine);
        }
    }
    if far == before {
        return Ok(());
    }
    if let Some(dir) = path.parent() {
        ensure_dir(dir)?;
    }
    let body = serde_json::to_vec_pretty(&far).map_err(|e| Error::Other(format!("{}: {e}", path.display())))?;
    atomic_write(&path, &body)
}

/// Change simulator `id`, and return it as it is afterwards. `None` when the
/// store has none by that id.
pub fn update_simulator(id: &str, f: impl FnOnce(&mut Simulator)) -> Result<Option<Simulator>> {
    update_simulators(|store| {
        Ok(store.get_mut(id).map(|sim| {
            f(sim);
            sim.clone()
        }))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_lock::LOCK;

    struct Home(PathBuf, #[allow(dead_code)] std::sync::MutexGuard<'static, ()>);

    impl Home {
        fn new(tag: &str) -> Home {
            let guard = LOCK.lock().unwrap_or_else(|p| p.into_inner());
            let dir = std::env::temp_dir().join(format!("shb-sims-{tag}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            std::env::set_var("SHELBI_HOME", &dir);
            Home(dir, guard)
        }
    }

    impl Drop for Home {
        fn drop(&mut self) {
            std::env::remove_var("SHELBI_HOME");
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn sim(id: &str, udid: &str) -> Simulator {
        Simulator {
            id: id.into(),
            project: "demo".into(),
            machine: "local".into(),
            platform: SimPlatform::Ios,
            device: SimDevice { udid: udid.into(), name: "iPhone 17".into(), ..Default::default() },
            made: None,
            boot: None,
            state: SimState::Starting,
            stopping: false,
            started_by: None,
            started_in: None,
            in_review: false,
            started_at: Utc::now(),
            launched_at: Utc::now(),
            relaunches: 0,
        }
    }

    #[test]
    fn a_failed_simulator_holds_no_device_but_is_still_listed() {
        let _home = Home::new("holds");
        update_simulators(|s| {
            s.simulators = vec![sim("s1", "A"), sim("s2", "B")];
            Ok(())
        })
        .unwrap();
        let failed = SimState::Failed { reason: "no".into() };
        let after = update_simulator("s2", |s| s.state = failed.clone()).unwrap().unwrap();
        assert_eq!(after.state, failed);
        let store = read_simulators().unwrap();
        assert!(store.claims("A") && !store.claims("B"));
        assert_eq!((store.holding().count(), store.simulators.len()), (1, 2));
        assert!(update_simulator("s9", |_| panic!("there is none")).unwrap().is_none());
    }

    #[test]
    fn a_store_that_cant_be_read_is_an_error_and_is_left_as_it_is() {
        let home = Home::new("broken");
        assert_eq!(read_simulators().unwrap(), SimulatorStore::default(), "no file: nothing runs");
        std::fs::create_dir_all(home.0.join("simulators")).unwrap();
        std::fs::write(simulators_path().unwrap(), "{ half").unwrap();
        assert!(read_simulators().is_err());
        assert!(update_simulators(|_| Ok(())).is_err());
        assert_eq!(std::fs::read_to_string(simulators_path().unwrap()).unwrap(), "{ half");
    }

    #[test]
    fn an_id_is_an_s_and_a_number() {
        for good in ["s1", "s42"] {
            assert!(is_sim_id(good), "{good}");
        }
        for bad in ["", "s", "1", "s1/..", "..", "S1", "s-1", "s1 "] {
            assert!(!is_sim_id(bad), "{bad}");
        }
        let _home = Home::new("ids");
        assert!(SimPaths::resolve("../x").is_err());
    }

    #[test]
    fn a_host_is_alive_while_it_holds_its_lock() {
        let _home = Home::new("alive");
        let paths = SimPaths::resolve("s1").unwrap();
        assert!(!paths.host_alive(), "never started");
        ensure_dir(&paths.dir).unwrap();
        let file = std::fs::File::create(paths.lock()).unwrap();
        assert!(!paths.host_alive(), "a lock file nobody holds");
        assert!(platform::try_lock_file(&file, LockKind::Exclusive).unwrap());
        assert!(paths.host_alive());
        drop(file);
        assert!(!paths.host_alive());
    }

    #[test]
    fn the_simulators_block_is_written_only_once_something_is_set() {
        let mut cfg = crate::UserConfig::default();
        assert!(!yaml_serde::to_string(&cfg).unwrap().contains("simulators"));
        cfg.simulators.limit = Some(2);
        let text = yaml_serde::to_string(&cfg).unwrap();
        assert!(text.contains("simulators:\n  limit: 2\n"), "{text}");
        assert_eq!(yaml_serde::from_str::<crate::UserConfig>(&text).unwrap(), cfg);
    }

    #[test]
    fn other_machines_simulators_are_kept_per_project_and_machine() {
        let _home = Home::new("far");
        let mut on_mac2 = sim("s1", "A");
        on_mac2.machine = "mac2".into();
        write_far_machine("demo", "mac2", Some(vec![on_mac2.clone()])).unwrap();
        let path = far_simulators_path("demo").unwrap();
        let written = std::fs::metadata(&path).unwrap().modified().unwrap();
        // The same again writes nothing: a client reading it each tick reads one file.
        std::thread::sleep(std::time::Duration::from_millis(20));
        write_far_machine("demo", "mac2", Some(vec![on_mac2.clone()])).unwrap();
        assert_eq!(std::fs::metadata(&path).unwrap().modified().unwrap(), written);
        let far = read_far_simulators("demo").unwrap();
        assert_eq!(far.get("mac2", "s1"), Some(&on_mac2));
        assert_eq!(far.all().map(|(m, s)| (m.to_string(), s.id.clone())).collect::<Vec<_>>(), [("mac2".to_string(), "s1".to_string())]);
        // Another project's are its own; Simulators… sees them all.
        write_far_machine("web/app", "devbox", Some(vec![sim("s4", "B")])).unwrap();
        assert!(far_simulators_path("web/app").unwrap().ends_with("far/web_app.json"));
        let mut all: Vec<_> = all_far_simulators().into_iter().map(|(m, s)| format!("{m}:{}", s.id)).collect();
        all.sort();
        assert_eq!(all, ["devbox:s4", "mac2:s1"]);
        // A machine the project no longer has is forgotten.
        write_far_machine("demo", "mac2", None).unwrap();
        assert!(read_far_simulators("demo").unwrap().machines.is_empty());
        // Nothing heard is none.
        assert_eq!(read_far_simulators("other").unwrap(), FarSimulators::default());
    }
}
