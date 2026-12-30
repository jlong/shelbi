//! Who gets which device, and what is done to it: through the hub's side, with
//! real hosts over pretend devices.

mod common;

use std::process::Command;

use common::{ask, ask_as, started, Client, Machine, LONG};
use shelbi_orchestrator::simulators::{self as sims, SimError, StartSim};
use shelbi_proto::sim::SimPhase;
use shelbi_state::simulators::{read_simulators, SimState};

/// Not a test of its own: the process some tests start a simulator from, to end
/// before the simulator does.
#[test]
fn helper_that_starts_one_and_exits() {
    if let Ok(device) = std::env::var("START_AND_EXIT") {
        started(&ask(&device));
    }
}

fn start_from_a_process_that_ends(device: &str) {
    let done = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "helper_that_starts_one_and_exits", "--test-threads=1"])
        .env("START_AND_EXIT", device)
        .output()
        .unwrap();
    assert!(done.status.success(), "{}", String::from_utf8_lossy(&done.stdout));
}

#[test]
fn a_simulator_outlives_whoever_started_it_and_is_found_again() {
    let m = Machine::new(2);
    start_from_a_process_that_ends("iPhone 17");
    let [sim] = &sims::list().unwrap()[..] else { panic!("{}", m.tell()) };
    assert_eq!((sim.id.as_str(), sim.device.udid.as_str(), &sim.state), ("s1", "A", &SimState::Running));
    assert!(sim.paths().unwrap().host_alive() && m.is_on("A"));
    let status = Client::connect(sim).status(|_| true);
    assert_eq!((status.phase, status.device.as_str()), (SimPhase::Running, "iPhone 17"));
}

#[test]
fn nothing_starts_until_the_user_has_chosen_a_limit() {
    let m = Machine::new(1);
    m.set_limit(None);
    let refused = sims::start(&ask("iPhone 17")).unwrap_err();
    assert!(matches!(refused, SimError::NeedsSetup { .. }), "{refused}");
    assert!(refused.to_string().contains("aren't set up"), "{refused}");
    assert!(m.ops().is_empty() && sims::list().unwrap().is_empty());
}

#[test]
fn a_limit_chosen_again_applies_to_the_next_start() {
    let m = Machine::new(1);
    m.add("B", "iPhone 17");
    started(&ask("iPhone 17"));
    let refused = sims::start(&ask("iPhone 17")).unwrap_err();
    assert!(matches!(refused, SimError::AtLimit { limit: 1, .. }), "{refused}");
    // As Settings or `shelbi sim setup` saves it.
    shelbi_orchestrator::sim_setup::save_limit(2).unwrap();
    started(&ask("iPhone 17"));
    assert_eq!(sims::list().unwrap().len(), 2, "{}", m.tell());
}

#[test]
fn the_limit_counts_every_project_and_says_what_is_running() {
    let m = Machine::new(1);
    started(&StartSim { project: "other".into(), ..ask_as("iPhone 17", "alpha", "fix-login") });
    let refused = sims::start(&ask("iPhone 17")).unwrap_err();
    assert!(matches!(&refused, SimError::AtLimit { limit: 1, running } if running.len() == 1), "{refused}");
    let said = refused.to_string();
    for part in ["1 simulator is already running here", "limit is 1", "s1 \"iPhone 17\"", "other", "alpha"] {
        assert!(said.contains(part), "{said}");
    }
    sims::stop("s1").unwrap();
    m.wait_gone("s1");
    assert_eq!(started(&ask("iPhone 17")).id, "s2", "an id isn't used again");
}

#[test]
fn owners_starting_at_once_each_get_a_device_of_their_own() {
    let m = Machine::new(4);
    let ready: Vec<_> = std::thread::scope(|scope| {
        let start = |n: usize| scope.spawn(move || started(&ask_as("iPhone 17", &format!("w{n}"), "t")));
        let threads: Vec<_> = (0..4).map(start).collect();
        threads.into_iter().map(|t| t.join().unwrap()).collect()
    });
    let mut udids: Vec<&str> = ready.iter().map(|s| s.device.udid.as_str()).collect();
    udids.sort();
    udids.dedup();
    assert_eq!(udids.len(), 4, "{}", m.tell());
    assert_eq!(ready.iter().filter(|s| s.made.is_none()).count(), 1, "one had the device that was there");
    assert!(sims::start(&ask("iPhone 17")).is_err(), "a fifth is over the limit");
}

#[test]
fn a_device_that_was_there_is_shut_down_and_kept_and_a_copy_is_deleted() {
    let m = Machine::new(2);
    let (first, second) = (started(&ask("iPhone 17")), started(&ask("iPhone 17")));
    assert_eq!(first.device.udid, "A");
    let name = second.made.clone().unwrap();
    assert!(name.starts_with("iPhone 17 (Shelbi s2 "), "{name}");
    assert_eq!(m.devices(), [("iPhone 17".into(), true), (name, true)]);
    for sim in [&first, &second] {
        sims::stop(&sim.id).unwrap();
        m.wait_gone(&sim.id);
        // Its folder goes after its entry, so it can still be there for a moment.
        let dir = sim.paths().unwrap().dir;
        m.wait("its folder to go too", || !dir.exists());
    }
    assert_eq!(m.devices(), [("iPhone 17".into(), false)]);
    assert_eq!(m.done("delete"), [format!("delete {}", second.device.udid)]);
}

/// Whoever stops a simulator, or finds its host dead, launches `shelbi-sim` for
/// it by what the store said a moment ago, and that makes its folder again.
#[test]
fn a_process_launched_for_a_simulator_that_has_ended_leaves_no_folder() {
    let m = Machine::new(1);
    let sim = started(&ask("iPhone 17"));
    sims::stop(&sim.id).unwrap();
    m.wait_gone(&sim.id);
    let dir = sim.paths().unwrap().dir;
    m.wait("its folder to go too", || !dir.exists());
    for args in [&["host", "s1"][..], &["cleanup", "s1"], &["cleanup", "s1", "--failed", "it kept ending"]] {
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(dir.join("host.log"), "").unwrap();
        let out = Command::new(env!("CARGO_BIN_EXE_shelbi-sim-fake")).args(args).output().unwrap();
        assert!(out.status.success(), "{args:?}: {}", String::from_utf8_lossy(&out.stderr));
        assert!(!dir.exists(), "{args:?} left {:?}", std::fs::read_dir(&dir).unwrap().collect::<Vec<_>>());
    }
}

/// The devices of whoever uses this machine: on, off, and started after Shelbi
/// had let them go. Nothing Shelbi does may reach one.
#[test]
fn a_device_shelbi_didnt_start_is_never_touched() {
    let m = Machine::new(3);
    m.add("B", "Mine");
    m.fake.turn_on("A").unwrap();
    m.fake.turn_on("B").unwrap();
    let before = m.fake.all().unwrap();

    // Both are in use, so each start gets one Shelbi makes.
    let (a, b) = (started(&ask("iPhone 17")), started(&ask("Mine")));
    assert!(a.made.is_some() && b.made.is_some());
    sims::stop(&a.id).unwrap();
    m.kill_host(&b.id);
    assert_eq!(sims::stop_all().len(), 2);
    m.wait_gone(&a.id);
    m.wait_gone(&b.id);
    let after = m.fake.all().unwrap();
    assert_eq!(format!("{after:?}"), format!("{before:?}"), "theirs are as they were, and Shelbi's are gone");

    // One Shelbi used, that its owner has turned off and on since.
    m.fake.turn_off("A").unwrap();
    let used = started(&ask("A"));
    assert_eq!(used.device.udid, "A");
    m.kill_host(&used.id);
    m.fake.turn_off("A").unwrap();
    m.fake.turn_on("A").unwrap();
    sims::stop(&used.id).unwrap();
    m.wait_gone(&used.id);
    assert!(m.is_on("A"), "{}", m.tell());

    let touched = |op: &str| m.done(op).iter().any(|l| l.ends_with(" A") || l.ends_with(" B"));
    assert!(!touched("shutdown") && !touched("delete") && !touched("make"), "{}", m.tell());
    assert_eq!(m.done("boot").iter().filter(|l| l.ends_with(" A")).count(), 1, "only the start of its own");
    assert!(!m.ops().iter().any(|l| l.ends_with(" B")), "{}", m.tell());
}

/// Between the pick and the start, someone else turns the device on.
#[test]
fn a_device_taken_at_the_last_moment_is_left_to_whoever_took_it() {
    let m = Machine::new(2);
    let fake = m.home.join("late-sim");
    // Stands in for the host's launch: turns the device on, then runs the host.
    let script = format!(
        "#!/bin/sh\n[ \"$1\" = host ] && while [ ! -e {go} ]; do sleep 0.05; done\nexec {sim} \"$@\"\n",
        go = m.home.join("go").display(),
        sim = env!("CARGO_BIN_EXE_shelbi-sim-fake"),
    );
    shelbi_state::atomic_write(&fake, script.as_bytes()).unwrap();
    std::fs::set_permissions(&fake, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    std::env::set_var(sims::PROGRAM_ENV, &fake);
    let sim = sims::start(&ask("iPhone 17")).unwrap();
    assert_eq!(sim.device.udid, "A");
    m.fake.turn_on("A").unwrap();
    std::fs::write(m.home.join("go"), "").unwrap();
    let sim = sims::wait_until_ready(&sim.id, LONG).unwrap();
    assert!(sim.device.udid != "A" && sim.made.is_some(), "{sim:?}");
    sims::stop(&sim.id).unwrap();
    m.wait_gone(&sim.id);
    assert_eq!(m.devices(), [("iPhone 17".into(), true)]);
}

#[test]
fn a_start_that_fails_says_why_and_leaves_nothing_behind() {
    let m = Machine::new(1);
    m.fake.turn_on("A").unwrap();
    m.knob("fail-boot", "no room for another");
    let sim = sims::start(&ask("iPhone 17")).unwrap();
    let why = sims::wait_until_ready(&sim.id, LONG).unwrap_err().to_string();
    assert!(why.contains("s1 didn't start") && why.contains("no room for another"), "{why}");
    assert_eq!(m.devices(), [("iPhone 17".into(), true)], "the one it made is gone");
    m.unknob("fail-boot");
    // It holds no place, and goes when it is told to.
    assert_eq!(started(&ask("iPhone 17")).id, "s2");
    sims::stop("s1").unwrap();
    m.wait_gone("s1");
}

#[test]
fn a_simulator_stopped_while_it_starts_ends() {
    let m = Machine::new(1);
    m.knob("slow-boot", "600000");
    let sim = sims::start(&ask("iPhone 17")).unwrap();
    m.wait("the device to be on", || m.is_on("A") && sims::find(&sim.id).unwrap().boot.is_some());
    sims::stop(&sim.id).unwrap();
    m.wait_gone(&sim.id);
    assert_eq!(m.devices(), [("iPhone 17".into(), false)]);
}

#[test]
fn a_device_that_wont_go_is_tried_again_and_not_forgotten() {
    let m = Machine::new(1);
    m.fake.turn_on("A").unwrap();
    let sim = started(&ask("iPhone 17"));
    let paths = sim.paths().unwrap();
    m.knob("fail-delete", "busy");
    sims::stop(&sim.id).unwrap();
    m.wait("the host to give up", || !paths.host_alive());
    assert!(m.done("delete").len() >= 3, "{}", m.tell());
    assert!(read_simulators().unwrap().get(&sim.id).is_some_and(|s| s.stopping));
    assert!(sims::start(&ask("iPhone 17")).is_err(), "it still counts");
    m.unknob("fail-delete");
    sims::stop(&sim.id).unwrap();
    m.wait_gone(&sim.id);
    assert_eq!(m.devices(), [("iPhone 17".into(), true)]);
}

#[test]
fn a_device_someone_turns_off_fails_its_simulator() {
    let m = Machine::new(1);
    let sim = started(&ask("iPhone 17"));
    let mut client = Client::connect(&sim);
    m.fake.turn_off("A").unwrap();
    let why = m.wait_failed(&sim.id);
    assert!(why.contains("shut down by someone else"), "{why}");
    let status = client.status(|s| s.phase == SimPhase::Failed);
    assert_eq!(status.reason.as_deref(), Some(why.as_str()), "whoever is connected hears it");
    assert!(m.done("shutdown").is_empty() && m.done("delete").is_empty());
}

#[test]
fn quitting_a_project_ends_its_simulators_and_no_others() {
    let m = Machine::new(2);
    let mine = started(&ask("iPhone 17"));
    let theirs = started(&StartSim { project: "other".into(), ..ask("iPhone 17") });
    assert_eq!(sims::stop_project("demo"), std::slice::from_ref(&mine.id));
    m.wait_gone(&mine.id);
    assert!(theirs.paths().unwrap().host_alive());
    assert_eq!(sims::find(&theirs.id).unwrap().state, SimState::Running);
    assert_eq!(sims::stop_all(), std::slice::from_ref(&theirs.id));
    m.wait_gone(&theirs.id);
    assert!(sims::stop_all().is_empty());
}

#[test]
fn a_name_that_isnt_there_lists_the_ones_that_are() {
    let _m = Machine::new(1);
    let said = sims::start(&ask("iPhone 4")).unwrap_err().to_string();
    assert_eq!(said, "no device named \"iPhone 4\". There are: iPhone 17, iPad mini");
}
