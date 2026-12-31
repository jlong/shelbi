//! Simulators in a remote project's window (`sim-remote-window`): pills from
//! the host's sidebar, panes over the window's own link, and start, stop and
//! screenshot from its menus.
//!
//! The host's relay, store and answers are the real ones
//! ([`FarSims::Real`]). Only its devices aren't: [`Devices`] stands in for
//! `shelbi-sim`, listing two devices and running each simulator the store has
//! as a host in this process, on the store's own lock and socket.

use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicBool, Ordering};

use shelbi_app::sim_pane::Phase;
use shelbi_proto::sim::{SimFrame, TouchPhase};
use shelbi_state::simulators::{
    self as store, ListedDevice, SimDevice, SimInventory, SimPaths, SimPlatform, SimState, SimSupport, SupportLevel,
};

use super::*;
use crate::remote_fixture::{FarHost, FarSims, PROJECT};
use crate::views::sim_view::TEST_SHOTS;

/// The host's jobs, from their pills (`job-pill-panel`).
#[path = "app_far_job_tests.rs"]
mod jobs;

const IPHONE: (&str, &str) = ("iPhone 17", "iOS 26.3");
const PHONE: (&str, &str) = ("Medium Phone", "Android 17");

/// What each simulator's host heard, by its id.
type HeardBy = Arc<Mutex<HashMap<String, Vec<ClientMessage>>>>;

/// The far machine's devices, for as long as this lives.
struct Devices {
    heard: HeardBy,
    done: Arc<AtomicBool>,
    looking: Option<std::thread::JoinHandle<()>>,
    shots: super::super::Scratch,
}

impl Devices {
    /// Set up there for `limit` at once, with an iPhone and an Android phone.
    fn new(limit: u32) -> Devices {
        let shots = super::super::Scratch::new();
        std::fs::create_dir_all(&shots.0).unwrap();
        TEST_SHOTS.with(|dir| *dir.borrow_mut() = Some(shots.0.clone()));
        let mut config = shelbi_state::load_user_config().unwrap();
        config.simulators.limit = Some(limit);
        shelbi_state::save_user_config(&config).unwrap();

        let device = |platform, (name, os): (&str, &str), udid: &str| ListedDevice {
            platform,
            device: SimDevice { udid: udid.into(), name: name.into(), os: os.into(), ..Default::default() },
            in_use: false,
            copy_only: false,
        };
        let support = |platform| SimSupport { platform, level: SupportLevel::Live, tools: None, why: None, wants_companion: false, wants_tools: false };
        let inventory = SimInventory {
            devices: vec![device(SimPlatform::Ios, IPHONE, "U-ios"), device(SimPlatform::Android, PHONE, "U-android")],
            support: vec![support(SimPlatform::Ios), support(SimPlatform::Android)],
            ..Default::default()
        };
        // `shelbi-sim devices` prints them; `shelbi-sim host s1` leaves the
        // host to the thread below.
        let list = shots.0.join("devices.json");
        std::fs::write(&list, serde_json::to_vec(&inventory).unwrap()).unwrap();
        let program = shots.0.join("shelbi-sim");
        let script = format!("#!/bin/sh\n[ \"$1\" = devices ] && exec cat '{}'\nexit 0\n", list.display());
        shelbi_state::atomic_write(&program, script.as_bytes()).unwrap();
        std::fs::set_permissions(&program, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        // The far host's fixture holds the lock over the environment.
        std::env::set_var(shelbi_orchestrator::simulators::PROGRAM_ENV, &program);

        let (heard, done) = (HeardBy::default(), Arc::new(AtomicBool::new(false)));
        let looking = std::thread::spawn({
            let (heard, done) = (heard.clone(), done.clone());
            move || run_hosts(&heard, &done)
        });
        Devices { heard, done, looking: Some(looking), shots }
    }

    fn heard(&self, id: &str, what: impl Fn(&ClientMessage) -> bool) -> bool {
        self.heard.lock().unwrap().get(id).is_some_and(|all| all.iter().any(what))
    }

    fn input(&self, id: &str, what: impl Fn(&SimInput) -> bool) -> bool {
        self.heard(id, |m| matches!(m, ClientMessage::Input { input, .. } if what(input)))
    }

    /// How many times `id`'s host was greeted: once per connection.
    fn hellos(&self, id: &str) -> usize {
        let heard = self.heard.lock().unwrap();
        heard.get(id).map_or(0, |all| all.iter().filter(|m| matches!(m, ClientMessage::Hello { .. })).count())
    }

    /// The pictures saved here.
    fn saved(&self) -> Vec<String> {
        let files = std::fs::read_dir(&self.shots.0).unwrap().flatten();
        files.map(|f| f.file_name().to_string_lossy().into_owned()).filter(|n| n.ends_with(".png")).collect()
    }
}

impl Drop for Devices {
    fn drop(&mut self) {
        self.done.store(true, Ordering::SeqCst);
        let _ = self.looking.take().unwrap().join();
        std::env::remove_var(shelbi_orchestrator::simulators::PROGRAM_ENV);
        TEST_SHOTS.with(|dir| *dir.borrow_mut() = None);
    }
}

/// A host up now: its lock, and its open connections.
struct Up {
    _lock: std::fs::File,
    open: Arc<Mutex<Vec<UnixStream>>>,
}

/// Run a host for each simulator the store has until `done`, as `shelbi-sim`
/// does: up, it says it runs; marked to stop, it takes itself off the list.
fn run_hosts(heard: &HeardBy, done: &AtomicBool) {
    let mut up: HashMap<String, Up> = HashMap::new();
    let end = |id: &str, up: &mut HashMap<String, Up>| {
        let host = up.remove(id).unwrap();
        for conn in host.open.lock().unwrap().drain(..) {
            let _ = conn.shutdown(std::net::Shutdown::Both);
        }
    };
    while !done.load(Ordering::SeqCst) {
        for sim in store::read_simulators().map(|s| s.simulators).unwrap_or_default() {
            if sim.stopping {
                if up.contains_key(&sim.id) {
                    end(&sim.id, &mut up);
                }
                store::update_simulators(|s| {
                    s.simulators.retain(|s| s.id != sim.id);
                    Ok(())
                })
                .unwrap();
            } else if !up.contains_key(&sim.id) && !matches!(sim.state, SimState::Failed { .. }) {
                up.insert(sim.id.clone(), host_up(&sim, heard.clone()));
                store::update_simulator(&sim.id, |s| s.state = SimState::Running).unwrap();
            }
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    for id in up.keys().cloned().collect::<Vec<_>>() {
        end(&id, &mut up);
    }
}

fn host_up(sim: &Simulator, heard: HeardBy) -> Up {
    use shelbi_core::platform::{try_lock_file, LockKind};
    let paths = SimPaths::resolve(&sim.id).unwrap();
    std::fs::create_dir_all(&paths.dir).unwrap();
    let _ = std::fs::remove_file(paths.sock());
    let listener = UnixListener::bind(paths.sock()).unwrap();
    let lock = std::fs::File::create(paths.lock()).unwrap();
    assert!(try_lock_file(&lock, LockKind::Exclusive).unwrap(), "one host each");
    let open: Arc<Mutex<Vec<UnixStream>>> = Arc::default();
    let (keep, sim) = (open.clone(), sim.clone());
    std::thread::spawn(move || {
        for conn in listener.incoming().flatten() {
            keep.lock().unwrap().push(conn.try_clone().unwrap());
            let (sim, heard) = (sim.clone(), heard.clone());
            std::thread::spawn(move || talk(conn, &sim, &heard));
        }
    });
    Up { _lock: lock, open }
}

/// A picture of the screen, for request `seq` (0: unasked).
fn picture(seq: u64) -> SimFrame {
    let mut png = std::io::Cursor::new(Vec::new());
    image::RgbaImage::new(402, 874).write_to(&mut png, image::ImageFormat::Png).unwrap();
    SimFrame::Image(shelbi_proto::sim::Image { seq, png: png.into_inner() })
}

/// Answer one client of `sim`'s host.
fn talk(mut conn: UnixStream, sim: &Simulator, heard: &HeardBy) {
    let (mut buf, mut more) = (Vec::new(), [0u8; 4096]);
    while let Ok(n @ 1..) = conn.read(&mut more) {
        buf.extend_from_slice(&more[..n]);
        while let Ok(Some((frame, taken))) = decode(&buf) {
            buf.drain(..taken);
            let Some(SimFrame::Client(message)) = frame else { continue };
            let answer = match &message {
                ClientMessage::Hello { .. } => {
                    let status = SimStatus {
                        id: sim.id.clone(),
                        device: sim.device.name.clone(),
                        os: sim.device.os.clone(),
                        phase: SimPhase::Running,
                        screen: Some(SimScreen { width: 402.0, height: 874.0, scale: 3.0, turn: 0 }),
                        view: Can { video: true, input: true, why: None },
                        ..Default::default()
                    };
                    Some(SimFrame::Host(HostMessage::Hello { version: 1, status }))
                }
                ClientMessage::Input { seq, .. } => {
                    Some(SimFrame::Host(HostMessage::Done { seq: *seq, skipped: String::new() }))
                }
                ClientMessage::Screenshot { seq } => Some(picture(*seq)),
                _ => None,
            };
            let greeted = matches!(message, ClientMessage::Hello { .. });
            heard.lock().unwrap().entry(sim.id.clone()).or_default().push(message);
            // Its screen comes with the greeting.
            for frame in answer.into_iter().chain(greeted.then(|| picture(0))) {
                let _ = conn.write_all(&frame.encode().unwrap());
            }
        }
    }
}

/// Write down simulator `id` of `project` on the far machine, started from
/// `place`.
fn runs_there(id: &str, project: &str, (name, os): (&str, &str), place: JobPlace) {
    let sim = Simulator {
        id: id.into(),
        project: project.into(),
        machine: "hub".into(),
        platform: SimPlatform::of(os),
        device: SimDevice { udid: format!("U-{id}"), name: name.into(), os: os.into(), ..Default::default() },
        made: None,
        boot: None,
        state: SimState::Starting,
        stopping: false,
        started_by: None,
        started_in: Some(place),
        in_review: false,
        started_at: chrono::Utc::now(),
        launched_at: chrono::Utc::now(),
        relaunches: 0,
    };
    store::update_simulators(|s| {
        s.last_id = s.last_id.max(id[1..].parse().unwrap());
        s.simulators.push(sim);
        Ok(())
    })
    .unwrap();
}

fn there(id: &str) -> Option<Simulator> {
    store::read_simulators().unwrap().get(id).cloned()
}

/// A window on the far project, on its Orchestrator's page.
fn remote(cx: &mut TestAppContext, tag: &str, sims: FarSims) -> (Fixture, FarHost, super::super::Scratch, WindowHandle<ShelbiWindow>) {
    let f = fixture(cx);
    // The far side's threads wake the window's tasks.
    cx.executor().allow_parking();
    let far = FarHost::with_sims(tag, sims);
    let scratch = super::super::Scratch::new();
    let h = far_window(cx, &f, &far, &scratch);
    update(cx, h, |w, _, _| w.reduce_motion = Rc::new(|| true));
    until(cx, h, "the Orchestrator's page", |cx| {
        read(cx, h, |w, _| w.pane_home().and_then(|at| at.page) == Some(Page::Orchestrator))
    });
    (f, far, scratch, h)
}

/// Read the sidebar once, as the window's feed does on its timer: over its own
/// link, from the host. (A test's feed is canned: a live one's thread upsets
/// gpui's scheduler.)
fn feed_once(cx: &mut TestAppContext, h: WindowHandle<ShelbiWindow>) {
    let source = read(cx, h, |w, _| w.project_handle.source.clone());
    let sidebar = source.sidebar().expect("the host answers with its sidebar");
    update(cx, h, |w, window, cx| {
        let snapshot = Snapshot { sidebar: Some(sidebar), ..Default::default() };
        w.apply_feed(FeedEvent::Snapshot(Box::new(snapshot)), window, cx);
    });
    draw(cx, h);
}

/// Simulator `id`'s pill, by the host's sidebar as it is now: drawn, and what
/// it says.
fn pill(cx: &mut TestAppContext, h: WindowHandle<ShelbiWindow>, id: &str) -> Option<SimState> {
    feed_once(cx, h);
    let state = read(cx, h, |w, _| w.model.running_sims.iter().find(|s| s.key() == id).map(|s| s.state.clone()))?;
    pill_drawn(cx, h, id).then_some(state)
}

/// Click `id`'s pill, and wait for its pane to be live.
fn open_pill(cx: &mut TestAppContext, h: WindowHandle<ShelbiWindow>, id: &str) -> PaneId {
    until(cx, h, "its pill, running", |cx| pill(cx, h, id) == Some(SimState::Running));
    click_on(cx, h, &format!("sim-pill-{id}"));
    until(cx, h, "it opens", |cx| showing(cx, h, id).is_some());
    let pane = showing(cx, h, id).unwrap();
    until(cx, h, "it is live", |cx| {
        let view = view_of(cx, h, &pane);
        phase_of(cx, h, &pane) == Some(Phase::Running) && read(cx, h, |_, cx| view.read(cx).takes_input())
    });
    pane
}

/// The rows of the menu that is open, with each row's own.
fn menu_rows(cx: &mut TestAppContext, h: WindowHandle<ShelbiWindow>) -> Vec<String> {
    read(cx, h, |w, _| match &w.overlay {
        Some(ActiveOverlay::Palette { palette, .. }) => {
            palette.menu_view().map(|m| m.rows.iter().map(|r| r.label.clone()).collect()).unwrap_or_default()
        }
        _ => Vec::new(),
    })
}

#[gpui::test]
fn pills_come_change_and_go_with_the_hosts_simulators(cx: &mut TestAppContext) {
    let (_f, _far, _scratch, h) = remote(cx, "s-pl", FarSims::Real);
    assert!(read(cx, h, |w, _| w.model.running_sims.is_empty()));
    // Starting, with no host yet: its pill is there already.
    runs_there("s1", PROJECT, IPHONE, JobPlace::Orchestrator);
    until(cx, h, "a pill", |cx| pill(cx, h, "s1") == Some(SimState::Starting));
    let _devices = Devices::new(4);
    until(cx, h, "it runs", |cx| pill(cx, h, "s1") == Some(SimState::Running));
    let failed = SimState::Failed { reason: "the device didn't boot".into() };
    store::update_simulator("s1", |s| s.state = failed.clone()).unwrap();
    until(cx, h, "it failed", |cx| pill(cx, h, "s1") == Some(failed.clone()));
    shelbi_orchestrator::simulators::stop("s1").unwrap();
    until(cx, h, "it goes", |cx| pill(cx, h, "s1").is_none());
}

#[gpui::test]
fn a_pill_opens_the_hosts_simulator_live_with_touch_typing_and_buttons(cx: &mut TestAppContext) {
    let (_f, _far, _scratch, h) = remote(cx, "s-lv", FarSims::Real);
    let devices = Devices::new(4);
    runs_there("s1", PROJECT, IPHONE, JobPlace::Orchestrator);
    let pane = open_pill(cx, h, "s1");
    let main = main_id(cx, h);
    assert_eq!(layout(cx, h).leaves(), [main, pane.clone()], "on the right of its pane");
    if crate::views::sim_view::PLAYS_VIDEO {
        until(cx, h, "it watches", |_| devices.heard("s1", |m| matches!(m, ClientMessage::Watch { .. })));
    }

    // Touch.
    let view = view_of(cx, h, &pane);
    until(cx, h, "the screen shows", |cx| read(cx, h, |_, cx| view.read(cx).picture_at()).is_some());
    let area = read(cx, h, |_, cx| view.read(cx).picture_at()).unwrap();
    let middle = gpui::point(px((area.x + area.w / 2.0) as f32), px((area.y + area.h / 2.0) as f32));
    vcx(cx, h).simulate_click(middle, Modifiers::none());
    until(cx, h, "a finger lands there", |_| {
        devices.input("s1", |i| match i {
            SimInput::Touch { phase: TouchPhase::Down, x, y } | SimInput::Tap { x, y } => {
                (x - 201.0).abs() < 2.0 && (y - 437.0).abs() < 2.0
            }
            _ => false,
        })
    });
    // Typing: the click gave the pane the keys.
    keys(cx, h, "k");
    until(cx, h, "a key", |_| devices.input("s1", |i| matches!(i, SimInput::Text { .. } | SimInput::Keys { .. })));
    // The header's buttons.
    click_on(cx, h, &format!("sim-home-{pane}"));
    until(cx, h, "Home", |_| devices.input("s1", |i| matches!(i, SimInput::Button { button: SimButton::Home })));

    // Closed, the simulator and its pill stay.
    update(cx, h, |w, window, cx| {
        let at = w.pane_home().unwrap();
        w.pane_close(&at, &pane, window, cx)
    });
    draw(cx, h);
    assert!(there("s1").is_some_and(|s| !s.stopping));
    assert!(pill_drawn(cx, h, "s1"));
}

#[gpui::test]
fn an_android_device_on_the_host_has_androids_buttons(cx: &mut TestAppContext) {
    let (_f, _far, _scratch, h) = remote(cx, "s-an", FarSims::Real);
    let devices = Devices::new(4);
    runs_there("s1", PROJECT, PHONE, JobPlace::Orchestrator);
    let pane = open_pill(cx, h, "s1");
    for (name, wants) in [("back", SimButton::Back), ("home", SimButton::Home), ("recents", SimButton::Recents)] {
        click_on(cx, h, &format!("sim-{name}-{pane}"));
        until(cx, h, name, |_| devices.input("s1", |i| matches!(i, SimInput::Button { button } if *button == wants)));
    }
}

#[gpui::test]
fn one_is_started_photographed_and_stopped_from_the_menus(cx: &mut TestAppContext) {
    let (_f, _far, _scratch, h) = remote(cx, "s-st", FarSims::Real);
    let devices = Devices::new(4);
    // Split, Simulator ›, iPhone 17: the host's, with no machine to a pick.
    vcx(cx, h).simulate_keystrokes(&pane_spec(PaneCommand::SplitRight));
    until(cx, h, "the load menu", |cx| menu_rows(cx, h).iter().any(|l| l == shelbi_app::panes::sim_menu::SIMULATOR));
    let pane = focused(cx, h);
    let facts = cx.update(|cx| h.read_with(cx, |w, cx| w.sims_shown(cx)).unwrap());
    let facts = facts.menu_facts(&SimOn::new(PROJECT, None));
    assert_eq!(facts.unavailable, None);
    let row = facts.row();
    assert_eq!(row.detail.as_deref(), Some("on devbox"));
    let devices_offered: Vec<_> = facts.devices.iter().map(|d| d.name.clone()).collect();
    assert_eq!(devices_offered, [IPHONE.0, PHONE.0], "both platforms");
    let start = |(device, os): (&str, &str)| SimChoice::Start {
        start: format!("{device} ({os})"),
        device: device.into(),
        os: os.into(),
        machine: None,
    };
    pick(cx, h, start(IPHONE));
    until(cx, h, "it started there and is live", |cx| {
        sim_of(cx, h, &pane).is_some_and(|s| s.id == "s1") && phase_of(cx, h, &pane) == Some(Phase::Running)
    });
    let started = there("s1").unwrap();
    assert_eq!((started.project.as_str(), started.started_in), (PROJECT, Some(JobPlace::Orchestrator)));
    until(cx, h, "its pill", |cx| pill(cx, h, "s1") == Some(SimState::Running));

    // A screenshot is saved here.
    right_click_on(cx, h, "sim-pill-s1");
    click_on(cx, h, "sim-pill-menu-screenshot");
    until(cx, h, "a picture", |cx| toast_of(cx, h).is_some_and(|t| t.starts_with("Saved ")));
    let saved = devices.saved();
    assert_eq!(saved.len(), 1, "{saved:?}");
    assert!(saved[0].starts_with(IPHONE.0), "{saved:?}");

    // Stopped from its pill: gone there, and its pane says so.
    right_click_on(cx, h, "sim-pill-s1");
    click_on(cx, h, "sim-pill-menu-stop");
    until(cx, h, "it is gone", |_| there("s1").is_none());
    until(cx, h, "its pane ends", |cx| matches!(phase_of(cx, h, &pane), Some(Phase::Ended(_))));
    until(cx, h, "no pill", |cx| pill(cx, h, "s1").is_none());
}

/// Simulators… on a page never split: a pick opens the host's, not this Mac's.
#[gpui::test]
fn the_list_opens_one_on_a_page_with_no_panes_yet(cx: &mut TestAppContext) {
    let (_f, _far, _scratch, h) = remote(cx, "s-ls", FarSims::Real);
    let _devices = Devices::new(4);
    runs_there("s1", PROJECT, IPHONE, JobPlace::Orchestrator);
    until(cx, h, "it runs", |_| there("s1").is_some_and(|s| s.state == SimState::Running));
    update(cx, h, |w, window, cx| w.list_simulators(window, cx));
    until(cx, h, "the list", |cx| menu_rows(cx, h).len() == 1);
    let context = read(cx, h, |w, _| match &w.overlay {
        Some(ActiveOverlay::Palette { palette, .. }) => palette.menu_view().unwrap().context.clone(),
        _ => None,
    });
    assert_eq!(context.as_deref(), Some("devbox"));
    pick(cx, h, SimChoice::Open { id: "s1".into(), device: IPHONE.0.into(), os: IPHONE.1.into(), machine: None });
    until(cx, h, "it opens", |cx| showing(cx, h, "s1").is_some());
    let pane = showing(cx, h, "s1").unwrap();
    until(cx, h, "it is live", |cx| phase_of(cx, h, &pane) == Some(Phase::Running));
}

/// The machine itself keeps another project's from the window: nothing it is
/// asked for by id, from any of the window's ways in, comes to anything.
#[gpui::test]
fn another_projects_simulators_cant_be_seen_opened_or_stopped(cx: &mut TestAppContext) {
    let (_f, _far, _scratch, h) = remote(cx, "s-pj", FarSims::Real);
    let devices = Devices::new(1);
    runs_there("s1", "web", IPHONE, JobPlace::Orchestrator);
    until(cx, h, "it runs", |_| there("s1").is_some_and(|s| s.state == SimState::Running));
    let sims = read(cx, h, |w, cx| w.sims_shown(cx));
    let on = SimOn::new(PROJECT, None);

    // Seen: no pill, no row, nor a word of it when there is no room.
    feed_once(cx, h);
    assert!(read(cx, h, |w, _| w.model.running_sims.is_empty()));
    assert_eq!(sims.list(PROJECT).unwrap(), Default::default());
    assert!(sims.menu_facts(&on).simulators.is_empty());
    let Err(StartRefused::Other(full)) = sims.start(&on, IPHONE.0, JobPlace::Orchestrator) else {
        panic!("there is no room");
    };
    assert!(full.contains("1 of another project") && !full.contains("web") && !full.contains("s1"), "{full}");

    // Opened, though its id is known.
    let refused = |why: &str| assert!(why.contains("s1"), "{why}");
    assert!(matches!(sims.find(&on.sim("s1")), Found::Gone(_)));
    match sims.attach(&on.sim("s1")) {
        Err(crate::sims::AttachFailed::Refused(why)) => refused(&why),
        Err(other) => panic!("{other:?}"),
        Ok(_) => panic!("it was opened"),
    }
    refused(&sims.screenshot(&on.sim("s1")).unwrap_err());
    pick(cx, h, SimChoice::Open { id: "s1".into(), device: IPHONE.0.into(), os: IPHONE.1.into(), machine: None });
    until(cx, h, "a pane for it", |cx| showing(cx, h, "s1").is_some());
    let pane = showing(cx, h, "s1").unwrap();
    until(cx, h, "it has nothing to show", |cx| matches!(phase_of(cx, h, &pane), Some(Phase::Ended(_))));
    assert_eq!(devices.hellos("s1"), 0, "its host was never reached");

    // Stopped, or its pill taken.
    refused(&sims.stop(&on.sim("s1")).unwrap_err());
    refused(&sims.pill_on(&on.sim("s1"), JobPlace::Pane("mine".into()), Vec::new()).unwrap_err());
    let left = there("s1").unwrap();
    assert_eq!((left.stopping, left.started_in), (false, Some(JobPlace::Orchestrator)));
}

#[gpui::test]
fn a_dropped_connection_is_said_and_the_pane_comes_back_with_the_window(cx: &mut TestAppContext) {
    let (_f, far, _scratch, h) = remote(cx, "s-dr", FarSims::Real);
    let devices = Devices::new(4);
    runs_there("s1", PROJECT, IPHONE, JobPlace::Orchestrator);
    let pane = open_pill(cx, h, "s1");
    assert_eq!(devices.hellos("s1"), 1);
    far.cut_link();
    let waits = Phase::Reconnecting("Reconnecting to devbox\u{2026}".into());
    until(cx, h, "it says so", |cx| phase_of(cx, h, &pane) == Some(waits.clone()));
    // It goes on waiting for as long as the host is away.
    super::super::super::remote_tests::linger(cx);
    for _ in 0..5 {
        cx.executor().advance_clock(Duration::from_secs(2));
        cx.run_until_parked();
    }
    assert_eq!(phase_of(cx, h, &pane), Some(waits));
    far.restore_link();
    until(cx, h, "it is back", |cx| {
        cx.executor().advance_clock(Duration::from_secs(1));
        phase_of(cx, h, &pane) == Some(Phase::Running)
    });
    assert_eq!(devices.hellos("s1"), 2, "the same simulator, which ran on");
    assert_eq!(showing(cx, h, "s1"), Some(pane));
}

/// The host is there, but its Shelbi is stopped: that says nothing of the
/// simulator, so its pane waits, and is back once Start Shelbi has worked.
#[gpui::test]
fn a_pane_waits_while_the_hosts_shelbi_is_stopped(cx: &mut TestAppContext) {
    let (_f, far, _scratch, h) = remote(cx, "s-sp", FarSims::Real);
    let devices = Devices::new(4);
    runs_there("s1", PROJECT, IPHONE, JobPlace::Orchestrator);
    let pane = open_pill(cx, h, "s1");
    let host = crate::remote_fixture::HOST;
    far.remote.set_stopped(host, true);
    far.cut_link();
    far.restore_link();
    until(cx, h, "it waits", |cx| matches!(phase_of(cx, h, &pane), Some(Phase::Reconnecting(_))));
    for _ in 0..5 {
        cx.executor().advance_clock(Duration::from_secs(2));
        cx.run_until_parked();
    }
    assert!(matches!(phase_of(cx, h, &pane), Some(Phase::Reconnecting(_))), "stopped isn't gone");
    assert!(far.remote.started().is_empty(), "and the pane starts nothing there");
    update(cx, h, |w, window, cx| w.start_far_daemon(host.into(), window, cx));
    until(cx, h, "it is back", |cx| {
        cx.executor().advance_clock(Duration::from_secs(1));
        phase_of(cx, h, &pane) == Some(Phase::Running)
    });
    assert_eq!(devices.hellos("s1"), 2);
}

#[gpui::test]
fn an_older_shelbi_there_shows_no_pills_and_says_which_it_needs(cx: &mut TestAppContext) {
    let (_f, _far, _scratch, h) = remote(cx, "s-ol", FarSims::Older);
    feed_once(cx, h);
    assert!(read(cx, h, |w, _| w.model.running_sims.is_empty()));
    let needs = format!(
        "devbox's Shelbi is too old to show its simulators here. Update Shelbi there to {} or later.",
        env!("CARGO_PKG_VERSION")
    );
    update(cx, h, |w, window, cx| w.list_simulators(window, cx));
    until(cx, h, "it says so", |cx| toast_of(cx, h).is_some());
    assert_eq!(toast_of(cx, h), Some(format!("Can't list the simulators: {needs}")));
    // The split menu's row is dimmed and says it too, and a restored pane.
    let sims = read(cx, h, |w, cx| w.sims_shown(cx));
    let on = SimOn::new(PROJECT, None);
    assert_eq!(sims.menu_facts(&on).unavailable.as_deref(), Some(needs.as_str()));
    match sims.attach(&on.sim("s1")) {
        Err(crate::sims::AttachFailed::Refused(why)) => assert_eq!(why, needs),
        _ => panic!("refused, for the pane to say"),
    }
}

/// One on another of the project's machines is reached through the host, in
/// the window's one connection, and waits when only that machine is away.
#[gpui::test]
fn one_on_the_hosts_other_machine_opens_through_the_host(cx: &mut TestAppContext) {
    let f = fixture(cx);
    cx.executor().allow_parking();
    let far = FarHost::with_sims("s-om", FarSims::Real);
    let mac2 = far.other_machine("mac2", "bravo");
    let scratch = super::super::Scratch::new();
    let h = far_window(cx, &f, &far, &scratch);
    update(cx, h, |w, _, _| w.reduce_motion = Rc::new(|| true));
    let devices = Devices::new(4);
    runs_there("s1", PROJECT, PHONE, JobPlace::Orchestrator);
    until(cx, h, "it runs", |_| there("s1").is_some_and(|s| s.state == SimState::Running));
    // As the host's hub hears of it from mac2. One home plays both machines,
    // so the host lists it as its own as well.
    store::write_far_machine(PROJECT, "mac2", Some(vec![there("s1").unwrap()])).unwrap();
    let pane = open_pill(cx, h, "mac2:s1");
    assert_eq!(sim_of(cx, h, &pane).unwrap().machine.as_deref(), Some("mac2"));
    let (_, elsewhere) = read(cx, h, |w, cx| w.sims_shown(cx)).list(PROJECT).unwrap();
    assert_eq!(elsewhere.iter().map(|(m, s)| (m.as_str(), s.id.as_str())).collect::<Vec<_>>(), [("mac2", "s1")]);

    mac2.up(false);
    until(cx, h, "it waits", |cx| phase_of(cx, h, &pane) == Some(Phase::Reconnecting("Reconnecting to mac2\u{2026}".into())));
    for _ in 0..5 {
        cx.executor().advance_clock(Duration::from_secs(2));
        cx.run_until_parked();
    }
    assert!(matches!(phase_of(cx, h, &pane), Some(Phase::Reconnecting(_))), "away isn't gone");
    mac2.up(true);
    until(cx, h, "it is back", |cx| {
        cx.executor().advance_clock(Duration::from_secs(1));
        phase_of(cx, h, &pane) == Some(Phase::Running)
    });
    assert_eq!(devices.hellos("s1"), 2);
}

/// Every way to a simulator only leaves work for a background task: by the
/// time the window has its turn back, the connection hasn't been asked.
#[gpui::test]
fn the_window_never_waits_on_the_connection(cx: &mut TestAppContext) {
    let (_f, far, _scratch, h) = remote(cx, "s-ui", FarSims::Real);
    let _devices = Devices::new(4);
    runs_there("s1", PROJECT, IPHONE, JobPlace::Orchestrator);
    until(cx, h, "its pill", |cx| pill(cx, h, "s1") == Some(SimState::Running));
    let sim = read(cx, h, |w, _| w.model.running_sims[0].clone());
    type Act = Box<dyn Fn(&mut ShelbiWindow, &mut Window, &mut Context<ShelbiWindow>)>;
    let on = SimOn::new(PROJECT, None);
    let ways: Vec<(&str, Act)> = vec![
        ("Simulators…", Box::new(|w, window, cx| w.list_simulators(window, cx))),
        ("a split", Box::new(|w, window, cx| w.run_pane_command(PaneCommand::SplitRight, window, cx))),
        ("a pill", Box::new(|w, window, cx| w.sim_pill_clicked("s1", None, window, cx))),
        ("a screenshot", {
            let sim = sim.clone();
            Box::new(move |w, window, cx| {
                w.open_sim_pill_menu(sim.clone(), None, Default::default(), cx);
                w.sim_pill_menu_pick(shelbi_app::panes::sim_pills::MenuAction::Screenshot, window, cx);
            })
        }),
        ("Stop", Box::new(move |w, window, cx| w.stop_simulator(on.sim("s1"), window, cx))),
    ];
    for (what, act) in ways {
        let before = far.sims_asked.load(Ordering::SeqCst);
        // Not `update`, which also runs what was left for later.
        cx.update(|cx| {
            h.update(cx, |w, window, cx| act(w, window, cx)).unwrap();
            cx.update_window(*h, |_, window, cx| window.draw(cx).clear(cx)).unwrap();
            assert_eq!(far.sims_asked.load(Ordering::SeqCst), before, "{what} asked while the window waited");
        });
        until(cx, h, what, |_| far.sims_asked.load(Ordering::SeqCst) > before);
        update(cx, h, |w, window, cx| w.close_overlay(window, cx));
    }
}
