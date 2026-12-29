//! What `shelbi sim` builds on: the client of a simulator's host, installing,
//! opening and the log through `shelbi-sim`, and who may change which. With real
//! hosts over pretend devices.

mod common;

use std::process::Command;

use common::{ask, ask_as, started, Machine};
use shelbi_orchestrator::sim_client::SimClient;
use shelbi_orchestrator::simulators::{self as sims, Caller, SimError, StartSim};
use shelbi_proto::sim::{SimButton, SimInput};
use shelbi_state::awareness::{JobPlace, JobStarter};
use shelbi_state::simulators::{update_simulator, SimState};

fn worker(workspace: &str, task: &str) -> Caller {
    let by = JobStarter { workspace: workspace.into(), agent: Some("developer".into()), task: Some(task.into()) };
    Caller { started_by: Some(by), started_in: None }
}

#[test]
fn taps_and_typing_go_through_the_host_and_text_it_cant_type_is_named() {
    let m = Machine::new(1);
    let sim = started(&ask("iPhone 17"));
    let mut client = SimClient::connect(&sim, "cli").unwrap();
    let screen = client.ready().unwrap().screen.unwrap();
    assert_eq!((screen.width, screen.height), (400.0, 800.0));

    assert_eq!(client.input(SimInput::Tap { x: 120.0, y: 340.0 }).unwrap(), "");
    assert_eq!(client.input(SimInput::Button { button: SimButton::Home }).unwrap(), "");
    // The keyboard has no emoji: they are left out, and the rest is typed once.
    assert_eq!(client.input(SimInput::Text { text: "hi 😀 there ö🎉".into() }).unwrap(), "😀🎉");
    assert_eq!(client.input(SimInput::Text { text: "😀".into() }).unwrap(), "😀", "nothing at all to type");
    let typed: Vec<String> = m.done("input").into_iter().filter(|op| op.contains("Text")).collect();
    assert_eq!(typed, [r#"input Text("hi  there ö")"#], "{:?}", m.ops());
    assert!(m.done("input").iter().any(|op| op.contains("Down(120,340)")), "{:?}", m.ops());

    let refused = client.input(SimInput::Tap { x: 500.0, y: 10.0 }).unwrap_err().to_string();
    assert!(refused.contains("isn't on the screen, which is 400 by 800 points"), "{refused}");
    assert!(client.screenshot().unwrap().starts_with(b"\x89PNG"));
}

#[test]
fn an_app_is_installed_and_opened_through_shelbi_sim() {
    let m = Machine::new(1);
    let sim = started(&ask("iPhone 17"));
    let app = tempfile::tempdir().unwrap();
    let app = app.path().join("Hello.app");
    std::fs::create_dir(&app).unwrap();

    let missing = sims::open_app(&sim.id, "com.pretend.Hello", &[]).unwrap_err().to_string();
    assert!(missing.contains("isn't installed on this device"), "{missing}");
    assert_eq!(sims::install(&sim.id, &app).unwrap().as_deref(), Some("com.pretend.Hello"));
    assert_eq!(sims::open_app(&sim.id, "com.pretend.Hello", &["-flag".into()]).unwrap(), Some(4242));
    assert_eq!(m.done("launch"), ["launch A com.pretend.Hello -flag"]);
    let nowhere = sims::install(&sim.id, std::path::Path::new("/no/such.app")).unwrap_err().to_string();
    assert!(nowhere.contains("no app at /no/such.app"), "{nowhere}");
}

#[test]
fn the_log_is_its_last_lines_and_a_simulator_not_running_has_none() {
    let m = Machine::new(1);
    let sim = started(&ask("iPhone 17"));
    m.knob("log", "one\ntwo\nthree\n");
    let out = Command::new(env!("CARGO_BIN_EXE_shelbi-sim-fake"))
        .args(["logs", &sim.id, "--lines", "2"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(String::from_utf8_lossy(&out.stdout), "two\nthree\n");

    update_simulator(&sim.id, |s| s.state = SimState::Starting).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_shelbi-sim-fake")).args(["logs", &sim.id]).output().unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("s1 is still starting"));
    let refused = sims::running(&sim.id).unwrap_err().to_string();
    assert!(refused.starts_with("s1 is still starting"), "{refused}");
}

#[test]
fn a_worker_changes_only_its_own_and_anyone_may_look() {
    let _m = Machine::new(2);
    let alphas = started(&ask_as("iPhone 17", "alpha", "fix-login"));
    let orchestrators =
        started(&StartSim { started_in: Some(JobPlace::Orchestrator), ..ask("iPhone 17") });
    assert_eq!(orchestrators.owner(), "orchestrator");
    assert_eq!(alphas.owner(), "alpha (developer, fix-login)");

    assert_eq!(sims::to_change(&alphas.id, &worker("alpha", "fix-login")).unwrap().id, alphas.id);
    for (caller, id) in [
        (worker("bravo", "fix-login"), &alphas.id),
        (worker("alpha", "next-issue"), &alphas.id),
        (worker("alpha", "fix-login"), &orchestrators.id),
    ] {
        let refused = sims::to_change(id, &caller).unwrap_err();
        assert!(matches!(refused, SimError::NotYours { .. }), "{refused}");
        assert!(refused.to_string().contains("Start one of your own"), "{refused}");
    }
    let said = sims::not_yours(&orchestrators).to_string();
    assert!(said.starts_with("s2 was started by the orchestrator,"), "{said}");
    // The orchestrator and the user may change any of Shelbi's.
    for caller in [Caller::default(), Caller { started_by: None, started_in: Some(JobPlace::Orchestrator) }] {
        assert!(sims::to_change(&alphas.id, &caller).is_ok());
    }
    // Looking needs no owner.
    assert!(SimClient::connect(&alphas, "cli").unwrap().screenshot().is_ok());
}

#[test]
fn a_device_shelbi_didnt_start_is_named_as_such() {
    let m = Machine::new(1);
    m.add("B", "Work phone");
    m.fake.turn_on("B").unwrap();
    let sim = started(&ask("iPhone 17"));
    let refused = sims::find_or_explain("Work phone").unwrap_err();
    assert!(matches!(refused, SimError::NotShelbis { .. }), "{refused}");
    assert!(refused.to_string().contains("Shelbi didn't start \"Work phone\""), "{refused}");
    // One of Shelbi's is found by its device too.
    assert_eq!(sims::find_or_explain("A").unwrap().id, sim.id);
    let missing = sims::find_or_explain("s9").unwrap_err().to_string();
    assert!(missing.contains("no simulator `s9`"), "{missing}");
    assert!(!m.done("shutdown").iter().any(|op| op.contains('B')));
}
