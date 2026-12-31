//! What is decided here, without a device. With real hosts (over pretend
//! devices): `sim/tests/`.

use chrono::Utc;
use shelbi_state::simulators::SimSupport;

use super::*;
use crate::test_lock::isolated_home;

fn device(udid: &str, name: &str, os: &str, in_use: bool) -> ListedDevice {
    ListedDevice {
        platform: SimPlatform::Ios,
        device: SimDevice {
            udid: udid.into(),
            name: name.into(),
            model: "type.17".into(),
            runtime: format!("runtime.{os}"),
            os: os.into(),
        },
        in_use,
        copy_only: false,
    }
}

fn model(name: &str, os: &str) -> SimModel {
    let (model, runtime) = (format!("type.{}", name.rsplit(' ').next().unwrap()), format!("runtime.{os}"));
    SimModel { platform: SimPlatform::Ios, name: name.into(), model, runtime, os: os.into() }
}

fn machine(devices: Vec<ListedDevice>) -> SimInventory {
    let support = SimSupport { platform: SimPlatform::Ios, level: SupportLevel::Live, why: None, tools: None, wants_companion: false, wants_tools: false };
    SimInventory { devices, models: vec![model("iPhone 17", "iOS 27.2"), model("iPhone 16", "iOS 27.2")], support: vec![support] }
}

fn sim(udid: &str, started_by: Option<JobStarter>) -> Simulator {
    Simulator {
        id: "s1".into(),
        project: "demo".into(),
        machine: "local".into(),
        platform: SimPlatform::Ios,
        device: SimDevice { udid: udid.into(), name: "iPhone 17".into(), ..Default::default() },
        made: None,
        boot: None,
        state: SimState::Running,
        stopping: false,
        started_by,
        started_in: None,
        in_review: false,
        started_at: Utc::now(),
        launched_at: Utc::now(),
        relaunches: 0,
    }
}

#[test]
fn without_shelbi_sim_a_mac_says_to_install_again_and_others_that_it_takes_a_mac() {
    let mac = no_program(true).to_string();
    assert!(mac.contains("installed without `shelbi-sim`") && mac.contains("Install Shelbi again"), "{mac}");
    assert_eq!(
        no_program(false).to_string(),
        "simulators can't run on this machine: they need a Mac, with Xcode or the Android tools."
    );
}

fn chosen(asked: &str, inventory: &SimInventory, taken: &[&str]) -> String {
    let simulators = taken.iter().map(|udid| sim(udid, None)).collect();
    match choose(asked, inventory, &SimulatorStore { last_id: 0, simulators }) {
        Ok(Choice::Use(_, device)) => format!("use {}", device.udid),
        Ok(Choice::Make(model)) => format!("make {} on {}", model.name, model.os),
        Err(e) => e.to_string(),
    }
}

#[test]
fn a_free_device_of_the_newest_system_is_used_and_otherwise_one_is_made() {
    let all = machine(vec![
        device("OLD", "iPhone 17", "iOS 9.3", false),
        device("BUSY", "iPhone 17", "iOS 27.2", true),
        device("FREE", "iPhone 17", "iOS 27.2", false),
        device("MINE", "Work phone", "iOS 27.2", false),
        device("LEFT", "iPhone 17 (Shelbi s4 abcdef)", "iOS 27.2", false),
    ]);
    for (asked, taken, gets) in [
        ("iPhone 17", vec![], "use FREE"),
        (" iphone 17 ", vec![], "use FREE"),
        // In use, or another start's: never shared, and never an older system instead.
        ("iPhone 17", vec!["FREE"], "make iPhone 17 on iOS 27.2"),
        ("iPhone 17 (iOS 9.3)", vec![], "use OLD"),
        ("FREE", vec![], "use FREE"),
        ("BUSY", vec![], "make iPhone 17 on iOS 27.2"),
        // Named for the model, not for what its owner calls it.
        ("Work phone", vec!["MINE"], "make iPhone 17 on iOS 27.2"),
        // A model there is no device of.
        ("iPhone 16", vec![], "make iPhone 16 on iOS 27.2"),
    ] {
        assert_eq!(chosen(asked, &all, &taken), gets, "{asked:?} with {taken:?} taken");
    }
    let made = chosen("iPhone 17 (Shelbi s4 abcdef)", &all, &[]);
    assert!(made.starts_with("no device named") && !made.contains("There are: iPhone 17 (Shelbi"), "{made}");
}

/// An Android device of the user's, on or off.
#[test]
fn a_device_that_is_only_copied_is_never_used_itself() {
    let mut theirs = device("THEIRS", "My Phone", "Android 17", false);
    theirs.copy_only = true;
    for in_use in [false, true] {
        theirs.in_use = in_use;
        let all = machine(vec![theirs.clone()]);
        for asked in ["My Phone", "THEIRS"] {
            assert_eq!(chosen(asked, &all, &[]), "make iPhone 17 on Android 17");
        }
    }
}

#[test]
fn a_machine_that_runs_none_says_why() {
    let why = Some("iOS simulators run only on a Mac.".to_string());
    let support = vec![SimSupport { platform: SimPlatform::Ios, level: SupportLevel::None, why, tools: None, wants_companion: false, wants_tools: false }];
    let none = SimInventory { support, ..Default::default() };
    assert_eq!(chosen("iPhone 17", &none, &[]), "simulators can't run on this machine: iOS simulators run only on a Mac.");
}

#[test]
fn a_simulators_fate_is_its_issues() {
    let by = |task: Option<&str>| JobStarter { workspace: "alpha".into(), agent: None, task: task.map(Into::into) };
    let working = sim("A", Some(by(Some("t"))));
    let reviewed = Simulator { in_review: true, ..working.clone() };
    let at = |category, ws: Option<&str>| Some((category, ws.map(str::to_string)));
    let stops = |sim: &Simulator, place: Option<Place>| matches!(fate(sim, place.as_ref()), Fate::Stop(_));
    use StatusCategory::*;

    assert_eq!(fate(&working, at(Active, Some("alpha")).as_ref()), Fate::Keep);
    // A review slot can have taken the issue over.
    for ws in [Some("alpha"), Some("review-1"), None] {
        assert_eq!(fate(&working, at(Handoff, ws).as_ref()), Fate::KeepForReview);
        assert_eq!(fate(&reviewed, at(Handoff, ws).as_ref()), Fate::KeepForReview);
    }
    assert!(stops(&reviewed, at(Active, Some("alpha"))), "sent back, even to the same workspace");
    assert!(stops(&working, at(Active, Some("bravo"))) && stops(&working, at(Active, None)));
    for category in [Backlog, Ready, Done, Archived] {
        assert!(stops(&working, at(category, Some("alpha"))), "{category:?}");
    }
    assert!(stops(&working, None));
    for nobodys in [sim("A", None), sim("A", Some(by(None)))] {
        assert_eq!(fate(&nobodys, None), Fate::Keep);
    }
}

#[test]
fn stopping_a_project_with_none_makes_no_store() {
    let _home = isolated_home();
    assert!(stop_project("demo").is_empty() && stop_all().is_empty());
    assert!(!store::simulators_dir().unwrap().exists());
}
