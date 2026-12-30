//! Simulator panes in the window: Simulator › in the load menu, opening and
//! starting one, setup first, a restored one that ended, the header's
//! buttons, closing one (its simulator runs on), and Simulators…' Stop.
//!
//! The simulators are fakes ([`TestSims`]); a fake host listens on a Unix
//! socket in a temporary folder and records what the pane sends.

use std::io::{Read, Write};
use std::os::unix::net::UnixListener;
use std::sync::Mutex;

use shelbi_app::panes::sim_menu::{SimChoice, SimMenuFacts, SimRow};
use shelbi_proto::sim::{
    decode, ClientMessage, HostMessage, SimButton, SimFrame, SimInput, SimPhase, SimScreen, SimStatus, SimView as Can,
};
use shelbi_state::simulators::Simulator;

use super::*;
use crate::sims::{Found, StartRefused, Simulators, TestSims};

/// What the fake simulators saw, and say.
#[derive(Default)]
struct Sims {
    needs_setup: Mutex<bool>,
    found: Mutex<HashMap<String, Found>>,
    started: Mutex<Vec<(String, String, String)>>,
    stopped: Mutex<Vec<String>>,
}

struct FakeSims(Arc<Sims>);

impl Simulators for FakeSims {
    fn menu_facts(&self) -> SimMenuFacts {
        SimMenuFacts {
            simulators: vec![SimRow {
                id: "s2".into(),
                device: "iPhone 17".into(),
                os: "iOS 26.3".into(),
                running: true,
                owner: "split pane".into(),
            }],
            ..Default::default()
        }
    }
    fn needs_setup(&self) -> bool {
        *self.0.needs_setup.lock().unwrap()
    }
    fn list(&self) -> Result<Vec<Simulator>, String> {
        Ok(Vec::new())
    }
    fn start(&self, project: &str, device: &str, pane: &str) -> Result<Simulator, StartRefused> {
        self.0.started.lock().unwrap().push((project.into(), device.into(), pane.into()));
        use shelbi_state::simulators::{SimDevice, SimPlatform, SimState};
        Ok(Simulator {
            id: "s7".into(),
            project: project.into(),
            machine: "local".into(),
            platform: SimPlatform::Ios,
            device: SimDevice { udid: "U7".into(), name: "iPhone 17".into(), os: "iOS 26.3".into(), ..Default::default() },
            made: None,
            boot: None,
            state: SimState::Starting,
            stopping: false,
            started_by: None,
            started_in: None,
            in_review: false,
            started_at: chrono::Utc::now(),
            launched_at: chrono::Utc::now(),
            relaunches: 0,
        })
    }
    fn find(&self, id: &str) -> Found {
        self.0.found.lock().unwrap().get(id).cloned().unwrap_or_else(|| Found::Gone(format!("{id} has ended.")))
    }
    fn stop(&self, id: &str) -> Result<(), String> {
        self.0.stopped.lock().unwrap().push(id.into());
        Ok(())
    }
    fn open_in_simulator(&self, _: &str) -> Result<(), String> {
        Ok(())
    }
}

/// A host on a socket of its own: it answers the hello with a running
/// iPhone, and keeps what the pane sends.
struct Host {
    _dir: super::Scratch,
    sock: PathBuf,
    heard: Arc<Mutex<Vec<ClientMessage>>>,
    gone: Arc<Mutex<bool>>,
}

fn host() -> Host {
    let dir = super::Scratch::new();
    let sock = dir.0.join("sock");
    let listener = UnixListener::bind(&sock).unwrap();
    let heard = Arc::new(Mutex::new(Vec::new()));
    let gone = Arc::new(Mutex::new(false));
    let (keep, went) = (heard.clone(), gone.clone());
    std::thread::spawn(move || {
        let Ok((mut conn, _)) = listener.accept() else { return };
        let mut buf = Vec::new();
        let mut more = [0u8; 4096];
        loop {
            let n = match conn.read(&mut more) {
                Ok(0) | Err(_) => break,
                Ok(n) => n,
            };
            buf.extend_from_slice(&more[..n]);
            while let Ok(Some((frame, taken))) = decode(&buf) {
                buf.drain(..taken);
                let Some(SimFrame::Client(message)) = frame else { continue };
                if matches!(message, ClientMessage::Hello { .. }) {
                    let status = SimStatus {
                        id: "s2".into(),
                        device: "iPhone 17".into(),
                        os: "iOS 26.3".into(),
                        phase: SimPhase::Running,
                        screen: Some(SimScreen { width: 402.0, height: 874.0, scale: 3.0, turn: 0 }),
                        view: Can { video: true, input: true, why: None },
                        ..Default::default()
                    };
                    let hello = SimFrame::Host(HostMessage::Hello { version: 1, status });
                    let _ = conn.write_all(&hello.encode().unwrap());
                }
                if let ClientMessage::Input { seq, .. } = &message {
                    let done = SimFrame::Host(HostMessage::Done { seq: *seq, skipped: String::new() });
                    let _ = conn.write_all(&done.encode().unwrap());
                }
                keep.lock().unwrap().push(message);
            }
        }
        *went.lock().unwrap() = true;
    });
    Host { _dir: dir, sock, heard, gone }
}

fn setup_sims(cx: &mut TestAppContext) -> (Fixture, WindowHandle<ShelbiWindow>, Arc<Sims>) {
    let sims = Arc::new(Sims::default());
    cx.update(|cx| cx.set_global(TestSims(Arc::new(FakeSims(sims.clone())))));
    let (f, h, _) = setup(cx);
    (f, h, sims)
}

/// Run until `done` holds: the link's threads are real ones.
fn until(cx: &mut TestAppContext, h: WindowHandle<ShelbiWindow>, what: &str, mut done: impl FnMut(&mut TestAppContext) -> bool) {
    for _ in 0..300 {
        cx.executor().advance_clock(crate::views::sim_view::TEST_LOOK);
        cx.run_until_parked();
        draw(cx, h);
        if done(cx) {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("never: {what}");
}

fn sim_of(cx: &mut TestAppContext, h: WindowHandle<ShelbiWindow>, id: &PaneId) -> Option<shelbi_app::panes::SimPane> {
    match layout(cx, h).pane(id) {
        Some(PaneContent::Simulator(sim)) => Some(sim.clone()),
        _ => None,
    }
}

/// Split, and the new pane's load menu.
fn split_for_sim(cx: &mut TestAppContext, h: WindowHandle<ShelbiWindow>) -> PaneId {
    chord(cx, h, PaneCommand::SplitRight);
    assert!(menu_open(cx, h), "the split opens the load menu");
    focused(cx, h)
}

fn pick(cx: &mut TestAppContext, h: WindowHandle<ShelbiWindow>, choice: SimChoice) {
    update(cx, h, |w, window, cx| w.apply_overlay_event(OverlayEvent::OpenSimulator(choice), window, cx));
    draw(cx, h);
}

fn running_s2() -> SimChoice {
    SimChoice::Open { id: "s2".into(), device: "iPhone 17".into(), os: "iOS 26.3".into() }
}

#[gpui::test]
fn the_load_menu_offers_simulators_and_a_pick_shows_one_live(cx: &mut TestAppContext) {
    let (_f, h, sims) = setup_sims(cx);
    let host = host();
    sims.found.lock().unwrap().insert("s2".into(), Found::Here { sock: host.sock.clone() });
    let id = split_for_sim(cx, h);
    let labels = read(cx, h, |w, _| match &w.overlay {
        Some(ActiveOverlay::Palette { palette, .. }) => {
            palette.menu_view().unwrap().rows.iter().map(|r| r.label.clone()).collect::<Vec<_>>()
        }
        _ => Vec::new(),
    });
    assert!(labels.iter().any(|l| l == shelbi_app::panes::sim_menu::SIMULATOR), "{labels:?}");
    pick(cx, h, running_s2());
    assert_eq!(sim_of(cx, h, &id).map(|s| s.id), Some("s2".into()));
    // Drawn, it watches.
    let heard = host.heard.clone();
    until(cx, h, "the pane watches", |_| heard.lock().unwrap().iter().any(|m| matches!(m, ClientMessage::Watch { .. })));
    assert!(matches!(heard.lock().unwrap()[0], ClientMessage::Hello { .. }));
    // Its header's Home reaches the device.
    let home = leak(format!("sim-home-{id}"));
    let at = bounds_in(cx, h, home).expect("Home is drawn").center();
    vcx(cx, h).simulate_click(at, Modifiers::none());
    until(cx, h, "Home is pressed", |_| {
        heard.lock().unwrap().iter().any(|m| matches!(m, ClientMessage::Input { input: SimInput::Button { button: SimButton::Home }, .. }))
    });
    // Closing the pane lets go of the link and leaves the simulator running.
    update(cx, h, |w, window, cx| {
        let at = w.pane_home().unwrap();
        w.pane_close(&at, &id, window, cx)
    });
    let gone = host.gone.clone();
    until(cx, h, "the link closes", |_| *gone.lock().unwrap());
    assert!(sims.stopped.lock().unwrap().is_empty(), "closing doesn't stop it");
}

#[gpui::test]
fn starting_one_shows_it_starting_then_the_simulator_it_made(cx: &mut TestAppContext) {
    let (_f, h, sims) = setup_sims(cx);
    let host = host();
    sims.found.lock().unwrap().insert("s7".into(), Found::Here { sock: host.sock.clone() });
    let id = split_for_sim(cx, h);
    pick(cx, h, SimChoice::Start { start: "iPhone 17 (iOS 26.3)".into(), device: "iPhone 17".into(), os: "iOS 26.3".into() });
    until(cx, h, "it started", |cx| sim_of(cx, h, &id).is_some_and(|s| s.id == "s7"));
    let started = sims.started.lock().unwrap().clone();
    assert_eq!(started, [("alpha".to_string(), "iPhone 17 (iOS 26.3)".to_string(), id.to_string())]);
    let heard = host.heard.clone();
    until(cx, h, "the pane links", |_| !heard.lock().unwrap().is_empty());
}

#[gpui::test]
fn with_simulators_not_set_up_setup_opens_first_then_the_pick_carries_on(cx: &mut TestAppContext) {
    let (_f, h, sims) = setup_sims(cx);
    *sims.needs_setup.lock().unwrap() = true;
    let host = host();
    sims.found.lock().unwrap().insert("s2".into(), Found::Here { sock: host.sock.clone() });
    let id = split_for_sim(cx, h);
    pick(cx, h, running_s2());
    let dialog = read(cx, h, |w, _| w.sim_setup_dialog()).expect("setup opens instead");
    assert_eq!(sim_of(cx, h, &id), None, "the pane waits, choosing");
    // Saved: the pick carries on.
    *sims.needs_setup.lock().unwrap() = false;
    update(cx, h, |_, _, cx| dialog.update(cx, |_, cx| cx.emit(crate::views::sim_setup::SimSetupEvent::Closed(Some(2)))));
    draw(cx, h);
    assert_eq!(sim_of(cx, h, &id).map(|s| s.id), Some("s2".into()));
}

#[gpui::test]
fn a_simulator_that_ended_says_so_and_offers_start_again(cx: &mut TestAppContext) {
    let (_f, h, sims) = setup_sims(cx);
    let id = split_for_sim(cx, h);
    // Not in the store: it ended while the app was away.
    pick(cx, h, running_s2());
    // Its buttons are the simulator's.
    let ended = "sim-start-again-s2";
    until(cx, h, "the ended card", |cx| bounds_in(cx, h, ended).is_some());
    let host = host();
    sims.found.lock().unwrap().insert("s7".into(), Found::Here { sock: host.sock.clone() });
    let at = bounds_in(cx, h, ended).unwrap().center();
    vcx(cx, h).simulate_click(at, Modifiers::none());
    until(cx, h, "a new one", |cx| sim_of(cx, h, &id).is_some_and(|s| s.id == "s7"));
    assert_eq!(sims.started.lock().unwrap()[0].1, "iPhone 17 (iOS 26.3)", "the same device again");
}

#[gpui::test]
fn simulators_stop_stops_it(cx: &mut TestAppContext) {
    let (_f, h, sims) = setup_sims(cx);
    update(cx, h, |w, window, cx| w.apply_overlay_event(OverlayEvent::StopSimulator("s2".into()), window, cx));
    until(cx, h, "it stops", |_| !sims.stopped.lock().unwrap().is_empty());
    assert_eq!(*sims.stopped.lock().unwrap(), ["s2"]);
}
