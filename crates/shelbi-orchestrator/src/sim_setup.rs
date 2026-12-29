//! Setting simulators up on this machine (`sim-setup`): what is here, how many
//! may run at once, and `idb_companion`.
//!
//! The setup ([`shelbi_app::sim_setup`] in the clients, `shelbi sim setup` in a
//! terminal) shows what [`gather`] found and asks one question: how many may run
//! at once. Its answer is `simulators: limit:` in `~/.shelbi/config.yaml`
//! ([`save_limit`]). Until there is one, no simulator starts
//! ([`crate::simulators::SimError::NeedsSetup`]), and an agent is told to ask the
//! user: the number is theirs to choose ([`asked_by_agent`]).
//!
//! **Nothing is downloaded unless someone asks for it.** [`install_companion`]
//! fetches the one pinned build of `idb_companion` ([`COMPANION`]), checks its
//! SHA-256 before unpacking anything, and puts it in Shelbi's own folder
//! ([`companion_home`]) with its `Resources` beside it. [`remove_companion`]
//! takes it away again, and only the copy Shelbi put there.
//!
//! Everything here blocks (the tools take seconds, a download longer): never
//! call it from a UI thread.

use std::path::{Path, PathBuf};

pub use shelbi_state::simulators::{gigabytes, suggested_limit, LIMITS};
use shelbi_state::simulators::{SimPlatform, SimSetupFacts};

use crate::simulators;

/// A build of `idb_companion` Shelbi may install: where it comes from and what
/// its archive's SHA-256 must be.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pin {
    pub version: &'static str,
    pub url: &'static str,
    pub sha256: &'static str,
    /// The download's size, and what it unpacks to, in MB, to say before.
    pub download_mb: u32,
    pub unpacked_mb: u32,
}

/// The `idb_companion` the spike proved on Xcode 26.2 and 27.2 (MIT, Apple
/// Silicon only). Its checksum is the one in `Research/simulator-panes-spike.md`.
pub const COMPANION: Pin = Pin {
    version: shelbi_state::simulators::COMPANION_VERSION,
    url: "https://github.com/facebook/idb/releases/download/v1.8.0/idb-companion.macos-arm64.tar.gz",
    sha256: "0c6712efea15926e163160bce2295c02a01dd26b2e488089536e2f18028c4c3a",
    download_mb: shelbi_state::simulators::COMPANION_DOWNLOAD_MB,
    // Without `idb-repl` and `sim-video`, which aren't kept.
    unpacked_mb: 65,
};

/// The files of the archive that aren't kept: the companion doesn't need them.
const NOT_KEPT: [&str; 2] = ["idb-repl", "sim-video"];

/// The folder Shelbi's own companions go in, `<shelbi home>/tools/`.
fn tools_dir() -> shelbi_core::Result<PathBuf> {
    Ok(shelbi_state::shelbi_home()?.join("tools"))
}

/// Where `pin` is installed: `<shelbi home>/tools/idb_companion-<version>/`.
pub fn companion_home(pin: &Pin) -> shelbi_core::Result<PathBuf> {
    Ok(tools_dir()?.join(format!("idb_companion-{}", pin.version)))
}

/// Whether `path` is a companion Shelbi installed (any version).
pub fn is_shelbis_companion(path: &Path) -> bool {
    let Ok(tools) = tools_dir() else { return false };
    let Ok(inside) = path.strip_prefix(&tools) else { return false };
    inside.components().next().is_some_and(|c| c.as_os_str().to_string_lossy().starts_with("idb_companion-"))
}

/// Whether this process is an agent's: an orchestrator, a worker or an agent
/// in a pane. An agent doesn't answer setup for the user.
pub fn asked_by_agent() -> bool {
    asked_by_agent_in(|key| std::env::var(key).ok())
}

fn asked_by_agent_in(env: impl Fn(&str) -> Option<String>) -> bool {
    let set = |key: &str| env(key).is_some_and(|v| !v.trim().is_empty());
    set("SHELBI_MANAGED_CONTEXT") || set(shelbi_state::WORKSPACE_ENV) || set("TASK_ID")
}

// ---------------------------------------------------------------------------
// What is here

/// Look at this machine: its simulator tools, Android's, its memory and the
/// settings so far.
pub fn gather() -> SimSetupFacts {
    let config = shelbi_state::load_user_config().ok();
    let limit = config.as_ref().and_then(|c| c.simulators.limit);
    let configured = std::env::var_os("SHELBI_IDB_COMPANION")
        .filter(|p| !p.is_empty())
        .map(PathBuf::from)
        .or_else(|| config.as_ref().and_then(|c| c.simulators.idb_companion.clone()));
    let companion = configured.filter(|p| p.is_file());
    let companion_is_shelbis = companion.as_deref().is_some_and(is_shelbis_companion);
    let mut facts = SimSetupFacts {
        limit,
        companion,
        companion_is_shelbis,
        memory: memory(),
        android: android_emulator(&|key| std::env::var_os(key).map(PathBuf::from)),
        companion_install_dir: companion_home(&COMPANION).ok(),
        ..SimSetupFacts::default()
    };
    match simulators::inventory() {
        Ok(inventory) => {
            facts.ios = inventory.support.iter().find(|s| s.platform == SimPlatform::Ios).cloned();
            facts.ios_systems = systems(&inventory);
        }
        Err(e) => facts.problem = Some(e.to_string()),
    }
    facts
}

/// The iOS versions there are devices or models of, newest first.
fn systems(inventory: &shelbi_state::simulators::SimInventory) -> Vec<String> {
    let devices = inventory.devices.iter().filter(|d| d.platform == SimPlatform::Ios).map(|d| &d.device.os);
    let models = inventory.models.iter().filter(|m| m.platform == SimPlatform::Ios).map(|m| &m.os);
    let mut systems: Vec<String> = Vec::new();
    for os in devices.chain(models) {
        if !os.is_empty() && !systems.contains(os) {
            systems.push(os.clone());
        }
    }
    let numbers = |os: &str| -> Vec<u32> { os.split(|c: char| !c.is_ascii_digit()).filter_map(|n| n.parse().ok()).collect() };
    systems.sort_by_key(|os| std::cmp::Reverse(numbers(os)));
    systems
}

/// This machine's memory, in bytes.
pub fn memory() -> Option<u64> {
    if cfg!(target_os = "macos") {
        let out = shelbi_core::platform::command("sysctl").args(["-n", "hw.memsize"]).output().ok()?;
        return String::from_utf8_lossy(&out.stdout).trim().parse().ok();
    }
    let meminfo = std::fs::read_to_string("/proc/meminfo").ok()?;
    let line = meminfo.lines().find(|l| l.starts_with("MemTotal:"))?;
    let kb: u64 = line.split_whitespace().nth(1)?.parse().ok()?;
    Some(kb * 1024)
}

/// The Android emulator, where Android Studio and the SDK put it.
fn android_emulator(env: &dyn Fn(&str) -> Option<PathBuf>) -> Option<PathBuf> {
    let name = format!("emulator{}", std::env::consts::EXE_SUFFIX);
    let mut sdks: Vec<PathBuf> = ["ANDROID_HOME", "ANDROID_SDK_ROOT"].iter().filter_map(|key| env(key)).collect();
    if let Some(home) = env("HOME") {
        sdks.push(if cfg!(target_os = "macos") { home.join("Library/Android/sdk") } else { home.join("Android/Sdk") });
    }
    sdks.into_iter().map(|sdk| sdk.join("emulator").join(&name)).find(|p| p.is_file())
}

// ---------------------------------------------------------------------------
// The answers

/// Write how many may run at once. The next start goes by it.
pub fn save_limit(limit: u32) -> shelbi_core::Result<()> {
    if !LIMITS.contains(&limit) {
        return Err(shelbi_core::Error::Other(format!("{limit} isn't one of the choices (1 to 4)")));
    }
    shelbi_state::update_user_config(|c| c.simulators.limit = Some(limit))?;
    Ok(())
}

/// How far an install is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstallStep {
    Downloading,
    Checking,
    Unpacking,
}

/// Download `pin`, check it, unpack it into [`companion_home`] and set it as
/// the companion simulators use. Returns the program's path. The archive is
/// checked before anything in it is unpacked, and a failure leaves nothing
/// behind but what was there before.
pub fn install_companion(pin: &Pin, progress: &mut dyn FnMut(InstallStep)) -> Result<PathBuf, String> {
    if !cfg!(target_os = "macos") {
        return Err("idb_companion runs only on a Mac".into());
    }
    let dest = companion_home(pin).map_err(|e| e.to_string())?;
    let parent = dest.parent().expect("a folder in tools/").to_path_buf();
    std::fs::create_dir_all(&parent).map_err(|e| format!("can't make {}: {e}", parent.display()))?;
    let staging = Staging::new(&parent, pin)?;
    let archive = staging.0.join("idb-companion.tar.gz");

    progress(InstallStep::Downloading);
    download(pin.url, &archive)?;

    progress(InstallStep::Checking);
    let got = sha256_file(&archive)?;
    if !got.eq_ignore_ascii_case(pin.sha256) {
        return Err(format!(
            "the download isn't the one expected (its SHA-256 is {got}, not {}), so nothing was installed",
            pin.sha256
        ));
    }

    progress(InstallStep::Unpacking);
    let unpacked = staging.0.join("idb_companion");
    std::fs::create_dir_all(&unpacked).map_err(|e| e.to_string())?;
    let out = shelbi_core::platform::command("tar")
        .arg("-xzf")
        .arg(&archive)
        .arg("-C")
        .arg(&unpacked)
        .output()
        .map_err(|e| format!("can't run tar: {e}"))?;
    if !out.status.success() {
        return Err(format!("can't unpack it: {}", String::from_utf8_lossy(&out.stderr).trim()));
    }
    for extra in NOT_KEPT {
        let _ = std::fs::remove_file(unpacked.join(extra));
    }
    let program = unpacked.join("idb_companion");
    if !program.is_file() || !unpacked.join("Resources").is_dir() {
        return Err("the download has no idb_companion with its Resources folder beside it".into());
    }
    // In place of an older copy of this version, which goes only once the new
    // one is ready to take its place.
    let old = staging.0.join("old");
    if dest.exists() {
        std::fs::rename(&dest, &old).map_err(|e| format!("can't replace {}: {e}", dest.display()))?;
    }
    if let Err(e) = std::fs::rename(&unpacked, &dest) {
        if old.exists() {
            let _ = std::fs::rename(&old, &dest);
        }
        return Err(format!("can't put it in {}: {e}", dest.display()));
    }
    drop(staging);
    let program = dest.join("idb_companion");
    shelbi_state::update_user_config(|c| c.simulators.idb_companion = Some(program.clone()))
        .map_err(|e| format!("installed in {}, but can't save the setting: {e}", dest.display()))?;
    Ok(program)
}

/// Remove the companion Shelbi installed, and the setting that names it. A
/// companion of the user's own is left where it is.
pub fn remove_companion() -> Result<(), String> {
    let config = shelbi_state::load_user_config().map_err(|e| e.to_string())?;
    let named = config.simulators.idb_companion.clone();
    if let Some(path) = &named {
        if !is_shelbis_companion(path) {
            return Err(format!("{} isn't one Shelbi installed, so it is left alone", path.display()));
        }
    }
    let tools = tools_dir().map_err(|e| e.to_string())?;
    if let Ok(entries) = std::fs::read_dir(&tools) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with("idb_companion-") || name.starts_with(".idb_companion-") {
                std::fs::remove_dir_all(entry.path()).map_err(|e| format!("can't remove {}: {e}", entry.path().display()))?;
            }
        }
    }
    if named.is_some() {
        shelbi_state::update_user_config(|c| c.simulators.idb_companion = None).map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// A folder for one install's download, removed with whatever is left in it.
struct Staging(PathBuf);

impl Staging {
    fn new(parent: &Path, pin: &Pin) -> Result<Staging, String> {
        let dir = parent.join(format!(".idb_companion-{}-{}", pin.version, std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).map_err(|e| format!("can't make {}: {e}", dir.display()))?;
        Ok(Staging(dir))
    }
}

impl Drop for Staging {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// `curl` `url` to `dest`: on every Mac, and it marks nothing as quarantined.
fn download(url: &str, dest: &Path) -> Result<(), String> {
    let out = shelbi_core::platform::command("curl")
        .args(["-fsSL", "--connect-timeout", "15", "--retry", "2", "-o"])
        .arg(dest)
        .arg(url)
        .output()
        .map_err(|e| format!("can't run curl: {e}"))?;
    if !out.status.success() {
        let said = String::from_utf8_lossy(&out.stderr);
        let said = said.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("it failed").trim().to_string();
        return Err(format!("can't download it: {said}"));
    }
    Ok(())
}

/// The SHA-256 of `path`, by `shasum` (macOS) or `sha256sum`.
fn sha256_file(path: &Path) -> Result<String, String> {
    for (program, args) in [("shasum", &["-a", "256"][..]), ("sha256sum", &[][..])] {
        let Ok(out) = shelbi_core::platform::command(program).args(args).arg(path).output() else {
            continue;
        };
        if out.status.success() {
            if let Some(hex) = String::from_utf8_lossy(&out.stdout).split_whitespace().next() {
                return Ok(hex.to_string());
            }
        }
    }
    Err("can't check the download: there is no `shasum` or `sha256sum`".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_lock::isolated_home;

    #[test]
    fn one_at_a_time_is_suggested_up_to_16_gb() {
        let gb = |n: u64| Some(n * 1024 * 1024 * 1024);
        assert_eq!(suggested_limit(gb(7)), 1);
        assert_eq!(suggested_limit(gb(16)), 1);
        assert_eq!(suggested_limit(gb(32)), 2);
        assert_eq!(suggested_limit(None), 2);
        assert_eq!(gigabytes(17_179_869_184), "16 GB");
    }

    #[test]
    fn an_agent_is_known_by_its_session() {
        let of = |vars: &[(&str, &str)]| {
            let vars: Vec<(String, String)> = vars.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
            asked_by_agent_in(move |key| vars.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone()))
        };
        assert!(!of(&[]));
        assert!(!of(&[("SHELBI_PANE", "k3"), ("SHELBI_PROJECT", "demo")]), "a person's shell in a pane");
        assert!(of(&[("SHELBI_MANAGED_CONTEXT", "1")]));
        assert!(of(&[(shelbi_state::WORKSPACE_ENV, "alpha")]));
        assert!(of(&[("TASK_ID", "t-1")]));
        assert!(!of(&[("TASK_ID", " ")]));
    }

    #[test]
    fn android_is_found_where_the_sdk_puts_it() {
        let dir = tempfile::tempdir().unwrap();
        let sdk = dir.path().join("sdk");
        let emulator = sdk.join("emulator").join(format!("emulator{}", std::env::consts::EXE_SUFFIX));
        let env = |sdk: Option<PathBuf>| move |key: &str| (key == "ANDROID_HOME").then(|| sdk.clone()).flatten();
        assert_eq!(android_emulator(&env(Some(sdk.clone()))), None);
        std::fs::create_dir_all(emulator.parent().unwrap()).unwrap();
        std::fs::write(&emulator, "").unwrap();
        assert_eq!(android_emulator(&env(Some(sdk))), Some(emulator));
        assert_eq!(android_emulator(&env(None)), None);
    }

    #[test]
    fn the_systems_are_listed_once_newest_first() {
        use shelbi_state::simulators::{ListedDevice, SimDevice, SimInventory, SimModel};
        let device = |os: &str| ListedDevice {
            platform: SimPlatform::Ios,
            device: SimDevice { os: os.into(), ..Default::default() },
            in_use: false,
        };
        let model = |os: &str| SimModel {
            platform: SimPlatform::Ios,
            name: "iPhone 17".into(),
            model: String::new(),
            runtime: String::new(),
            os: os.into(),
        };
        let inventory = SimInventory {
            devices: vec![device("iOS 26.3"), device("iOS 27.2"), device("iOS 26.3")],
            models: vec![model("iOS 27.2"), model("iOS 26.10")],
            support: vec![],
        };
        assert_eq!(systems(&inventory), ["iOS 27.2", "iOS 26.10", "iOS 26.3"]);
    }

    #[test]
    fn a_limit_is_one_of_the_choices() {
        let _home = isolated_home();
        save_limit(3).unwrap();
        assert_eq!(shelbi_state::load_user_config().unwrap().simulators.limit, Some(3));
        assert!(save_limit(0).is_err() && save_limit(9).is_err());
        assert_eq!(shelbi_state::load_user_config().unwrap().simulators.limit, Some(3));
    }

    /// A pretend release: an archive with a companion and its `Resources`, and
    /// the pin that names it. Only the macOS tests install one.
    #[cfg(target_os = "macos")]
    fn release(dir: &Path, sha256: Option<&'static str>) -> Pin {
        let content = dir.join("content");
        std::fs::create_dir_all(content.join("Resources")).unwrap();
        std::fs::write(content.join("idb_companion"), "#!/bin/sh\n").unwrap();
        std::fs::write(content.join("idb-repl"), "").unwrap();
        std::fs::write(content.join("Resources/libShimulator-iOS.dylib"), "").unwrap();
        let archive = dir.join("idb.tar.gz");
        let made = std::process::Command::new("tar")
            .arg("-czf")
            .arg(&archive)
            .arg("-C")
            .arg(&content)
            .arg(".")
            .status()
            .unwrap();
        assert!(made.success());
        let sha = sha256.unwrap_or_else(|| Box::leak(sha256_file(&archive).unwrap().into_boxed_str()));
        let url = Box::leak(format!("file://{}", archive.display()).into_boxed_str());
        Pin { version: "9.9.9", url, sha256: sha, download_mb: 1, unpacked_mb: 1 }
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn the_companion_is_installed_checked_and_removed() {
        let _home = isolated_home();
        let dir = tempfile::tempdir().unwrap();
        let pin = release(dir.path(), None);
        let mut steps = Vec::new();
        let program = install_companion(&pin, &mut |s| steps.push(s)).unwrap();
        assert_eq!(steps, [InstallStep::Downloading, InstallStep::Checking, InstallStep::Unpacking]);
        let home = companion_home(&pin).unwrap();
        assert_eq!(program, home.join("idb_companion"));
        assert!(home.join("Resources").is_dir(), "its Resources stay beside it");
        assert!(!home.join("idb-repl").exists());
        assert!(is_shelbis_companion(&program));
        let config = shelbi_state::load_user_config().unwrap();
        assert_eq!(config.simulators.idb_companion, Some(program.clone()));
        let leftovers: Vec<_> = std::fs::read_dir(home.parent().unwrap()).unwrap().flatten().map(|e| e.file_name()).collect();
        assert_eq!(leftovers.len(), 1, "no download is left behind: {leftovers:?}");

        // Again, over the one there.
        install_companion(&pin, &mut |_| {}).unwrap();
        assert!(program.is_file());

        remove_companion().unwrap();
        assert!(!home.exists());
        assert_eq!(shelbi_state::load_user_config().unwrap().simulators.idb_companion, None);
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn a_download_that_isnt_the_pinned_one_is_never_unpacked() {
        let _home = isolated_home();
        let dir = tempfile::tempdir().unwrap();
        let pin = release(dir.path(), Some("00000000000000000000000000000000000000000000000000000000000000ff"));
        let e = install_companion(&pin, &mut |_| {}).unwrap_err();
        assert!(e.contains("isn't the one expected"), "{e}");
        let tools = companion_home(&pin).unwrap().parent().unwrap().to_path_buf();
        assert_eq!(std::fs::read_dir(&tools).unwrap().count(), 0, "nothing was left");
        assert_eq!(shelbi_state::load_user_config().unwrap().simulators.idb_companion, None);
    }

    #[test]
    fn a_companion_of_the_users_own_is_never_removed() {
        let _home = isolated_home();
        let dir = tempfile::tempdir().unwrap();
        let own = dir.path().join("idb_companion");
        std::fs::write(&own, "").unwrap();
        shelbi_state::update_user_config(|c| c.simulators.idb_companion = Some(own.clone())).unwrap();
        assert!(!is_shelbis_companion(&own));
        assert!(remove_companion().is_err());
        assert!(own.is_file());
        assert_eq!(shelbi_state::load_user_config().unwrap().simulators.idb_companion, Some(own));
    }
}
