use super::*;
use shelbi_proto::sim::{SimButton, SimView};

fn running(width: f64, height: f64) -> SimPaneModel {
    let mut m = SimPaneModel::default();
    let status = SimStatus {
        id: "s3".into(),
        device: "iPhone 17".into(),
        phase: SimPhase::Running,
        screen: Some(SimScreen { width, height, scale: 3.0, turn: 0 }),
        view: SimView { video: true, input: true, why: None },
        ..Default::default()
    };
    m.hear(LinkEvent::Status(status), Instant::now());
    m
}

/// The same, of an Android device.
fn droid(width: f64, height: f64) -> SimPaneModel {
    let mut m = running(width, height);
    let status = SimStatus { os: "Android 17".into(), ..m.status().unwrap().clone() };
    m.hear(LinkEvent::Status(status), Instant::now());
    m
}

fn input(message: Option<ClientMessage>) -> SimInput {
    match message {
        Some(ClientMessage::Input { input, .. }) => input,
        other => panic!("not an input: {other:?}"),
    }
}

fn seq(message: &ClientMessage) -> u64 {
    match message {
        ClientMessage::Input { seq, .. } | ClientMessage::Screenshot { seq } => *seq,
        other => panic!("{other:?}"),
    }
}

/// A 400 by 800 screen drawn at half size, from (10, 20).
const PICTURE: Area = Area { x: 10.0, y: 20.0, w: 200.0, h: 400.0 };

#[test]
fn the_picture_fits_the_pane_in_its_own_proportions() {
    let tall = fit(Area::new(0.0, 0.0, 1000.0, 524.0), 1206.0, 2622.0).unwrap();
    assert_eq!((tall.h, tall.y), (500.0, 12.0));
    assert!((tall.w - 230.0).abs() < 0.05 && (tall.x - 385.0).abs() < 0.05, "{tall:?}");
    let wide = fit(Area::new(0.0, 0.0, 424.0, 1000.0), 2622.0, 1206.0).unwrap();
    assert_eq!(wide.w, 400.0);
    assert_eq!(fit(Area::new(0.0, 0.0, 20.0, 20.0), 1.0, 2.0), None, "nothing fits");
    let screen = SimScreen { width: 402.0, height: 874.0, scale: 3.0, turn: 0 };
    assert_eq!(needed_scale(201.0, 2.0, &screen), 0.5, "half the device's pixels are enough");
    assert_eq!(needed_scale(300.0, 2.0, &screen), 0.5);
    assert_eq!(needed_scale(330.0, 2.0, &screen), 0.75, "up a step");
    assert_eq!(needed_scale(2000.0, 2.0, &screen), 1.0);
}

/// An iPhone's corners would cut off the clock of an Android phone, whose
/// screen is square.
#[test]
fn an_android_screens_corners_are_slight() {
    let phone = SimScreen { width: 411.0, height: 914.0, scale: 2.625, turn: 0 };
    assert_eq!(corner_radius(SimPlatform::Ios, 400.0, &phone).round(), 44.0);
    assert_eq!(corner_radius(SimPlatform::Android, 400.0, &phone).round(), 12.0);
}

#[test]
fn a_click_is_a_tap_and_a_drag_follows_the_finger() {
    let mut m = running(400.0, 800.0);
    assert_eq!(m.press(PICTURE, (5.0, 5.0), false), None, "off the picture");
    assert_eq!(input(m.press(PICTURE, (60.0, 120.0), false)), SimInput::Touch { phase: TouchPhase::Down, x: 100.0, y: 200.0 });
    assert_eq!(m.drag(PICTURE, (60.0, 120.0)), None, "no move");
    assert_eq!(input(m.drag(PICTURE, (110.0, 20.0))), SimInput::Touch { phase: TouchPhase::Move, x: 200.0, y: 0.0 });
    // Off the picture the finger goes on: the host stops it at the edge.
    assert_eq!(input(m.release(PICTURE, (110.0, 0.0))), SimInput::Touch { phase: TouchPhase::Up, x: 200.0, y: -40.0 });
    assert_eq!(m.release(PICTURE, (1.0, 1.0)), None, "nothing is down");
}

#[test]
fn option_drag_sends_ios_one_finished_pinch_about_the_middle() {
    let mut m = running(400.0, 800.0);
    // The middle is (200, 400) on the device, (110, 220) on the picture.
    assert_eq!(m.press(PICTURE, (160.0, 220.0), true), None, "nothing until it is done");
    assert_eq!(m.drag(PICTURE, (210.0, 220.0)), None);
    assert_eq!(m.pinch_fingers(), Some([(400.0, 400.0), (0.0, 400.0)]), "mirrored");
    let SimInput::Pinch { x, y, scale, .. } = input(m.release(PICTURE, (210.0, 220.0))) else { panic!() };
    assert_eq!((x, y, scale), (200.0, 400.0, 2.0));
    assert_eq!(m.pinch_fingers(), None);
}

#[test]
fn option_drag_moves_two_fingers_on_android_as_the_mouse_moves() {
    let mut m = droid(400.0, 800.0);
    let two = |phase, x: f64| SimInput::TwoTouch { phase, at: [(x, 400.0), (400.0 - x, 400.0)] };
    assert_eq!(input(m.press(PICTURE, (160.0, 220.0), true)), two(TouchPhase::Down, 300.0));
    assert_eq!(input(m.drag(PICTURE, (185.0, 220.0))), two(TouchPhase::Move, 350.0));
    assert_eq!(input(m.release(PICTURE, (210.0, 220.0))), two(TouchPhase::Up, 400.0));
    assert_eq!((m.pinch_fingers(), m.release(PICTURE, (210.0, 220.0))), (None, None));
    // Let go where the pane couldn't hear it: lifted where they were.
    m.press(PICTURE, (160.0, 220.0), true);
    assert_eq!(input(m.cancel()), two(TouchPhase::Up, 300.0));
    assert_eq!(m.cancel(), None);
}

#[test]
fn the_wheel_drags_a_finger_and_lifts_it_when_still() {
    let mut m = running(400.0, 800.0);
    let t0 = Instant::now();
    let out = m.scroll(PICTURE, (60.0, 120.0), (0.0, -10.0), ScrollPhase::Wheel, t0);
    assert_eq!(out.len(), 2);
    assert_eq!(input(Some(out[1].clone())), SimInput::Touch { phase: TouchPhase::Move, x: 100.0, y: 180.0 });
    assert!(m.tick(t0 + Duration::from_millis(50)).is_empty());
    let lifted = m.tick(t0 + SCROLL_LIFT);
    assert_eq!(input(lifted.into_iter().next()), SimInput::Touch { phase: TouchPhase::Up, x: 100.0, y: 180.0 });

    // A trackpad lifts when its fingers do, and its momentum is passed over.
    m.scroll(PICTURE, (60.0, 120.0), (0.0, 1.0), ScrollPhase::Started, t0);
    let up = m.scroll(PICTURE, (60.0, 120.0), (0.0, 0.0), ScrollPhase::Ended, t0);
    assert!(matches!(input(up.into_iter().next()), SimInput::Touch { phase: TouchPhase::Up, .. }));
    assert!(m.scroll(PICTURE, (60.0, 120.0), (0.0, 30.0), ScrollPhase::Moved, t0).is_empty(), "momentum");
}

#[test]
fn keys_go_to_the_device_and_chords_stay_shelbis() {
    let plain = Mods::default();
    let text = |t: &str| KeyRoute::Device(SimInput::Text { text: t.into() });
    assert_eq!(route_key("a", Some("a"), plain), text("a"));
    assert_eq!(route_key("a", Some("A"), Mods { shift: true, ..plain }), text("A"));
    assert_eq!(route_key("o", Some("ø"), Mods { alt: true, ..plain }), text("ø"));
    assert_eq!(route_key("space", Some(" "), plain), text(" "));
    assert_eq!(route_key("enter", None, plain), KeyRoute::Device(SimInput::Keys { codes: vec![40] }));
    assert_eq!(route_key("backspace", None, plain), KeyRoute::Device(SimInput::Keys { codes: vec![42] }));
    assert_eq!(route_key("left", None, Mods { shift: true, alt: true, ..plain }), KeyRoute::Device(SimInput::Keys { codes: vec![225, 226, 80] }));
    assert_eq!(route_key("f5", None, plain), KeyRoute::Device(SimInput::Keys { codes: vec![62] }));
    assert_eq!(route_key("v", Some("v"), Mods { command: true, ..plain }), KeyRoute::Paste);
    assert_eq!(route_key("w", Some("w"), Mods { command: true, ..plain }), KeyRoute::App);
    assert_eq!(route_key("l", Some("l"), Mods { control: true, ..plain }), KeyRoute::App, "Ctrl+L moves the focus");
    assert_eq!(route_key("f13", None, plain), KeyRoute::App);
}

#[test]
fn a_paste_says_what_it_left_out() {
    let mut m = running(400.0, 800.0);
    let now = Instant::now();
    let sent = m.paste("hi 😀").unwrap();
    assert_eq!(input(Some(sent.clone())), SimInput::Text { text: "hi 😀".into() });
    m.hear(LinkEvent::Done { seq: seq(&sent), skipped: "😀".into() }, now);
    let notice = m.notice_at(now).unwrap();
    assert!(notice.text.starts_with("Pasted, except 😀") && !notice.error, "{notice:?}");
    assert_eq!(m.notice_at(now + NOTICE_FOR), None, "it goes");

    let tap = m.press(PICTURE, (20.0, 30.0), false).unwrap();
    m.hear(LinkEvent::Refused { seq: seq(&tap), error: "the simulator isn't ready yet".into() }, now);
    assert!(m.notice_at(now).unwrap().error);
}

#[test]
fn rotate_turns_from_how_it_was_last_held() {
    let mut m = running(400.0, 800.0);
    let now = Instant::now();
    let sent = m.rotate(false).unwrap();
    assert_eq!(input(Some(sent.clone())), SimInput::Rotate { to: SimOrientation::LandscapeLeft });
    m.hear(LinkEvent::Done { seq: seq(&sent), skipped: String::new() }, now);
    assert_eq!(input(m.rotate(false)), SimInput::Rotate { to: SimOrientation::PortraitUpsideDown });
    // Android isn't held upside down: it goes on round.
    let mut m = droid(400.0, 800.0);
    for to in [SimOrientation::LandscapeLeft, SimOrientation::LandscapeRight, SimOrientation::Portrait] {
        let sent = m.rotate(false).unwrap();
        assert_eq!(input(Some(sent.clone())), SimInput::Rotate { to });
        m.hear(LinkEvent::Done { seq: seq(&sent), skipped: String::new() }, now);
    }
    // Sideways from the start: taken as the left.
    assert_eq!(input(running(800.0, 400.0).rotate(true)), SimInput::Rotate { to: SimOrientation::Portrait });
    assert_eq!(input(running(1.0, 2.0).button(SimButton::Home)), SimInput::Button { button: SimButton::Home });
}

#[test]
fn a_screenshot_comes_back_to_be_saved_and_a_shown_picture_to_be_drawn() {
    let mut m = running(400.0, 800.0);
    let ask = m.screenshot();
    let show = m.picture_please();
    let now = Instant::now();
    assert_eq!(m.hear(LinkEvent::Image(Image { seq: seq(&ask), png: vec![1] }), now), Heard::Screenshot(vec![1]));
    assert_eq!(m.hear(LinkEvent::Image(Image { seq: seq(&show), png: vec![2] }), now), Heard::Shown(vec![2]));
}

#[test]
fn a_device_without_touch_takes_none_and_says_why() {
    let mut m = SimPaneModel::default();
    let status = SimStatus {
        phase: SimPhase::Running,
        screen: Some(SimScreen { width: 1206.0, height: 2622.0, scale: 1.0, turn: 0 }),
        view: SimView { video: false, input: false, why: Some("Needs idb_companion.".into()) },
        ..Default::default()
    };
    m.hear(LinkEvent::Status(status), Instant::now());
    assert_eq!(m.why_limited(), Some("Needs idb_companion."));
    assert_eq!(m.press(Area::new(0.0, 0.0, 100.0, 200.0), (5.0, 5.0), false), None);
    assert_eq!(m.button(SimButton::Home), None);
    assert!(m.appearance(true).is_some(), "settings need no touch");
}

#[test]
fn phases_follow_the_host_and_a_lost_link_has_ended() {
    let mut m = SimPaneModel::default();
    assert_eq!(m.phase, Phase::Connecting);
    let now = Instant::now();
    let mut status = SimStatus { phase: SimPhase::Starting, ..Default::default() };
    m.hear(LinkEvent::Status(status.clone()), now);
    assert_eq!(m.phase, Phase::Starting);
    status.phase = SimPhase::Running;
    m.hear(LinkEvent::Status(status.clone()), now);
    assert_eq!(m.phase, Phase::Starting, "running, but no screen yet");
    status.phase = SimPhase::Failed;
    status.reason = Some("no runtime".into());
    m.hear(LinkEvent::Status(status), now);
    m.hear(LinkEvent::Lost("closed".into()), now);
    assert_eq!(m.phase, Phase::Failed("no runtime".into()), "it says why it failed, not that it closed");

    let mut m = running(400.0, 800.0);
    m.hear(LinkEvent::Lost("its host closed the connection".into()), now);
    assert_eq!(m.phase, Phase::Ended("its host closed the connection".into()));
}

#[test]
fn it_watches_while_drawn_and_stops_when_pictures_go_undrawn() {
    let mut gate = WatchGate::default();
    let t0 = Instant::now();
    assert_eq!(gate.drawn(t0, 0.5), Some(ClientMessage::Watch { scale: 0.5 }));
    assert_eq!(gate.drawn(t0, 0.5), None, "once");
    assert_eq!(gate.drawn(t0, 0.25), None, "smaller is no reason to start over");
    assert_eq!(gate.drawn(t0, 0.75), Some(ClientMessage::Watch { scale: 0.75 }), "bigger is");
    // A still screen sends nothing, and that is no reason to stop.
    assert_eq!(gate.tick(t0 + Duration::from_secs(60)), None);
    // Pictures that are drawn keep it going.
    gate.picture(t0);
    gate.drawn(t0 + Duration::from_millis(16), 0.75);
    assert_eq!(gate.tick(t0 + Duration::from_secs(2)), None);
    // Pictures that aren't stop it.
    let t1 = t0 + Duration::from_secs(3);
    gate.picture(t1);
    gate.picture(t1 + Duration::from_millis(500));
    assert_eq!(gate.tick(t1 + Duration::from_millis(500)), None);
    assert_eq!(gate.tick(t1 + UNDRAWN), Some(ClientMessage::Unwatch));
    assert!(!gate.is_watching());
    assert_eq!(gate.drawn(t1 + Duration::from_secs(5), 0.75), Some(ClientMessage::Watch { scale: 0.75 }), "drawn again");
}

#[test]
fn a_dropped_connection_to_another_machine_reconnects_and_keeps_its_screen() {
    let now = Instant::now();
    let mut m = running(400.0, 800.0);
    assert!(m.press(Area::new(0.0, 0.0, 400.0, 800.0), (10.0, 10.0), false).is_some());
    m.reconnecting("mac2");
    assert_eq!(m.phase, Phase::Reconnecting("Reconnecting to mac2\u{2026}".into()));
    assert!(m.is_reconnecting());
    assert!(m.screen().is_none() && !m.takes_input(), "nothing is sent while it reconnects");
    assert!(m.status().is_some(), "its last status is kept for the picture");
    // The host's hello on the new link brings it back.
    let status = m.status().cloned().unwrap();
    m.hear(LinkEvent::Status(status), now);
    assert_eq!(m.phase, Phase::Running);
    // One stopped while it was away has ended, and stays so.
    m.ended("s3 was stopped.");
    m.reconnecting("mac2");
    assert_eq!(m.phase, Phase::Ended("s3 was stopped.".into()));
}
