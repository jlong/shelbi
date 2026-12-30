//! Android emulators from start to end: the hub, a real `shelbi-sim`, and its real
//! Android code, over an SDK whose emulator is this program playing one
//! (`common/pretend_emulator.rs`). Only on a Mac with Apple Silicon, where they
//! are supported. What of it runs anywhere is tested with the code
//! (`src/backend/android/`).

#![cfg(all(target_os = "macos", target_arch = "aarch64"))]

mod common;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use common::{ask, ask_as, project, started, Client, Machine};
use shelbi_orchestrator::simulators::{self as sims, Caller, SimError};
use shelbi_proto::sim::{Codec, SimButton, SimInput, SimOrientation, SimTextSize, TouchPhase};
use shelbi_sim::backend::android::emulator::pb;
use shelbi_state::simulators::{SimPlatform, Simulator, SupportLevel};

#[path = "common/pretend_emulator.rs"]
mod pretend_emulator;
#[path = "common/pretend_sdk.rs"]
mod pretend_sdk;

const PLAY: &str = "SHELBI_TEST_PLAY_EMULATOR";

/// Not a test: the emulator, when the SDK's script runs this program as one.
#[test]
fn plays_the_emulator() {
    let Some(sdk) = std::env::var_os(PLAY).map(PathBuf::from) else { return };
    let args: Vec<String> = std::env::args().collect();
    let after = |flag: &str| args.iter().skip_while(|a| *a != flag).nth(1).unwrap().clone();
    let log = sdk.join(format!("{}.done", after("-avd")));
    let tell = move |line: String| {
        use std::io::Write;
        let file = std::fs::File::options().create(true).append(true).open(&log);
        writeln!(file.unwrap(), "{line}").unwrap();
    };
    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime.block_on(async {
        let port: u16 = after("-grpc").parse().unwrap();
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", port)).await.unwrap();
        let running = PathBuf::from(std::env::var_os("HOME").unwrap()).join("Library/Caches/TemporaryItems/avd/running");
        std::fs::create_dir_all(&running).unwrap();
        let token = format!("grpc.token={}\n", pretend_emulator::TOKEN);
        std::fs::write(running.join(format!("pid_{}.ini", std::process::id())), token).unwrap();
        pretend_emulator::Pretend::new(Arc::new(tell)).serve(listener).await;
    });
}

/// A [`Machine`] that has an Android SDK too, and a device of its user's.
struct Droid {
    m: Machine,
    root: PathBuf,
}

impl Droid {
    fn new(limit: u32) -> Droid {
        let m = Machine::new(limit);
        let root = PathBuf::from(std::env::var_os(shelbi_sim::backend::fake::DIR_ENV).unwrap()).join("android");
        let droid = Droid { m, root };
        pretend_sdk::install(&droid.sdk());
        let play = format!(
            "{PLAY}=\"$ANDROID_HOME\" exec '{}' plays_the_emulator --exact --nocapture -- \"$@\"\n",
            std::env::current_exe().unwrap().display()
        );
        pretend_sdk::emulator(&droid.sdk(), "37.3.10", &play);
        pretend_sdk::device(&droid.users(), "Mine", "My Phone", pretend_sdk::IMAGE);
        std::env::set_var("ANDROID_HOME", droid.sdk());
        std::env::set_var("ANDROID_AVD_HOME", droid.users());
        droid
    }

    fn sdk(&self) -> PathBuf {
        self.root.join("sdk")
    }

    fn users(&self) -> PathBuf {
        self.root.join("users")
    }

    /// What was done to the device of `sim`.
    fn done(&self, sim: &Simulator) -> Vec<String> {
        let log = std::fs::read_to_string(self.sdk().join(format!("{}.done", sim.device.udid))).unwrap_or_default();
        log.lines().map(str::to_string).collect()
    }

    /// The devices of Shelbi's own there are.
    fn made(&self) -> Vec<String> {
        files(&self.m.home.join("simulators/android/avd")).into_iter().filter(|f| f.ends_with(".ini")).collect()
    }

    /// Uninstall the system image every device here runs, as Android Studio does.
    fn uninstall_image(&self) {
        std::fs::remove_dir_all(self.sdk().join("system-images")).unwrap();
        let devices = sims::inventory().unwrap().devices;
        assert!(devices.iter().all(|d| d.platform != SimPlatform::Android), "none can be started: {devices:?}");
    }

    /// The files there are of any device of Shelbi's own.
    fn left(&self) -> Vec<String> {
        ["avd", "runs"].iter().flat_map(|dir| files(&self.m.home.join("simulators/android").join(dir))).collect()
    }

    fn pid(&self, sim: &Simulator) -> u32 {
        let run = std::fs::read(self.m.home.join(format!("simulators/android/runs/{}.json", sim.device.udid))).unwrap();
        serde_json::from_slice::<serde_json::Value>(&run).unwrap()["pid"].as_u64().unwrap() as u32
    }
}

fn files(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> =
        std::fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.file_name().into_string().unwrap()).collect();
    names.sort();
    names
}

/// Every file under `dir`, with what is in it and when it last changed.
fn everything(dir: &Path) -> Vec<(PathBuf, String, std::time::SystemTime)> {
    let mut found = Vec::new();
    for path in files(dir).iter().map(|name| dir.join(name)) {
        if path.is_dir() {
            found.extend(everything(&path));
        } else {
            let changed = path.metadata().unwrap().modified().unwrap();
            found.push((path.clone(), std::fs::read_to_string(&path).unwrap(), changed));
        }
    }
    found
}

#[test]
fn an_emulator_is_started_shown_used_and_deleted() {
    let d = Droid::new(1);
    let sim = started(&ask("medium phone"));
    assert_eq!((sim.platform, sim.device.os.as_str()), (SimPlatform::Android, "Android 17"));
    assert!(sim.made.as_ref().unwrap().starts_with("Medium Phone (Shelbi s1 "), "{sim:?}");

    let mut client = Client::connect(&sim);
    let status = client.status(|s| s.screen.is_some());
    assert!(status.view.video && status.view.input, "{status:?}");
    assert_eq!(status.tools.as_deref(), Some("Android emulator 37.3.10"));
    client.say(shelbi_proto::sim::ClientMessage::Watch { scale: 0.5 });
    let picture = client.picture();
    assert!(picture.keyframe && picture.codec == Codec::H264);

    let done = d.done(&sim).len();
    for input in [
        SimInput::Tap { x: 80.0, y: 40.0 },
        SimInput::Button { button: SimButton::Back },
        SimInput::Text { text: "é".into() },
        SimInput::Appearance { dark: true },
        SimInput::TextSize { size: SimTextSize::ExtraLarge },
        SimInput::TwoTouch { phase: TouchPhase::Down, at: [(80.0, 40.0), (160.0, 40.0)] },
        SimInput::TwoTouch { phase: TouchPhase::Up, at: [(80.0, 40.0), (160.0, 40.0)] },
    ] {
        client.input(input.clone()).unwrap_or_else(|e| panic!("{input:?}: {e}"));
    }
    let done = d.done(&sim)[done..].iter().filter(|l| *l != "closed").cloned().collect::<Vec<_>>();
    assert_eq!(done, [
        "touch 0@210,105", "touch 0@210,105 up", "keydown GoBack", "keyup GoBack", "clipboard \"é\"", "keypress Paste",
        "touch 0@210,105 1@420,105", "touch 0@210,105 up 1@420,105 up",
    ]);

    let turned = client.rotate(SimOrientation::LandscapeLeft);
    assert!(turned.width > turned.height && turned.turn == 0, "{turned:?}");
    client.input(SimInput::Tap { x: 80.0, y: 40.0 }).unwrap();
    assert!(d.done(&sim).contains(&"touch 0@975,210".to_string()), "back on the upright screen: {:?}", d.done(&sim));
    assert!(client.input(SimInput::Rotate { to: SimOrientation::PortraitUpsideDown }).unwrap_err().contains("upside down"));
    assert!(client.input(SimInput::Button { button: SimButton::Siri }).unwrap_err().contains("no Siri"));

    assert_eq!(sims::open_app(&sim.id, "com.example.pad", &[]).unwrap(), Some(4242));
    assert!(sims::install(&sim.id, Path::new("/no/such.app")).unwrap_err().to_string().contains("isn't an Android app"));

    let pid = d.pid(&sim);
    sims::stop(&sim.id).unwrap();
    d.m.wait_gone(&sim.id);
    assert!(!shelbi_core::platform::pid_alive(pid));
    assert_eq!(d.made(), [""; 0]);
}

#[test]
fn one_limit_covers_ios_and_android_together() {
    let d = Droid::new(2);
    let phone = started(&ask_as("iPhone 17", "alpha", "t-1"));
    let droid = started(&ask_as("Small Phone", "bravo", "t-2"));
    for third in ["Medium Phone", "iPhone 17"] {
        let Err(SimError::AtLimit { limit: 2, running }) = sims::start(&ask(third)) else { panic!("{third} started") };
        let running: Vec<_> = running.iter().map(|s| (s.platform, s.owner())).collect();
        assert_eq!(running, [
            (SimPlatform::Ios, "alpha (developer, t-1)".into()),
            (SimPlatform::Android, "bravo (developer, t-2)".into()),
        ]);
    }
    // Each worker may change its own, whatever it runs.
    let alpha = Caller { started_by: phone.started_by.clone(), started_in: None };
    assert!(sims::to_change(&phone.id, &alpha).is_ok());
    assert!(matches!(sims::to_change(&droid.id, &alpha), Err(SimError::NotYours { .. })));
    // And both end with their project.
    sims::stop_project(&project().name);
    for sim in [&phone, &droid] {
        d.m.wait_gone(&sim.id);
    }
    assert_eq!(d.made(), [""; 0]);
}

#[test]
fn a_device_of_the_users_is_copied_and_never_touched() {
    let d = Droid::new(2);
    let theirs = d.users().join("Mine.avd");
    let config = std::fs::read_to_string(theirs.join("config.ini")).unwrap();
    let listed = sims::inventory().unwrap().devices.into_iter().find(|l| l.device.name == "My Phone").unwrap();
    assert!(listed.copy_only && !listed.in_use);
    let running = std::process::id();
    for asked in ["My Phone", theirs.to_str().unwrap()] {
        let sim = started(&ask(asked));
        assert!(sim.made.is_some() && sim.device.udid != listed.device.udid, "{sim:?}");
        // Whether or not it is on.
        std::fs::write(theirs.join("hardware-qemu.ini.lock"), format!("{running}\0")).unwrap();
        sims::stop(&sim.id).unwrap();
        d.m.wait_gone(&sim.id);
    }
    assert!(matches!(sims::find_or_explain("My Phone"), Err(SimError::NotShelbis { .. })));
    assert_eq!(files(&d.users()), ["Mine.avd", "Mine.ini"]);
    assert_eq!(files(&theirs), ["config.ini", "hardware-qemu.ini.lock"]);
    assert_eq!(std::fs::read_to_string(theirs.join("config.ini")).unwrap(), config);
    assert_eq!(d.made(), [""; 0]);
}

#[test]
fn an_emulator_whose_host_died_is_still_shelbis_to_end() {
    let d = Droid::new(1);
    let sim = started(&ask("Medium Phone"));
    let pid = d.pid(&sim);
    d.m.kill_host(&sim.id);
    assert!(shelbi_core::platform::pid_alive(pid), "it goes on without its host");
    sims::stop(&sim.id).unwrap();
    d.m.wait_gone(&sim.id);
    assert!(!shelbi_core::platform::pid_alive(pid) && d.made().is_empty(), "{}", d.m.tell());
}

/// Without its image a device can't be listed. It was taken for deleted, and its
/// disks stayed for good.
#[test]
fn a_device_whose_system_image_is_gone_is_ended_and_deleted_whole() {
    for host_died in [false, true] {
        let d = Droid::new(1);
        let theirs = everything(&d.users());
        let sim = started(&ask("Medium Phone"));
        let pid = d.pid(&sim);
        if host_died {
            d.m.kill_host(&sim.id);
        }
        d.uninstall_image();
        sims::stop(&sim.id).unwrap();
        d.m.wait_gone(&sim.id);
        assert!(!shelbi_core::platform::pid_alive(pid), "host died: {host_died}\n{}", d.m.tell());
        assert_eq!(d.left(), [""; 0], "host died: {host_died}");
        assert_eq!(everything(&d.users()), theirs);
    }
}

/// As a Shelbi from before left one, and with its emulator still on.
#[test]
fn a_device_left_behind_goes_with_the_next_start() {
    let d = Droid::new(1);
    let theirs = everything(&d.users());
    let sim = started(&ask("Medium Phone"));
    let pid = d.pid(&sim);
    d.m.kill_host(&sim.id);
    shelbi_state::simulators::update_simulators(|s| {
        s.simulators.clear();
        Ok(())
    })
    .unwrap();
    let next = started(&ask("Small Phone"));
    assert!(!shelbi_core::platform::pid_alive(pid));
    assert_eq!(d.made(), [format!("{}.ini", next.device.udid)]);
    assert!(d.left().iter().all(|file| file.starts_with(&next.device.udid)), "{:?}", d.left());
    assert!(shelbi_core::platform::pid_alive(d.pid(&next)), "and the new one is left alone");
    assert_eq!(everything(&d.users()), theirs);
    sims::stop(&next.id).unwrap();
    d.m.wait_gone(&next.id);
}

#[test]
fn an_emulator_that_ends_by_itself_fails_its_simulator_and_is_cleaned_up() {
    let d = Droid::new(1);
    let sim = started(&ask("Medium Phone"));
    shelbi_core::platform::send_signal(d.pid(&sim), libc::SIGKILL).unwrap();
    let why = d.m.wait_failed(&sim.id);
    assert!(why.contains("shut down by someone else"), "{why}");
    d.m.wait("its device to go", || d.made().is_empty());
}

#[test]
fn an_emulator_too_old_isnt_started_and_ios_goes_on() {
    let d = Droid::new(1);
    pretend_sdk::emulator(&d.sdk(), "36.1.9", "");
    let inventory = sims::inventory().unwrap();
    let android = inventory.support.iter().find(|s| s.platform == SimPlatform::Android).unwrap();
    assert!(android.level == SupportLevel::None && android.why.as_ref().unwrap().contains("this is 36.1.9"));
    assert!(sims::start(&ask("Medium Phone")).is_err());
    let phone = started(&ask("iPhone 17"));
    sims::stop(&phone.id).unwrap();
    d.m.wait_gone(&phone.id);
}
