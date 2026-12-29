//! The whole thing on a real iOS simulator. Not run by default or in CI: it
//! needs a Mac with Xcode, and `idb_companion` for live video.
//!
//! ```sh
//! SHELBI_IDB_COMPANION=/path/to/idb_companion \
//!   cargo test --test real -- --ignored --nocapture
//! ```
//!
//! It makes a device to work on and touches no other, and leaves pictures in
//! `$SHELBI_SIM_PICTURES` if that is set.

mod common;

use std::process::Command;
use std::time::{Duration, Instant};

use common::{ask, Client, Machine};
use shelbi_orchestrator::simulators as sims;
use shelbi_proto::sim::{ClientMessage, SimFrame, SimInput, SimOrientation, TouchPhase};

/// The first start of a new device takes minutes on a busy Mac.
const FIRST_START: Duration = Duration::from_secs(400);

fn simctl(args: &[&str]) -> String {
    let out = Command::new("xcrun").arg("simctl").args(args).output().unwrap();
    assert!(out.status.success(), "simctl {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

/// The device the test works on, deleted with it.
struct Mine {
    name: String,
    udid: String,
}

impl Mine {
    fn new() -> Mine {
        let name = format!("Shelbi check {}", std::process::id());
        let udid = simctl(&["create", &name, "com.apple.CoreSimulator.SimDeviceType.iPhone-17"]);
        Mine { name, udid }
    }

    fn state(&self) -> String {
        let list = simctl(&["list", "devices"]);
        let line = list.lines().find(|l| l.contains(&self.udid)).expect("the device to be there");
        line.trim().rsplit('(').next().unwrap().trim_end_matches(')').to_string()
    }
}

impl Drop for Mine {
    fn drop(&mut self) {
        for what in ["shutdown", "delete"] {
            let _ = Command::new("xcrun").args(["simctl", what, &self.udid]).output();
        }
        let logs = std::env::home_dir().unwrap().join("Library/Logs/CoreSimulator").join(&self.udid);
        let _ = std::fs::remove_dir_all(logs);
    }
}

/// Processor seconds the companion of `sim` has used.
fn companion_cpu(sim: &shelbi_state::simulators::Simulator) -> f64 {
    let pid = std::fs::read_to_string(sim.paths().unwrap().dir.join("idb.pid")).unwrap();
    let out = Command::new("/bin/ps").args(["-o", "time=", "-p", pid.trim()]).output().unwrap();
    let time = String::from_utf8(out.stdout).unwrap();
    time.trim().split(':').fold(0.0, |sum, part| sum * 60.0 + part.parse::<f64>().unwrap())
}

fn shot(client: &mut Client, name: &str) {
    client.say(ClientMessage::Screenshot { seq: 99 });
    let image = client.until(|f| match f {
        SimFrame::Image(image) => Some(image.png),
        _ => None,
    });
    if let Some(dir) = std::env::var_os("SHELBI_SIM_PICTURES") {
        std::fs::write(std::path::Path::new(&dir).join(format!("{name}.png")), image).unwrap();
    }
}

#[test]
#[ignore = "needs Xcode and idb_companion"]
fn a_real_simulator_from_start_to_end() {
    let clock = Instant::now();
    let say = |what: &str| println!("{:6.1} s  {what}", clock.elapsed().as_secs_f64());
    let m = Machine::new(2);
    std::env::set_var(sims::PROGRAM_ENV, env!("CARGO_BIN_EXE_shelbi-sim"));
    let mine = Mine::new();
    say("made a device");
    let sim = sims::start(&ask(&mine.name)).unwrap();
    assert_eq!(sim.device.udid, mine.udid);
    let sim = sims::wait_until_ready(&sim.id, FIRST_START).unwrap_or_else(|e| panic!("{e}\n{}", m.tell()));
    let mut client = Client::connect(&sim);
    let status = client.status(|s| s.screen.is_some());
    say(&format!("running: {:?} {:?}", status.screen, status.view));
    assert!(status.view.video && status.view.input, "{:?}", status.view.why);

    simctl(&["launch", &mine.udid, "com.apple.Preferences"]);
    std::thread::sleep(Duration::from_secs(4));
    let at = Instant::now();
    client.say(ClientMessage::Watch { scale: 0.5 });
    let first = client.picture();
    say(&format!("first picture after {:?}: {} bytes, whole: {}", at.elapsed(), first.bytes.len(), first.keyframe));
    assert!(first.keyframe);
    shot(&mut client, "1-settings");

    for n in 0..5 {
        let at = Instant::now();
        let up = n % 2 == 0;
        let (from, to) = if up { ((200.0, 600.0), (200.0, 300.0)) } else { ((200.0, 300.0), (200.0, 600.0)) };
        client.input(SimInput::Swipe { from, to, millis: 200 }).unwrap();
        say(&format!("a 200 ms swipe took {:?}", at.elapsed()));
    }
    for _ in 0..3 {
        let at = Instant::now();
        client.input(SimInput::Keys { codes: vec![225] }).unwrap();
        say(&format!("a key took {:?}", at.elapsed()));
    }
    let at = Instant::now();
    client.input(SimInput::Touch { phase: TouchPhase::Down, x: 200.0, y: 600.0 }).unwrap();
    for n in 1..=20 {
        client.input(SimInput::Touch { phase: TouchPhase::Move, x: 200.0, y: 600.0 - 15.0 * f64::from(n) }).unwrap();
        std::thread::sleep(Duration::from_millis(16));
    }
    client.input(SimInput::Touch { phase: TouchPhase::Up, x: 200.0, y: 300.0 }).unwrap();
    say(&format!("a followed drag of 20 moves took {:?}", at.elapsed()));
    std::thread::sleep(Duration::from_secs(1));
    shot(&mut client, "2-scrolled");

    // Settings stays upright on an iPhone. Contacts doesn't. It takes no taps
    // until it has loaded, which is slow the first time.
    simctl(&["launch", &mine.udid, "com.apple.MobileAddressBook"]);
    std::thread::sleep(Duration::from_secs(12));
    let screen = client.rotate(SimOrientation::LandscapeLeft);
    say(&format!("turned: {screen:?}"));
    assert!(screen.width > screen.height);
    // The first contact in the list, as shown sideways: the picture is then of theirs.
    client.input(SimInput::Tap { x: screen.width * 0.3, y: 152.0 }).unwrap();
    std::thread::sleep(Duration::from_secs(2));
    shot(&mut client, "3-turned-and-tapped");
    let screen = client.rotate(SimOrientation::Portrait);
    assert!(screen.width < screen.height);
    // Back to the list, and look for someone in it.
    client.input(SimInput::Tap { x: 40.0, y: 85.0 }).unwrap();
    std::thread::sleep(Duration::from_secs(2));
    client.input(SimInput::Tap { x: 150.0, y: 823.0 }).unwrap();
    std::thread::sleep(Duration::from_secs(2));
    let at = Instant::now();
    // The keyboard has no emoji. It is left out, and the rest typed.
    client.send(1, SimInput::Text { text: "Ka😀te".into() });
    assert_eq!(client.answer_skipped(1).unwrap(), "😀");
    say(&format!("typing 4 letters and an emoji took {:?}", at.elapsed()));
    std::thread::sleep(Duration::from_secs(1));
    shot(&mut client, "4-typed");

    // Not capturing costs nothing, even with the screen moving.
    client.say(ClientMessage::Unwatch);
    client.input(SimInput::Button { button: shelbi_proto::sim::SimButton::Home }).unwrap();
    std::thread::sleep(Duration::from_secs(2));
    let before = companion_cpu(&sim);
    std::thread::sleep(Duration::from_secs(5));
    let used = companion_cpu(&sim) - before;
    say(&format!("unwatched for 5 s, the companion used {used:.2} s of processor"));
    assert!(used < 0.5, "it is still capturing");

    // A host that dies is replaced, and the one that was left is cleared up.
    client.say(ClientMessage::Watch { scale: 0.5 });
    client.picture();
    let left = std::fs::read_to_string(sim.paths().unwrap().dir.join("idb.pid")).unwrap();
    m.kill_host(&sim.id);
    shelbi_state::simulators::update_simulator(&sim.id, |s| s.launched_at -= chrono::Duration::seconds(60)).unwrap();
    sims::tick(&common::project(), &mut Default::default());
    m.wait("another companion", || {
        let now = std::fs::read_to_string(sim.paths().unwrap().dir.join("idb.pid"));
        now.is_ok_and(|now| now != left)
    });
    assert!(!shelbi_core::platform::pid_alive(left.trim().parse().unwrap()), "the old companion goes on");
    m.wait("the screen", || {
        std::os::unix::net::UnixStream::connect(sim.paths().unwrap().sock()).is_ok() && {
            let mut client = Client::connect(&sim);
            client.status(|s| s.phase == shelbi_proto::sim::SimPhase::Running);
            client.say(ClientMessage::Watch { scale: 0.5 });
            client.picture().keyframe
        }
    });
    say("taken over by another host");

    // The same name again, in use now: a copy, which goes when it is stopped.
    let copy = sims::start(&ask(&mine.name)).unwrap();
    let copy = sims::wait_until_ready(&copy.id, FIRST_START).unwrap_or_else(|e| panic!("{e}\n{}", m.tell()));
    say(&format!("a copy is running: {:?}", copy.made));
    assert_ne!(copy.device.udid, mine.udid);
    sims::stop(&copy.id).unwrap();
    m.wait_gone(&copy.id);
    assert!(!simctl(&["list", "devices"]).contains(&copy.device.udid), "the copy is still there");
    assert_eq!(mine.state(), "Booted");
    sims::stop(&sim.id).unwrap();
    m.wait_gone(&sim.id);
    assert_eq!(mine.state(), "Shutdown", "its own device is kept, and off");
    say("all gone");
}
