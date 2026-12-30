//! The devices, as files.
//!
//! An Android device is a small `<name>.ini` naming a folder, `<name>.avd`, with
//! its `config.ini` and its disks. Shelbi makes its own in a folder of its own,
//! `<shelbi home>/simulators/android/`, and that folder is all that is ever
//! started, stopped or deleted here ([`Own`]).
//!
//! The user's devices, in `~/.android/avd`, are only read, to be listed
//! ([`users`]). A start asked for by one's name makes a copy: the same screen and
//! system, and none of what is on it. Android writes to a device it runs, and has
//! no way to say which of two programs runs one.

use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use shelbi_state::simulators::{ListedDevice, SimDevice, SimPlatform, SimulatorStore};

use super::sdk::{names, properties, value, Image, Sdk, Shape};

/// What one device took in the spike, and some room to start in.
const DISK: u64 = 4 << 30;
const MEMORY_MB: u32 = 4096;

/// Shelbi's own folder, with its devices and all the tools write.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Own {
    pub root: PathBuf,
}

impl Own {
    pub fn resolve() -> Result<Own> {
        Ok(Own { root: shelbi_state::simulators::simulators_dir()?.join("android") })
    }

    /// Where the devices are: `ANDROID_AVD_HOME`.
    pub fn avds(&self) -> PathBuf {
        self.root.join("avd")
    }

    /// The home folder the tools get. They keep their keys and settings in it,
    /// and the list of emulators that are running, which Android Studio's then
    /// don't mix with.
    pub fn home(&self) -> PathBuf {
        self.root.join("home")
    }

    pub fn tmp(&self) -> PathBuf {
        self.root.join("tmp")
    }

    /// What is written down of each device's run.
    pub fn runs(&self) -> PathBuf {
        self.root.join("runs")
    }

    pub fn make_dirs(&self) -> Result<()> {
        for dir in [&self.root, &self.avds(), &self.home(), &self.home().join(".android"), &self.tmp(), &self.runs()] {
            shelbi_state::ensure_dir(dir)?;
        }
        // The runs have the emulators' passwords.
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&self.root, std::fs::Permissions::from_mode(0o700))
            .with_context(|| self.root.display().to_string())
    }

    /// The folder of the device `udid`, which has to be one of Shelbi's own and
    /// whole. Everything that uses a device asks here first.
    pub fn folder(&self, udid: &str) -> Result<PathBuf> {
        self.check(udid)?;
        let folder = self.avd(udid);
        if !self.ini(udid).is_file() || !folder.is_dir() {
            bail!("the Android device `{udid}` isn't whole");
        }
        Ok(folder)
    }

    /// That `udid` is one of Shelbi's own, by there being any file of it here.
    /// Everything that ends or deletes a device asks here first. It may be one
    /// that can't run any more and so isn't among [`Self::devices`]: its system
    /// image is gone, or its making was cut short.
    pub fn check(&self, udid: &str) -> Result<()> {
        if !is_avd_name(udid) {
            bail!("`{udid}` isn't one of Shelbi's Android devices");
        }
        if !self.files(udid).iter().any(|file| std::fs::symlink_metadata(file).is_ok()) {
            bail!("there is no Android device `{udid}` of Shelbi's");
        }
        Ok(())
    }

    /// The id of the device made as `name`, when there is anything of it.
    pub fn find(&self, name: &str) -> Option<String> {
        Some(avd_name(name)).filter(|udid| self.check(udid).is_ok())
    }

    /// All there may be of the device `udid`: its disks first, and last what
    /// its emulator is known by.
    fn files(&self, udid: &str) -> [PathBuf; 4] {
        [self.avd(udid), self.ini(udid), self.log(udid), self.run(udid)]
    }

    fn avd(&self, udid: &str) -> PathBuf {
        self.avds().join(format!("{udid}.avd"))
    }

    /// The run of the device `udid` ([`super::run::Run`]).
    pub fn run(&self, udid: &str) -> PathBuf {
        self.runs().join(format!("{udid}.json"))
    }

    /// What its emulator says.
    pub fn log(&self, udid: &str) -> PathBuf {
        self.runs().join(format!("{udid}.log"))
    }

    fn ini(&self, udid: &str) -> PathBuf {
        self.avds().join(format!("{udid}.ini"))
    }

    pub fn devices(&self, sdk: &Sdk) -> Vec<SimDevice> {
        read(&self.avds(), sdk).into_iter().map(|(device, _)| device).collect()
    }

    /// The screen of the device `udid`.
    pub fn shape(&self, udid: &str) -> Result<Shape> {
        shape(&properties(&self.folder(udid)?.join("config.ini"))).context("the device's screen isn't written down")
    }

    /// Make a device like `like`, called `name`. Returns its id.
    pub fn make(&self, sdk: &Sdk, like: &SimDevice, name: &str) -> Result<String> {
        let shape = Shape::parse(&like.model).with_context(|| format!("`{}` isn't an Android model", like.model))?;
        let image = sdk.image(&like.runtime).with_context(|| format!("{} isn't installed any more", like.os))?;
        self.make_dirs()?;
        if let Ok((free, _)) = shelbi_core::platform::disk_space(&self.root) {
            if free < DISK {
                bail!(
                    "an Android emulator needs {} GB of free disk space, and there is {:.1} GB",
                    DISK >> 30,
                    free as f64 / f64::from(1 << 30)
                );
            }
        }
        let udid = avd_name(name);
        let folder = self.avd(&udid);
        if self.ini(&udid).exists() {
            bail!("there is an Android device `{udid}` already");
        }
        // One whose making was cut short has a folder and no `.ini`, which is
        // written last.
        let _ = std::fs::remove_dir_all(&folder);
        shelbi_state::ensure_dir(&folder)?;
        std::fs::write(folder.join("config.ini"), config(name, shape, &image))?;
        let ini = format!("avd.ini.encoding=UTF-8\npath={}\ntarget={}\n", folder.display(), image.target);
        shelbi_state::atomic_write(&self.ini(&udid), ini.as_bytes())?;
        Ok(udid)
    }

    /// Delete every file of the device `udid`, which is off. One that can't be
    /// deleted whole is still found by what is left, to try again.
    pub fn delete(&self, udid: &str) -> Result<()> {
        self.check(udid)?;
        for file in self.files(udid) {
            remove(&file).with_context(|| file.display().to_string())?;
        }
        Ok(())
    }

    /// The devices here that Shelbi made for a simulator, and that no simulator
    /// has any more: whatever ended it didn't find its device.
    ///
    /// `store` is read after the files. A simulator is in the store before its
    /// device is made, so a device seen here that isn't there is nobody's.
    pub fn leftovers(&self, store: impl FnOnce() -> Result<SimulatorStore>) -> Result<Vec<String>> {
        let files = [self.avds(), self.runs()].into_iter().flat_map(|dir| names(&dir));
        let mut found: Vec<String> =
            files.filter_map(|file| Some(file.rsplit_once('.')?.0.to_string())).filter(|udid| is_made(udid)).collect();
        found.sort();
        found.dedup();
        if !found.is_empty() {
            let store = store()?;
            let has = |udid: &String| {
                store.simulators.iter().any(|s| s.device.udid == *udid || s.made.as_ref().is_some_and(|name| avd_name(name) == *udid))
            };
            found.retain(|udid| !has(udid));
        }
        Ok(found)
    }
}

/// Delete `path` if it is there. Of a link, only the link.
fn remove(path: &Path) -> std::io::Result<()> {
    let gone = match std::fs::symlink_metadata(path) {
        Ok(facts) if facts.is_dir() => std::fs::remove_dir_all(path),
        Ok(_) => std::fs::remove_file(path),
        Err(e) => Err(e),
    };
    match gone {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        done => done,
    }
}

/// The user's devices, wherever `env` says they are. Only read.
pub fn users(sdk: &Sdk, env: &dyn Fn(&str) -> Option<PathBuf>) -> Vec<ListedDevice> {
    let dir = env("ANDROID_AVD_HOME")
        .or_else(|| env("ANDROID_USER_HOME").map(|d| d.join("avd")))
        .or_else(|| env("HOME").map(|d| d.join(".android/avd")));
    let Some(dir) = dir else { return Vec::new() };
    let listed = |(device, folder): (SimDevice, PathBuf)| ListedDevice {
        platform: SimPlatform::Android,
        device: SimDevice { udid: folder.display().to_string(), ..device },
        in_use: is_open(&folder),
        copy_only: true,
    };
    read(&dir, sdk).into_iter().map(listed).collect()
}

/// Whether an emulator has the device in `folder` open. It leaves its process's
/// number there for as long as it does.
fn is_open(folder: &Path) -> bool {
    let pid = std::fs::read_to_string(folder.join("hardware-qemu.ini.lock")).ok();
    pid.and_then(|pid| pid.trim_matches(|c: char| c == '\0' || c.is_whitespace()).parse().ok()).is_some_and(shelbi_core::platform::pid_alive)
}

/// The devices in `dir` that could run here, with their folders. Watches, TVs and
/// devices for another processor are left out.
fn read(dir: &Path, sdk: &Sdk) -> Vec<(SimDevice, PathBuf)> {
    let mut devices = Vec::new();
    for file in names(dir) {
        let Some(udid) = file.strip_suffix(".ini") else { continue };
        let ini = properties(&dir.join(&file));
        // The folder is beside it, or where it says, which goes stale when a
        // home folder is moved.
        let folder = value(&ini, "path").map(PathBuf::from).filter(|p| p.is_dir());
        let folder = folder.unwrap_or_else(|| dir.join(format!("{udid}.avd")));
        let config = properties(&folder.join("config.ini"));
        let image = value(&config, "image.sysdir.1").and_then(|path| sdk.image(path));
        let (Some(shape), Some(image)) = (shape(&config), image) else { continue };
        let device = SimDevice {
            udid: udid.to_string(),
            name: value(&config, "avd.ini.displayname").map_or_else(|| udid.replace('_', " "), str::to_string),
            model: shape.to_string(),
            runtime: image.path,
            os: image.os,
        };
        devices.push((device, folder));
    }
    devices
}

fn shape(config: &[(String, String)]) -> Option<Shape> {
    let number = |key| value(config, key)?.parse().ok();
    let (width, height) = (number("hw.lcd.width")?, number("hw.lcd.height")?);
    Shape { width, height, density: number("hw.lcd.density")? }.upright()
}

fn config(name: &str, shape: Shape, image: &Image) -> String {
    let play_store = if image.tag.contains("playstore") { "true" } else { "false" };
    let lines = [
        ("avd.ini.encoding", "UTF-8".to_string()),
        ("avd.ini.displayname", name.replace(['\n', '\r'], " ")),
        ("abi.type", "arm64-v8a".into()),
        ("hw.cpu.arch", "arm64".into()),
        ("hw.cpu.ncore", "4".into()),
        ("hw.ramSize", MEMORY_MB.to_string()),
        // Without it Android shows its own keyboard for a field, and letters
        // that are typed are dropped.
        ("hw.keyboard", "yes".into()),
        ("hw.lcd.width", shape.width.to_string()),
        ("hw.lcd.height", shape.height.to_string()),
        ("hw.lcd.density", shape.density.to_string()),
        ("hw.gpu.enabled", "yes".into()),
        ("hw.gpu.mode", "host".into()),
        ("image.sysdir.1", format!("{}/", image.path)),
        ("tag.id", image.tag.clone()),
        ("PlayStore.enabled", play_store.into()),
        ("disk.dataPartition.size", "6G".into()),
    ];
    lines.iter().map(|(key, value)| format!("{key}={value}\n")).collect()
}

/// `name` in the letters a device's file may have:
/// `Medium_Phone_Shelbi_s3_k3f9qa`.
fn avd_name(name: &str) -> String {
    let words = name.split(|c: char| !(c.is_ascii_alphanumeric() || c == '-')).filter(|w| !w.is_empty());
    words.collect::<Vec<_>>().join("_").trim_start_matches('-').to_string()
}

/// Whether `udid` is what [`avd_name`] makes of a name Shelbi gives a device
/// ([`shelbi_state::simulators::made_name`]): `…_Shelbi_s3_k3f9qa`.
fn is_made(udid: &str) -> bool {
    let mut words = udid.rsplit('_');
    let (tag, id, shelbi) = (words.next(), words.next(), words.next());
    let number = id.and_then(|id| id.strip_prefix('s')).unwrap_or_default();
    is_avd_name(udid)
        && shelbi == Some("Shelbi")
        && !number.is_empty()
        && number.chars().all(|c| c.is_ascii_digit())
        && tag.is_some_and(|tag| tag.len() == 6)
}

fn is_avd_name(udid: &str) -> bool {
    let fine = |c: char| c.is_ascii_alphanumeric() || c == '_' || c == '-';
    !udid.is_empty() && !udid.starts_with('-') && udid.chars().all(fine)
}

#[cfg(test)]
#[path = "avd_tests.rs"]
mod tests;
