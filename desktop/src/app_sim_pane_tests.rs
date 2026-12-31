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
use gpui::size;
use shelbi_app::panes::pages::Page;
use shelbi_app::refresh::Snapshot;
use shelbi_state::awareness::JobPlace;
use shelbi_state::simulators::Simulator;

use super::*;
use crate::sims::{Found, Listed, StartRefused, Simulators, TestSims};
use shelbi_app::sim_remote::{SimOn, SimRef};

/// In a remote project's window (`sim-remote-window`).
#[path = "app_far_sim_tests.rs"]
mod remote_window;

/// What the fake simulators saw, and say.
#[derive(Default)]
struct Sims {
    needs_setup: Mutex<bool>,
    found: Mutex<HashMap<String, Found>>,
    started: Mutex<Vec<(String, String, String)>>,
    stopped: Mutex<Vec<String>>,
    /// Each pill given: the simulator, where, and the panes known then.
    pills: Mutex<Vec<(String, JobPlace, Vec<String>)>>,
    screenshots: Mutex<Vec<String>>,
    /// Where one on another machine is reached: its host's socket, as the
    /// relay would bridge it. `None`: the machine can't be reached now.
    far: Mutex<Option<PathBuf>>,
}

/// A place as the fakes record it.
fn said(place: &JobPlace) -> String {
    match place {
        JobPlace::Orchestrator => "orchestrator".into(),
        JobPlace::Pane(pane) => pane.clone(),
    }
}

struct FakeSims(Arc<Sims>);

impl Simulators for FakeSims {
    fn menu_facts(&self, _: &SimOn) -> SimMenuFacts {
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
    fn needs_setup(&self, _: &SimOn) -> bool {
        *self.0.needs_setup.lock().unwrap()
    }
    fn list(&self, _: &str) -> Result<Listed, String> {
        Ok(Default::default())
    }
    fn start(&self, on: &SimOn, device: &str, place: JobPlace) -> Result<Simulator, StartRefused> {
        let project = on.project.as_str();
        self.0.started.lock().unwrap().push((project.into(), device.into(), said(&place)));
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
    fn find(&self, sim: &SimRef) -> Found {
        let key = sim.key();
        self.0.found.lock().unwrap().get(&key).cloned().unwrap_or_else(|| Found::Gone(format!("{key} has ended.")))
    }
    fn stop(&self, sim: &SimRef) -> Result<(), String> {
        self.0.stopped.lock().unwrap().push(sim.key());
        Ok(())
    }
    fn open_in_simulator(&self, _: &SimRef) -> Result<(), String> {
        Ok(())
    }
    fn pill_on(&self, sim: &SimRef, place: JobPlace, known: Vec<String>) -> Result<(), String> {
        self.0.pills.lock().unwrap().push((sim.key(), place, known));
        Ok(())
    }
    fn attach(&self, sim: &SimRef) -> Result<Box<dyn shelbi_client::Transport>, crate::sims::AttachFailed> {
        use crate::sims::AttachFailed;
        let Some(sock) = self.0.far.lock().unwrap().clone() else {
            return Err(AttachFailed::Unreachable(format!("{} isn't answering", sim.on.machine.clone().unwrap_or_default())));
        };
        let stream = std::os::unix::net::UnixStream::connect(sock).map_err(|e| AttachFailed::Unreachable(e.to_string()))?;
        Ok(Box::new(shelbi_client::LocalTransport(stream)))
    }
    fn screenshot(&self, sim: &SimRef) -> Result<(Vec<u8>, u16), String> {
        self.0.screenshots.lock().unwrap().push(sim.key());
        Err("not in a test".into())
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
    host_sending(Vec::new())
}

/// [`host`], sending `after_hello` once it has said hello.
fn host_sending(after_hello: Vec<SimFrame>) -> Host {
    host_of("iPhone 17", "iOS 26.3", after_hello)
}

/// [`host_sending`], of another device.
fn host_of(device: &'static str, os: &'static str, after_hello: Vec<SimFrame>) -> Host {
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
                        device: device.into(),
                        os: os.into(),
                        phase: SimPhase::Running,
                        screen: Some(SimScreen { width: 402.0, height: 874.0, scale: 3.0, turn: 0 }),
                        view: Can { video: true, input: true, why: None },
                        ..Default::default()
                    };
                    let hello = SimFrame::Host(HostMessage::Hello { version: 1, status });
                    let _ = conn.write_all(&hello.encode().unwrap());
                    for frame in &after_hello {
                        let _ = conn.write_all(&frame.encode().unwrap());
                    }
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
    SimChoice::Open { id: "s2".into(), device: "iPhone 17".into(), os: "iOS 26.3".into(), machine: None }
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
    // Drawn, it watches; where the video can't play it asks for screenshots
    // instead, and never watches.
    let heard = host.heard.clone();
    if crate::views::sim_view::PLAYS_VIDEO {
        until(cx, h, "the pane watches", |_| heard.lock().unwrap().iter().any(|m| matches!(m, ClientMessage::Watch { .. })));
    } else {
        until(cx, h, "the pane asks for a screenshot", |_| {
            heard.lock().unwrap().iter().any(|m| matches!(m, ClientMessage::Screenshot { .. }))
        });
        assert!(!heard.lock().unwrap().iter().any(|m| matches!(m, ClientMessage::Watch { .. })), "no video to watch");
    }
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

/// An Android device's header has Android's own buttons, and its ⋮ menu nothing
/// of Apple's.
#[gpui::test]
fn an_android_pane_has_back_home_and_recents(cx: &mut TestAppContext) {
    let (_f, h, sims) = setup_sims(cx);
    let host = host_of("Medium Phone", "Android 17", Vec::new());
    sims.found.lock().unwrap().insert("s2".into(), Found::Here { sock: host.sock.clone() });
    let id = split_for_sim(cx, h);
    let (device, os) = ("Medium Phone".to_string(), "Android 17".to_string());
    pick(cx, h, SimChoice::Open { id: "s2".into(), device, os, machine: None });
    let view = view_of(cx, h, &id);
    until(cx, h, "it takes input", |cx| read(cx, h, |_, cx| view.read(cx).takes_input()));
    let heard = host.heard.clone();
    let mut last = gpui::px(0.0);
    for (name, wants) in [("back", SimButton::Back), ("home", SimButton::Home), ("recents", SimButton::Recents)] {
        let at = bounds_in(cx, h, leak(format!("sim-{name}-{id}"))).unwrap_or_else(|| panic!("{name} is drawn")).center();
        assert!(at.x > last, "{name} is in its place");
        last = at.x;
        vcx(cx, h).simulate_click(at, Modifiers::none());
        until(cx, h, name, |_| {
            let pressed = |m: &ClientMessage| matches!(m, ClientMessage::Input { input: SimInput::Button { button }, .. } if *button == wants);
            heard.lock().unwrap().iter().any(pressed)
        });
    }
    let menu = leak(format!("pane-more-pane-{id}"));
    let at = bounds_in(cx, h, menu).expect("the ⋮ is drawn").center();
    vcx(cx, h).simulate_click(at, Modifiers::none());
    draw(cx, h);
    assert!(bounds_in(cx, h, "sim-menu-text-size").is_some(), "the menu is open");
    assert!(bounds_in(cx, h, "sim-menu-open-in-simulator").is_none(), "it has no window to open");
}

#[gpui::test]
fn starting_one_shows_it_starting_then_the_simulator_it_made(cx: &mut TestAppContext) {
    let (_f, h, sims) = setup_sims(cx);
    let host = host();
    sims.found.lock().unwrap().insert("s7".into(), Found::Here { sock: host.sock.clone() });
    let id = split_for_sim(cx, h);
    pick(cx, h, SimChoice::Start { start: "iPhone 17 (iOS 26.3)".into(), device: "iPhone 17".into(), os: "iOS 26.3".into(), machine: None });
    until(cx, h, "it started", |cx| sim_of(cx, h, &id).is_some_and(|s| s.id == "s7"));
    let started = sims.started.lock().unwrap().clone();
    // Its pill goes on the pane it was split from: the page's own.
    let from = read(cx, h, |w, _| w.shown_panes().unwrap().layout.main_pane().cloned()).unwrap();
    let page = read(cx, h, |w, _| w.pane_home().unwrap().page.unwrap());
    let place = if page == Page::Orchestrator { "orchestrator".to_string() } else { from.to_string() };
    assert_eq!(started, [("alpha".to_string(), "iPhone 17 (iOS 26.3)".to_string(), place)]);
    assert_ne!(started[0].2, id.to_string(), "never on its own pane, which may close");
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

/// The view of pane `id`.
fn view_of(cx: &mut TestAppContext, h: WindowHandle<ShelbiWindow>, id: &PaneId) -> gpui::Entity<crate::views::sim_view::SimView> {
    read(cx, h, |w, _| w.panes.values().find_map(|set| set.sims.get(id)).map(|p| p.view.clone())).expect("a simulator pane")
}

/// A screenshot-only view (an unsupported Xcode, or no video here) draws its
/// picture where the video would be, in a pane that isn't the window's top
/// left.
#[gpui::test]
fn a_screenshot_picture_is_drawn_where_the_video_would_be(cx: &mut TestAppContext) {
    let (_f, h, sims) = setup_sims(cx);
    let mut png = std::io::Cursor::new(Vec::new());
    image::RgbaImage::new(402, 874).write_to(&mut png, image::ImageFormat::Png).unwrap();
    let shown = SimFrame::Image(shelbi_proto::sim::Image { seq: 0, png: png.into_inner() });
    let host = host_sending(vec![shown]);
    sims.found.lock().unwrap().insert("s2".into(), Found::Here { sock: host.sock.clone() });
    let id = split_for_sim(cx, h);
    pick(cx, h, running_s2());
    until(cx, h, "the picture is drawn", |cx| bounds_in(cx, h, "sim-still-s2").is_some());
    draw(cx, h);
    let view = view_of(cx, h, &id);
    let at = read(cx, h, |_, cx| view.read(cx).picture_at()).expect("placed");
    assert!(at.x > 100.0, "the pane is on the right: {at:?}");
    let still = bounds_in(cx, h, "sim-still-s2").unwrap();
    let (x, y) = (still.origin.x.as_f32() as f64, still.origin.y.as_f32() as f64);
    assert!((x - at.x).abs() < 1.0 && (y - at.y).abs() < 1.0, "drawn at ({x}, {y}), the video's place is {at:?}");
}

/// Start Again drops the old link: what it says as it goes is the old
/// simulator's, and the pane waits on for the new one.
#[gpui::test]
fn start_again_isnt_ended_by_the_old_links_last_words(cx: &mut TestAppContext) {
    use shelbi_app::sim_pane::Phase;
    let (_f, h, sims) = setup_sims(cx);
    let host = host();
    sims.found.lock().unwrap().insert("s2".into(), Found::Here { sock: host.sock.clone() });
    let id = split_for_sim(cx, h);
    pick(cx, h, running_s2());
    until(cx, h, "it runs", |cx| phase_of(cx, h, &id) == Some(Phase::Running));
    let pane = sim_of(cx, h, &id).unwrap();
    let view = view_of(cx, h, &id);
    update(cx, h, |_, _, cx| view.update(cx, |v, cx| v.wait_for_start(shelbi_app::panes::SimPane { id: String::new(), ..pane }, cx)));
    let gone = host.gone.clone();
    until(cx, h, "the old link closes", |_| *gone.lock().unwrap());
    for _ in 0..20 {
        cx.executor().advance_clock(crate::views::sim_view::TEST_LOOK);
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(phase_of(cx, h, &id), Some(Phase::Starting));
}

#[gpui::test]
fn simulators_stop_stops_it(cx: &mut TestAppContext) {
    let (_f, h, sims) = setup_sims(cx);
    update(cx, h, |w, window, cx| w.apply_overlay_event(OverlayEvent::StopSimulator(SimOn::new("demo", None).sim("s2")), window, cx));
    until(cx, h, "it stops", |_| !sims.stopped.lock().unwrap().is_empty());
    assert_eq!(*sims.stopped.lock().unwrap(), ["s2"]);
}

// ----- on another machine (`sim-relay`) ----------------------------------------

/// A host on another machine, as its relay bridges it: it takes connection
/// after connection, says hello on each, and can drop them all, as a lost SSH
/// connection would.
struct FarHost {
    _dir: super::Scratch,
    sock: PathBuf,
    hellos: Arc<Mutex<usize>>,
    open: Arc<Mutex<Vec<std::os::unix::net::UnixStream>>>,
}

impl FarHost {
    fn new() -> Self {
        let dir = super::Scratch::new();
        let sock = dir.0.join("far-sock");
        let listener = UnixListener::bind(&sock).unwrap();
        let (hellos, open) = (Arc::new(Mutex::new(0)), Arc::new(Mutex::new(Vec::new())));
        let (count, keep) = (hellos.clone(), open.clone());
        std::thread::spawn(move || {
            for conn in listener.incoming() {
                let Ok(mut conn) = conn else { return };
                keep.lock().unwrap().push(conn.try_clone().unwrap());
                let count = count.clone();
                std::thread::spawn(move || {
                    let (mut buf, mut more) = (Vec::new(), [0u8; 4096]);
                    loop {
                        let n = match conn.read(&mut more) {
                            Ok(0) | Err(_) => return,
                            Ok(n) => n,
                        };
                        buf.extend_from_slice(&more[..n]);
                        while let Ok(Some((frame, taken))) = decode(&buf) {
                            buf.drain(..taken);
                            if let Some(SimFrame::Client(ClientMessage::Hello { .. })) = frame {
                                *count.lock().unwrap() += 1;
                                let status = SimStatus {
                                    id: "s2".into(),
                                    device: "iPhone 17".into(),
                                    phase: SimPhase::Running,
                                    screen: Some(SimScreen { width: 402.0, height: 874.0, scale: 3.0, turn: 0 }),
                                    view: Can { video: true, input: true, why: None },
                                    ..Default::default()
                                };
                                let hello = SimFrame::Host(HostMessage::Hello { version: 1, status });
                                let _ = conn.write_all(&hello.encode().unwrap());
                            }
                        }
                    }
                });
            }
        });
        FarHost { _dir: dir, sock, hellos, open }
    }

    /// The connection drops.
    fn drop_all(&self) {
        for conn in self.open.lock().unwrap().drain(..) {
            let _ = conn.shutdown(std::net::Shutdown::Both);
        }
    }
}

fn phase_of(cx: &mut TestAppContext, h: WindowHandle<ShelbiWindow>, id: &PaneId) -> Option<shelbi_app::sim_pane::Phase> {
    read(cx, h, |w, cx| {
        let view = w.panes.values().find_map(|set| set.sims.get(id)).map(|p| p.view.clone())?;
        Some(view.read(cx).phase().clone())
    })
}

#[gpui::test]
fn one_on_another_machine_reconnects_after_a_drop_without_restarting(cx: &mut TestAppContext) {
    use shelbi_app::sim_pane::Phase;
    let (_f, h, sims) = setup_sims(cx);
    let far = FarHost::new();
    sims.found.lock().unwrap().insert("mac2:s2".into(), Found::There);
    *sims.far.lock().unwrap() = Some(far.sock.clone());
    let id = split_for_sim(cx, h);
    let open = SimChoice::Open { id: "s2".into(), device: "iPhone 17".into(), os: "iOS 26.3".into(), machine: Some("mac2".into()) };
    pick(cx, h, open);
    let pane = sim_of(cx, h, &id).unwrap();
    assert_eq!((pane.machine.as_deref(), pane.key()), (Some("mac2"), "mac2:s2".to_string()));
    let hellos = far.hellos.clone();
    until(cx, h, "it runs", |cx| *hellos.lock().unwrap() == 1 && phase_of(cx, h, &id) == Some(Phase::Running));
    // The connection drops, and the machine can't be reached for a while.
    *sims.far.lock().unwrap() = None;
    far.drop_all();
    until(cx, h, "it reconnects", |cx| phase_of(cx, h, &id) == Some(Phase::Reconnecting("Reconnecting to mac2\u{2026}".into())));
    // Restored: the picture comes back from the same simulator.
    *sims.far.lock().unwrap() = Some(far.sock.clone());
    for _ in 0..3 {
        cx.executor().advance_clock(Duration::from_secs(2));
    }
    until(cx, h, "it is back", |cx| *hellos.lock().unwrap() == 2 && phase_of(cx, h, &id) == Some(Phase::Running));
    assert!(sims.started.lock().unwrap().is_empty() && sims.stopped.lock().unwrap().is_empty(), "the simulator runs on");
}

/// Stopped from its pane, one on another machine has ended when its host lets
/// go, as a local one has: no reconnecting to a simulator that is gone.
#[gpui::test]
fn one_on_another_machine_that_was_stopped_ends_and_offers_start_again(cx: &mut TestAppContext) {
    use shelbi_app::sim_pane::Phase;
    let (_f, h, sims) = setup_sims(cx);
    let far = FarHost::new();
    sims.found.lock().unwrap().insert("mac2:s2".into(), Found::There);
    *sims.far.lock().unwrap() = Some(far.sock.clone());
    let id = split_for_sim(cx, h);
    let open = SimChoice::Open { id: "s2".into(), device: "iPhone 17".into(), os: "iOS 26.3".into(), machine: Some("mac2".into()) };
    pick(cx, h, open);
    until(cx, h, "it runs", |cx| phase_of(cx, h, &id) == Some(Phase::Running));
    let view = view_of(cx, h, &id);
    update(cx, h, |_, _, cx| view.update(cx, |v, cx| v.stop(cx)));
    until(cx, h, "it is asked to stop", |_| *sims.stopped.lock().unwrap() == ["mac2:s2"]);
    assert_eq!(phase_of(cx, h, &id), Some(Phase::Stopping));
    // Its host ends, and the relay's stream with it.
    far.drop_all();
    until(cx, h, "it has ended", |cx| matches!(phase_of(cx, h, &id), Some(Phase::Ended(_))));
    until(cx, h, "Start Again", |cx| bounds_in(cx, h, "sim-start-again-s2").is_some());
    assert!(bounds_in(cx, h, "sim-close-s2").is_some(), "and Close Pane");
}

// ----- pills (`sim-pills`) -----------------------------------------------------

/// Simulator `id`, an iPhone 17, its pill on `place`.
fn pill_sim(id: &str, place: JobPlace, state: shelbi_state::simulators::SimState) -> shelbi_app::view::RunningSim {
    shelbi_app::view::RunningSim {
        machine: None,
        id: id.into(),
        device: "iPhone 17".into(),
        os: "iOS 26.3".into(),
        state,
        started_by: None,
        started_in: Some(place),
    }
}

fn running_pill(id: &str) -> shelbi_app::view::RunningSim {
    pill_sim(id, JobPlace::Orchestrator, shelbi_state::simulators::SimState::Running)
}

/// The hub's next sidebar has `sims` running.
fn sims_running(cx: &mut TestAppContext, h: WindowHandle<ShelbiWindow>, sims: &[shelbi_app::view::RunningSim]) {
    update(cx, h, |w, window, cx| {
        let mut model = w.model.clone();
        model.running_sims = sims.to_vec();
        w.apply_feed(FeedEvent::Snapshot(Box::new(Snapshot { sidebar: Some(model), ..Default::default() })), window, cx);
    });
    draw(cx, h);
}

fn pill_drawn(cx: &mut TestAppContext, h: WindowHandle<ShelbiWindow>, id: &str) -> bool {
    bounds_in(cx, h, leak(format!("sim-pill-{id}"))).is_some()
}

fn click_on(cx: &mut TestAppContext, h: WindowHandle<ShelbiWindow>, selector: &str) {
    let at = bounds_in(cx, h, leak(selector.to_string())).unwrap_or_else(|| panic!("{selector} is drawn")).center();
    vcx(cx, h).simulate_click(at, Modifiers::none());
    cx.run_until_parked();
    draw(cx, h);
    draw(cx, h);
}

fn right_click_on(cx: &mut TestAppContext, h: WindowHandle<ShelbiWindow>, selector: &str) {
    let at = bounds_in(cx, h, leak(selector.to_string())).unwrap_or_else(|| panic!("{selector} is drawn")).center();
    let mut v = vcx(cx, h);
    v.simulate_mouse_down(at, MouseButton::Right, Modifiers::none());
    v.simulate_mouse_up(at, MouseButton::Right, Modifiers::none());
    cx.run_until_parked();
    draw(cx, h);
}

fn toast_of(cx: &mut TestAppContext, h: WindowHandle<ShelbiWindow>) -> Option<String> {
    read(cx, h, |w, cx| w.toast_showing(cx).map(|t| t.text))
}

/// Show the Orchestrator's page, whose own pane the pills here are on.
fn on_orchestrator(cx: &mut TestAppContext, h: WindowHandle<ShelbiWindow>) {
    update(cx, h, |w, window, cx| w.perform(HostCall::ShowView(View::Session("orch".into())), window, cx));
    draw(cx, h);
    draw(cx, h);
    assert_eq!(read(cx, h, |w, _| w.pane_home().unwrap().page), Some(Page::Orchestrator));
}

/// The pane showing simulator `id`.
fn showing(cx: &mut TestAppContext, h: WindowHandle<ShelbiWindow>, id: &str) -> Option<PaneId> {
    shelbi_app::panes::sim_pills::showing(&layout(cx, h), id)
}

#[gpui::test]
fn a_pill_opens_its_simulator_right_of_its_pane_then_focuses_it(cx: &mut TestAppContext) {
    let (_f, h, sims) = setup_sims(cx);
    let host = host();
    sims.found.lock().unwrap().insert("s3".into(), Found::Here { sock: host.sock.clone() });
    on_orchestrator(cx, h);
    sims_running(cx, h, &[running_pill("s3")]);
    assert!(pill_drawn(cx, h, "s3"), "the orchestrator's simulator is on its pane");

    click_on(cx, h, "sim-pill-s3");
    until(cx, h, "it opens", |cx| showing(cx, h, "s3").is_some());
    let main = main_id(cx, h);
    let pane = showing(cx, h, "s3").unwrap();
    assert_eq!(layout(cx, h).leaves(), [main.clone(), pane.clone()], "on the right of its pane");
    assert_eq!(focused(cx, h), pane);
    assert!(sims.pills.lock().unwrap().is_empty(), "it has its pill already");

    // Open already: its pane takes the focus, and nothing more opens.
    update(cx, h, |w, _, cx| {
        w.shown_panes_mut().unwrap().layout.focus_pane(&main);
        cx.notify();
    });
    draw(cx, h);
    click_on(cx, h, "sim-pill-s3");
    assert_eq!(layout(cx, h).len(), 2);
    assert_eq!(focused(cx, h), pane);

    // Closing its pane leaves the pill.
    update(cx, h, |w, window, cx| {
        let at = w.pane_home().unwrap();
        w.pane_close(&at, &pane, window, cx)
    });
    draw(cx, h);
    assert!(showing(cx, h, "s3").is_none());
    assert!(pill_drawn(cx, h, "s3"), "the pill stays");
    assert!(sims.stopped.lock().unwrap().is_empty(), "and so does the simulator");
}

#[gpui::test]
fn a_pill_in_a_split_pane_opens_beside_that_pane(cx: &mut TestAppContext) {
    let (_f, h, sims) = setup_sims(cx);
    let host = host();
    sims.found.lock().unwrap().insert("s3".into(), Found::Here { sock: host.sock.clone() });
    let shell = split_with(cx, h, PaneCommand::SplitRight, LaunchKind::Shell);
    let main = main_id(cx, h);
    update(cx, h, |w, _, cx| {
        w.shown_panes_mut().unwrap().layout.focus_pane(&main);
        cx.notify();
    });
    let place = JobPlace::Pane(shell.to_string());
    sims_running(cx, h, &[pill_sim("s3", place, shelbi_state::simulators::SimState::Running)]);
    assert!(bounds_in(cx, h, "job-pills").is_none(), "not the main pane's");
    assert!(bounds_in(cx, h, leak(format!("job-pills-{shell}"))).is_some(), "the shell's");
    click_on(cx, h, "sim-pill-s3");
    until(cx, h, "it opens", |cx| showing(cx, h, "s3").is_some());
    let pane = showing(cx, h, "s3").unwrap();
    assert_eq!(layout(cx, h).leaves(), [main, shell, pane], "right of the shell, though the main pane had focus");
}

#[gpui::test]
fn with_no_room_a_pill_says_so_and_nothing_else_changes(cx: &mut TestAppContext) {
    let (_f, h, sims) = setup_sims(cx);
    on_orchestrator(cx, h);
    vcx(cx, h).simulate_resize(size(px(700.0), px(600.0)));
    draw(cx, h);
    sims_running(cx, h, &[running_pill("s3")]);
    assert_eq!(layout(cx, h).len(), 1);
    click_on(cx, h, "sim-pill-s3");
    assert_eq!(toast_of(cx, h).as_deref(), Some("No room to split: make the window bigger or close a pane"));
    // Still the main pane alone, with the focus.
    let after = layout(cx, h);
    assert_eq!(after.len(), 1);
    assert_eq!(Some(after.focused()), after.main_pane());
    assert!(read(cx, h, |w, _| w.sim_waiting_split.is_none()), "a later split opens no simulator");
    assert!(sims.started.lock().unwrap().is_empty());
}

#[gpui::test]
fn a_failed_pill_says_why_and_its_menu_only_stops_it(cx: &mut TestAppContext) {
    use shelbi_state::simulators::SimState;
    let (_f, h, sims) = setup_sims(cx);
    on_orchestrator(cx, h);
    let failed = SimState::Failed { reason: "the device didn't boot".into() };
    sims_running(cx, h, &[pill_sim("s4", JobPlace::Orchestrator, failed), pill_sim("s5", JobPlace::Orchestrator, SimState::Starting)]);
    click_on(cx, h, "sim-pill-s4");
    assert_eq!(
        toast_of(cx, h).as_deref(),
        Some("iPhone 17 (s4) failed: the device didn't boot. Stop it to clear it away.")
    );
    assert_eq!(layout(cx, h).len(), 1, "nothing opens");

    right_click_on(cx, h, "sim-pill-s4");
    assert!(bounds_in(cx, h, crate::views::sim_pill_menu::MENU).is_some(), "its menu opens");
    // Open and Take Screenshot are dimmed: a click on them does nothing.
    click_on(cx, h, "sim-pill-menu-open");
    assert_eq!(layout(cx, h).len(), 1);
    click_on(cx, h, "sim-pill-menu-stop");
    until(cx, h, "it stops", |_| !sims.stopped.lock().unwrap().is_empty());
    assert_eq!(*sims.stopped.lock().unwrap(), ["s4"]);
    assert!(!pill_drawn(cx, h, "s4"), "stopped, its pill goes");
    assert!(pill_drawn(cx, h, "s5"), "the other stays");
}

#[gpui::test]
fn the_menu_takes_a_screenshot_without_opening_it_and_esc_closes_it(cx: &mut TestAppContext) {
    let (_f, h, sims) = setup_sims(cx);
    on_orchestrator(cx, h);
    sims_running(cx, h, &[running_pill("s3")]);
    right_click_on(cx, h, "sim-pill-s3");
    keys(cx, h, "escape");
    assert!(bounds_in(cx, h, crate::views::sim_pill_menu::MENU).is_none(), "Esc closes it");
    right_click_on(cx, h, "sim-pill-s3");
    click_on(cx, h, "sim-pill-menu-screenshot");
    until(cx, h, "it asks for one", |_| !sims.screenshots.lock().unwrap().is_empty());
    until(cx, h, "the toast says why not", |cx| toast_of(cx, h).is_some());
    assert_eq!(toast_of(cx, h).as_deref(), Some("Couldn't take a screenshot of iPhone 17: not in a test"));
    assert_eq!(layout(cx, h).len(), 1, "nothing opens");
}

/// One opened by hand takes the pane it was opened from, if it has no pill.
#[gpui::test]
fn a_simulator_opened_by_hand_gets_its_pill_where_it_was_opened_from(cx: &mut TestAppContext) {
    let (_f, h, sims) = setup_sims(cx);
    let host = host();
    sims.found.lock().unwrap().insert("s2".into(), Found::Here { sock: host.sock.clone() });
    on_orchestrator(cx, h);
    let id = split_for_sim(cx, h);
    pick(cx, h, running_s2());
    until(cx, h, "its pill is asked for", |_| !sims.pills.lock().unwrap().is_empty());
    let (sim, place, known) = sims.pills.lock().unwrap()[0].clone();
    assert_eq!((sim.as_str(), place), ("s2", JobPlace::Orchestrator), "the Orchestrator's own pane");
    let main = main_id(cx, h);
    assert!(known.contains(&main.to_string()) && known.contains(&id.to_string()), "{known:?}");
}
