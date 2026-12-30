//! The whole thing on a real Android emulator. Not run by default or in CI: it
//! needs a Mac with Apple Silicon and the Android tools.
//!
//! ```sh
//! cargo test --test real_android -- --ignored --nocapture
//! ```
//!
//! It makes devices to work on in a folder of its own and touches no other. It
//! installs the app at `$SHELBI_TEST_APK`, if that is set, and leaves pictures in
//! `$SHELBI_SIM_PICTURES`, if that is.

#![cfg(target_os = "macos")]

mod common;

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use common::{ask, Client, Machine};
use shelbi_orchestrator::simulators as sims;
use shelbi_proto::sim::{ClientMessage, SimButton, SimFrame, SimInput, SimOrientation, SimTextSize, TouchPhase};
use shelbi_sim::backend::android::emulator::pb;
use shelbi_state::simulators::Simulator;

const FIRST_START: Duration = Duration::from_secs(400);

fn shot(client: &mut Client, name: &str) -> Vec<u8> {
    client.say(ClientMessage::Screenshot { seq: 99 });
    let image = client.until(|f| match f {
        SimFrame::Image(image) => Some(image.png),
        _ => None,
    });
    if let Some(dir) = std::env::var_os("SHELBI_SIM_PICTURES") {
        std::fs::write(Path::new(&dir).join(format!("{name}.png")), &image).unwrap();
    }
    image
}

fn said(program: &str, args: &[&str]) -> String {
    String::from_utf8(Command::new(program).args(args).output().unwrap().stdout).unwrap()
}

/// The emulator that runs `sim`, as it was written down.
fn run(m: &Machine, sim: &Simulator) -> serde_json::Value {
    let path = m.home.join(format!("simulators/android/runs/{}.json", sim.device.udid));
    serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
}

/// Processor seconds the process `pid` has used.
fn cpu(pid: &str) -> f64 {
    said("/bin/ps", &["-o", "time=", "-p", pid]).trim().split(':').fold(0.0, |sum, part| sum * 60.0 + part.parse::<f64>().unwrap())
}

/// Every file under the user's own Android folder, and when it last changed.
fn theirs() -> Vec<(PathBuf, std::time::SystemTime)> {
    let mut found = Vec::new();
    let mut left = vec![std::env::home_dir().unwrap().join(".android")];
    while let Some(dir) = left.pop() {
        for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let facts = entry.metadata().unwrap();
            if facts.is_dir() {
                left.push(entry.path());
            }
            found.push((entry.path(), facts.modified().unwrap()));
        }
    }
    found.sort();
    found
}

/// What a call with no password gets.
fn without_token(port: u64) -> String {
    tokio::runtime::Runtime::new().unwrap().block_on(async {
        let url = format!("http://127.0.0.1:{port}");
        let channel = tonic::transport::Endpoint::from_shared(url).unwrap().connect().await.unwrap();
        let mut client = pb::emulator_controller_client::EmulatorControllerClient::new(channel);
        client.get_status(()).await.map(|_| "an answer").unwrap_or_else(|_| "refused").to_string()
    })
}

#[test]
#[ignore = "needs the Android tools"]
fn a_real_emulator_from_start_to_end() {
    let clock = Instant::now();
    let say = |what: &str| println!("{:6.1} s  {what}", clock.elapsed().as_secs_f64());
    let before = theirs();
    let m = Machine::new(2);
    std::env::set_var(sims::PROGRAM_ENV, env!("CARGO_BIN_EXE_shelbi-sim"));
    let sim = sims::start(&ask("Medium Phone")).unwrap();
    let sim = sims::wait_until_ready(&sim.id, FIRST_START).unwrap_or_else(|e| panic!("{e}\n{}", m.tell()));
    let mut client = Client::connect(&sim);
    let status = client.status(|s| s.screen.is_some());
    say(&format!("running: {:?} {:?} {:?}", status.screen, status.view, status.tools));
    assert!(status.view.video && status.view.input);

    let its = run(&m, &sim);
    let pid = its["pid"].to_string();
    let args = said("/bin/ps", &["-ww", "-o", "command=", "-p", &pid]);
    assert!(args.contains("-gpu host") && args.contains("-grpc-use-token"), "{args}");
    assert_eq!(without_token(its["grpc"].as_u64().unwrap()), "refused");
    say(&format!("listening on:\n{}", said("/usr/sbin/lsof", &["-nP", "-a", "-p", &pid, "-iTCP", "-sTCP:LISTEN"])));

    if let Some(apk) = std::env::var_os("SHELBI_TEST_APK") {
        let id = sims::install(&sim.id, Path::new(&apk)).unwrap().expect("the app's id");
        assert!(sims::open_app(&sim.id, &id, &[]).unwrap().is_some());
        say(&format!("installed and opened {id}"));
        std::thread::sleep(Duration::from_secs(2));
        shot(&mut client, "0-app");
    }
    assert!(sims::open_app(&sim.id, "com.android.settings", &[]).unwrap().is_some());
    std::thread::sleep(Duration::from_secs(3));
    let at = Instant::now();
    client.say(ClientMessage::Watch { scale: 0.5 });
    let first = client.picture();
    say(&format!("first picture after {:?}: {} bytes", at.elapsed(), first.bytes.len()));
    assert!(first.keyframe);
    let top = shot(&mut client, "1-settings");

    for n in 0..5 {
        let at = Instant::now();
        let (from, to) = if n % 2 == 0 { ((200.0, 600.0), (200.0, 300.0)) } else { ((200.0, 300.0), (200.0, 600.0)) };
        client.input(SimInput::Swipe { from, to, millis: 200 }).unwrap();
        say(&format!("a 200 ms swipe took {:?}", at.elapsed()));
    }
    std::thread::sleep(Duration::from_secs(1));
    assert_ne!(shot(&mut client, "2-scrolled"), top);

    let wide = client.rotate(SimOrientation::LandscapeLeft);
    assert!(wide.width > wide.height, "{wide:?}");
    std::thread::sleep(Duration::from_secs(2));
    shot(&mut client, "3-turned");
    client.input(SimInput::Button { button: SimButton::Home }).unwrap();
    std::thread::sleep(Duration::from_secs(2));
    shot(&mut client, "4-home-turned");
    client.rotate(SimOrientation::Portrait);

    let fingers = |phase, apart: f64| SimInput::TwoTouch { phase, at: [(200.0 - apart, 450.0), (200.0 + apart, 450.0)] };
    client.input(fingers(TouchPhase::Down, 40.0)).unwrap();
    for n in 1..=10 {
        client.input(fingers(TouchPhase::Move, 40.0 + 10.0 * f64::from(n))).unwrap();
    }
    client.input(fingers(TouchPhase::Up, 140.0)).unwrap();

    // Dark, with larger text, and the buttons.
    client.input(SimInput::Appearance { dark: true }).unwrap();
    client.input(SimInput::TextSize { size: SimTextSize::ExtraLarge }).unwrap();
    for button in [SimButton::Recents, SimButton::Home] {
        client.input(SimInput::Button { button }).unwrap();
        std::thread::sleep(Duration::from_secs(1));
    }
    sims::open_app(&sim.id, "com.android.settings", &[]).unwrap();
    std::thread::sleep(Duration::from_secs(3));
    shot(&mut client, "5-dark-and-large");
    // Settings' search: a keyboard's letters, then what it hasn't got.
    client.input(SimInput::Tap { x: 200.0, y: 70.0 }).unwrap();
    std::thread::sleep(Duration::from_secs(3));
    client.send(1, SimInput::Text { text: "display ☀️ é".into() });
    assert_eq!(client.answer_skipped(1).unwrap(), "", "nothing is left out");
    std::thread::sleep(Duration::from_secs(2));
    shot(&mut client, "6-typed");
    client.input(SimInput::Button { button: SimButton::Back }).unwrap();

    client.say(ClientMessage::Unwatch);
    std::thread::sleep(Duration::from_secs(3));
    let used = cpu(&pid);
    std::thread::sleep(Duration::from_secs(5));
    say(&format!("unwatched for 5 s, the emulator used {:.2} s of processor", cpu(&pid) - used));

    // A host that dies is replaced, and the same run goes on.
    m.kill_host(&sim.id);
    shelbi_state::simulators::update_simulator(&sim.id, |s| s.launched_at -= chrono::Duration::seconds(60)).unwrap();
    sims::tick(&common::project(), &mut Default::default());
    m.wait("the screen", || {
        std::os::unix::net::UnixStream::connect(sim.paths().unwrap().sock()).is_ok() && {
            let mut client = Client::connect(&sim);
            client.status(|s| s.phase == shelbi_proto::sim::SimPhase::Running);
            client.say(ClientMessage::Watch { scale: 0.5 });
            client.picture().keyframe
        }
    });
    assert_eq!(run(&m, &sim), its);
    say("taken over by another host");

    sims::stop(&sim.id).unwrap();
    m.wait_gone(&sim.id);
    assert!(!shelbi_core::platform::pid_alive(pid.parse().unwrap()));
    let left: Vec<_> = std::fs::read_dir(m.home.join("simulators/android/avd")).unwrap().flatten().collect();
    assert!(left.is_empty(), "{left:?}");
    assert_eq!(theirs(), before, "the user's own Android folder changed");
    say("all gone");
}
