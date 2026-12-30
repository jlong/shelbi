//! Finding Google's Android tools, and what they have.
//!
//! Everything here is read from files. The tools aren't run to be asked: the
//! emulator takes a while to say its version, and the new `android` command
//! downloads itself and sends usage data the first time it is run, which is the
//! user's to decide.
//!
//! Google now calls the `emulator` command deprecated in favor of `android
//! emulator`. That one starts the same emulator, but it takes none of the options
//! Shelbi can't do without (a password on its interface, no window, the Mac's
//! graphics), so what runs is always the SDK's own `emulator`. The `android`
//! command is looked for to say how to install what is missing with it.

use std::path::{Path, PathBuf};
use std::time::Duration;

use shelbi_state::simulators::{SimModel, SimPlatform, SimSupport, SupportLevel};

/// The oldest emulator that shares its picture and turns touches as this expects.
const OLDEST_EMULATOR: [u32; 3] = [37, 2, 12];
/// The oldest Android a device can have: before it, dark mode and starting an
/// app are asked for in other ways.
const OLDEST_API: u32 = 30;
/// The kinds of system image a phone runs, best first. Others are for watches,
/// TVs and cars.
const TAGS: [&str; 5] =
    ["google_apis_playstore", "google_apis", "google_apis_playstore_ps16k", "google_apis_ps16k", "default"];
const ABI: &str = "arm64-v8a";

/// The devices one can be made of, by their screens as Android Studio has them.
/// All are held upright to start with.
const MODELS: [(&str, Shape); 4] = [
    ("Medium Phone", Shape { width: 1080, height: 2400, density: 420 }),
    ("Small Phone", Shape { width: 720, height: 1280, density: 320 }),
    ("Pixel 10", Shape { width: 1080, height: 2424, density: 420 }),
    ("Medium Tablet", Shape { width: 1600, height: 2560, density: 320 }),
];

/// A device's screen, held upright: its pixels, and how many of them there are to
/// an inch. The tools' id of a model, `1080x2400@420`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Shape {
    pub width: u32,
    pub height: u32,
    pub density: u32,
}

impl Shape {
    pub fn parse(text: &str) -> Option<Shape> {
        let (size, density) = text.split_once('@')?;
        let (width, height) = size.split_once('x')?;
        Shape { width: width.parse().ok()?, height: height.parse().ok()?, density: density.parse().ok()? }.upright()
    }

    /// Upright, and `None` when no screen is like that.
    pub fn upright(self) -> Option<Shape> {
        let Shape { width, height, density } = self;
        let sane = (100..=10_000).contains(&width) && (100..=10_000).contains(&height) && (60..=1000).contains(&density);
        sane.then_some(Shape { width: width.min(height), height: width.max(height), density })
    }

    /// Pixels to a point. Android calls its points `dp`.
    pub fn scale(self) -> f64 {
        f64::from(self.density) / 160.0
    }
}

impl std::fmt::Display for Shape {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}x{}@{}", self.width, self.height, self.density)
    }
}

/// A system a device can run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Image {
    /// Its folder in the SDK: `system-images/android-37.0/google_apis_playstore/arm64-v8a`.
    pub path: String,
    /// `android-37.0`.
    pub target: String,
    pub tag: String,
    /// `37.0`, to compare by.
    pub api: Vec<u32>,
    /// `Android 17`.
    pub os: String,
}

/// The Android SDK, with all it takes to run an emulator.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sdk {
    pub root: PathBuf,
}

impl Sdk {
    pub fn emulator(&self) -> PathBuf {
        self.root.join("emulator/emulator")
    }

    pub fn adb(&self) -> PathBuf {
        self.root.join("platform-tools/adb")
    }

    /// The systems devices can run here, newest first and the best kind of each
    /// first.
    pub fn images(&self) -> Vec<Image> {
        let mut images = Vec::new();
        for target in names(&self.root.join("system-images")) {
            for tag in TAGS {
                images.extend(self.image(&format!("system-images/{target}/{tag}/{ABI}")));
            }
        }
        let rank = |tag: &str| TAGS.iter().position(|t| *t == tag);
        images.sort_by(|a, b| b.api.cmp(&a.api).then(rank(&a.tag).cmp(&rank(&b.tag))));
        images
    }

    /// The system image in the SDK's folder `path`, when it is one a device can
    /// run here.
    pub fn image(&self, path: &str) -> Option<Image> {
        let path = path.trim_end_matches('/');
        let parts: Vec<&str> = path.split('/').collect();
        let ["system-images", target, tag, ABI] = parts[..] else { return None };
        if !TAGS.contains(&tag) || target == ".." {
            return None;
        }
        let folder = self.root.join(path);
        let facts = properties(&folder.join("source.properties"));
        let level = value(&facts, "AndroidVersion.ApiLevel")?;
        let api = numbers(level);
        if api.first().copied().unwrap_or(0) < OLDEST_API {
            return None;
        }
        let build = properties(&folder.join("build.prop"));
        let release = value(&build, "ro.build.version.release_or_codename").or(value(&build, "ro.build.version.release"));
        let os = match release {
            Some(release) => format!("Android {release}"),
            None => format!("Android API {level}"),
        };
        Some(Image { path: path.into(), target: target.into(), tag: tag.into(), api, os })
    }
}

/// What decides whether Android emulators can run here.
#[derive(Debug, Clone, Default)]
pub struct Facts {
    pub mac: bool,
    pub apple_silicon: bool,
    pub sdk: Option<Sdk>,
    /// The emulator's version, when there is one.
    pub emulator: Option<String>,
    pub adb: bool,
    pub images: Vec<Image>,
    /// Google's new `android` command is here.
    pub android_command: bool,
}

impl Facts {
    pub async fn gather() -> Facts {
        let mac = cfg!(target_os = "macos");
        // Not this program's own architecture, which Rosetta can hide.
        let apple_silicon = mac && {
            let asked = tokio::process::Command::new("sysctl").args(["-n", "hw.optional.arm64"]).output();
            let said = tokio::time::timeout(Duration::from_secs(20), asked).await;
            said.is_ok_and(|out| out.is_ok_and(|out| out.stdout.starts_with(b"1")))
        };
        Facts { mac, apple_silicon, ..Facts::of_tools(&|key| std::env::var_os(key).map(PathBuf::from)) }
    }

    /// The tools alone, found by the environment `env`.
    pub fn of_tools(env: &dyn Fn(&str) -> Option<PathBuf>) -> Facts {
        let sdk = find(env);
        let emulator = sdk.as_ref().filter(|sdk| sdk.emulator().is_file()).map(|sdk| {
            let facts = properties(&sdk.root.join("emulator/source.properties"));
            value(&facts, "Pkg.Revision").unwrap_or("0").to_string()
        });
        Facts {
            mac: false,
            apple_silicon: false,
            adb: sdk.as_ref().is_some_and(|sdk| sdk.adb().is_file()),
            images: sdk.as_ref().map(Sdk::images).unwrap_or_default(),
            emulator,
            sdk,
            android_command: android_command(env),
        }
    }

    pub fn support(&self) -> SimSupport {
        let why = self.missing();
        let level = if why.is_none() { SupportLevel::Live } else { SupportLevel::None };
        let tools = self.emulator.as_ref().map(|version| format!("Android emulator {version}"));
        // What isn't supported here isn't by installing something.
        let wants_tools = level == SupportLevel::None && self.apple_silicon;
        SimSupport { platform: SimPlatform::Android, level, why, tools, wants_companion: false, wants_tools }
    }

    /// What keeps them from running here.
    fn missing(&self) -> Option<String> {
        if !self.mac {
            return Some("Android emulators aren't supported on this system yet, only on a Mac.".into());
        }
        if !self.apple_silicon {
            return Some("Android emulators need a Mac with Apple Silicon.".into());
        }
        // Whoever installs them is asked to accept Google's terms. Shelbi isn't.
        let get = |what: &str, package: &str| {
            let how = if self.android_command {
                format!("Install it in Android Studio's SDK Manager, or with `android sdk install {package}`.")
            } else {
                "Install it in Android Studio's SDK Manager.".to_string()
            };
            Some(format!("{what} {how}"))
        };
        if self.sdk.is_none() {
            return Some("The Android tools aren't installed. Android Studio installs them.".into());
        }
        let Some(version) = &self.emulator else {
            return get("The Android emulator isn't installed.", "emulator");
        };
        if numbers(version).as_slice() < &OLDEST_EMULATOR[..] {
            let oldest = OLDEST_EMULATOR.map(|n| n.to_string()).join(".");
            return Some(format!(
                "Android emulators need version {oldest} of the emulator or later, and this is {version}. \
                 Update it in Android Studio's SDK Manager."
            ));
        }
        if !self.adb {
            return get("The Android SDK's Platform-Tools aren't installed.", "platform-tools").map(|s| s.replace("Install it", "Install them"));
        }
        if self.images.is_empty() {
            let package = "\"system-images;android-37.0;google_apis_playstore;arm64-v8a\"";
            return get(&format!("There is no system image for a phone with Android {} or later.", OLDEST_API - 19), package)
                .map(|s| s.replace("Install it", "Install one"));
        }
        None
    }

    /// The models a device can be made of: each on the best image of every system.
    pub fn models(&self) -> Vec<SimModel> {
        let mut systems: Vec<&Image> = Vec::new();
        for image in &self.images {
            if !systems.iter().any(|s| s.os == image.os) {
                systems.push(image);
            }
        }
        let model = |image: &Image, (name, shape): (&str, Shape)| SimModel {
            platform: SimPlatform::Android,
            name: name.into(),
            model: shape.to_string(),
            runtime: image.path.clone(),
            os: image.os.clone(),
        };
        systems.iter().flat_map(|image| MODELS.iter().map(|m| model(image, *m))).collect()
    }
}

/// The SDK: the one the environment names, or where Android Studio puts it, or
/// around an `emulator` or `adb` on the `PATH`. The first with an emulator, or
/// else the first there is.
fn find(env: &dyn Fn(&str) -> Option<PathBuf>) -> Option<Sdk> {
    let mut roots: Vec<PathBuf> = ["ANDROID_HOME", "ANDROID_SDK_ROOT"].iter().filter_map(|key| env(key)).collect();
    if let Some(home) = env("HOME") {
        roots.push(home.join(if cfg!(target_os = "macos") { "Library/Android/sdk" } else { "Android/Sdk" }));
    }
    for tool in ["emulator", "adb"] {
        // Homebrew and others put a link on the PATH.
        let tool = on_path(env, tool).and_then(|p| p.canonicalize().ok());
        roots.extend(tool.and_then(|p| Some(p.parent()?.parent()?.to_path_buf())));
    }
    let mut sdks = roots.into_iter().filter(|root| root.is_absolute()).map(|root| Sdk { root });
    let there = |sdk: &Sdk| sdk.adb().is_file() || sdk.root.join("system-images").is_dir();
    let mut first = None;
    for sdk in &mut sdks {
        if sdk.emulator().is_file() {
            return Some(sdk);
        }
        if first.is_none() && there(&sdk) {
            first = Some(sdk);
        }
    }
    first
}

/// Whether the `android` command is on the `PATH` or in Android Studio.
fn android_command(env: &dyn Fn(&str) -> Option<PathBuf>) -> bool {
    const IN_STUDIO: &str = "Applications/Android Studio.app/Contents/plugins/android/resources/android-cli/bin/android";
    let in_studio = |root: PathBuf| root.join(IN_STUDIO).is_file();
    on_path(env, "android").is_some()
        || cfg!(target_os = "macos") && (in_studio("/".into()) || env("HOME").is_some_and(in_studio))
}

fn on_path(env: &dyn Fn(&str) -> Option<PathBuf>, tool: &str) -> Option<PathBuf> {
    let path = env("PATH")?;
    std::env::split_paths(&path).map(|dir| dir.join(tool)).find(|p| p.is_file())
}

/// What is in the folder `dir`, by name.
pub fn names(dir: &Path) -> Vec<String> {
    let entries = std::fs::read_dir(dir).into_iter().flatten().flatten();
    let mut names: Vec<String> = entries.filter_map(|e| e.file_name().into_string().ok()).collect();
    names.sort();
    names
}

/// The `key=value` lines of a file, as the SDK's and the devices' are. None when
/// there is no such file.
pub fn properties(path: &Path) -> Vec<(String, String)> {
    let text = std::fs::read_to_string(path).unwrap_or_default();
    let lines = text.lines().filter(|l| !l.trim_start().starts_with('#')).filter_map(|l| l.split_once('='));
    lines.map(|(key, value)| (key.trim().to_string(), value.trim().to_string())).collect()
}

pub fn value<'a>(properties: &'a [(String, String)], key: &str) -> Option<&'a str> {
    properties.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str()).filter(|v| !v.is_empty())
}

/// The numbers in a version, to compare by.
fn numbers(version: &str) -> Vec<u32> {
    version.split(|c: char| !c.is_ascii_digit()).filter_map(|n| n.parse().ok()).collect()
}

#[cfg(test)]
#[path = "sdk_tests.rs"]
mod tests;
