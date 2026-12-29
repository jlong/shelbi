//! The socket: the live screen, touches, and connections that break.

mod common;

use std::time::{Duration, Instant};

use common::{ask, started, Client, Machine};
use shelbi_orchestrator::simulators as sims;
use shelbi_proto::sim::{ClientMessage, SimFrame, SimInput, SimOrientation, SimPhase, SimTextSize, TouchPhase};

fn touch(phase: TouchPhase, x: f64, y: f64) -> SimInput {
    SimInput::Touch { phase, x, y }
}

#[test]
fn nothing_is_captured_while_nobody_watches() {
    let m = Machine::new(1);
    let sim = started(&ask("iPhone 17"));
    let mut client = Client::connect(&sim);
    client.status(|s| s.phase == SimPhase::Running);
    client.input(SimInput::Tap { x: 1.0, y: 1.0 }).unwrap();
    assert!(m.done("watch").is_empty(), "connected and touching isn't watching");

    client.say(ClientMessage::Watch { scale: 0.5 });
    let picture = client.picture();
    assert!(picture.keyframe);
    assert_eq!(m.done("watch"), ["watch A at 0.5"]);
    client.say(ClientMessage::Unwatch);
    m.wait("the capture to end", || m.done("unwatch").len() == 1);

    // One that leaves without a word ends it as well.
    client.say(ClientMessage::Watch { scale: 1.0 });
    m.wait("it to start again", || m.done("watch").len() == 2);
    drop(client);
    m.wait("the capture to end", || m.done("unwatch").len() == 2);
}

#[test]
fn everyone_who_watches_shares_one_capture_and_starts_at_a_whole_picture() {
    let m = Machine::new(1);
    let sim = started(&ask("iPhone 17"));
    let (mut one, mut two) = (Client::connect(&sim), Client::connect(&sim));
    one.say(ClientMessage::Watch { scale: 0.5 });
    assert!(one.picture().keyframe);
    two.say(ClientMessage::Watch { scale: 1.0 });
    assert!(two.picture().keyframe, "the second doesn't start in the middle");
    let (starts, stops) = (m.done("watch").len(), m.done("unwatch").len());
    assert_eq!(starts, stops + 1, "one at a time: {:?}", m.ops());
    assert_eq!(m.done("watch").last().unwrap(), "watch A at 1", "as large as the larger wants it");
    // Both see the same pictures.
    let seen = one.until(|f| match f {
        SimFrame::Picture(p) if p.keyframe => Some(p.bytes),
        _ => None,
    });
    assert_eq!(seen[..11], [0, 0, 0, 1, 0x67, 42, 0, 0, 0, 1, 0x65]);
}

/// One client that reads nothing must not hold the screen up for another, nor
/// get a picture later that it can't decode.
#[test]
fn a_watcher_that_falls_behind_is_skipped_to_a_whole_picture() {
    let m = Machine::new(1);
    let sim = started(&ask("iPhone 17"));
    let (mut slow, mut quick) = (Client::connect(&sim), Client::connect(&sim));
    slow.say(ClientMessage::Watch { scale: 1.0 });
    slow.picture();
    m.knob("flood", "");
    quick.say(ClientMessage::Watch { scale: 1.0 });
    for _ in 0..300 {
        quick.picture();
    }
    m.unknob("flood");
    // Every picture the slow one gets follows from the last, or is whole.
    let number = |bytes: &[u8]| u32::from_be_bytes(bytes[bytes.len() - 4..].try_into().unwrap());
    let (mut last, mut starts) = (None, 0);
    while starts < 2 {
        let picture = slow.picture();
        let n = number(&picture.bytes);
        if picture.keyframe {
            starts += 1;
        } else if let Some(last) = last {
            assert_eq!(n, last + 1, "a picture was left out");
        }
        last = Some(n);
    }
}

#[test]
fn a_finger_that_is_down_makes_everyone_else_wait() {
    let m = Machine::new(1);
    let sim = started(&ask("iPhone 17"));
    let (mut pane, mut agent) = (Client::connect(&sim), Client::connect(&sim));
    pane.input(touch(TouchPhase::Down, 10.0, 10.0)).unwrap();
    agent.send(7, SimInput::Text { text: "hello".into() });
    pane.input(touch(TouchPhase::Move, 20.0, 900.0)).unwrap();
    assert!(!m.done("input").iter().any(|l| l.contains("hello")));
    pane.input(touch(TouchPhase::Up, 20.0, 30.0)).unwrap();
    agent.answer(7).unwrap();
    let mut done = m.done("input");
    done.remove(0); // The harmless key a host opens with.
    assert_eq!(done, ["input Down(10,10) Move(20,800) Up(20,30)", "input Text(\"hello\")"], "a drag stops at the edge");

    // A client that goes away has its finger lifted, and the queue goes on.
    pane.input(touch(TouchPhase::Down, 5.0, 6.0)).unwrap();
    agent.send(8, SimInput::Tap { x: 1.0, y: 2.0 });
    drop(pane);
    agent.answer(8).unwrap();
    assert_eq!(m.done("input")[3..], ["input Down(5,6) Up(5,6)", "input Down(1,2) Up(1,2)"]);
}

#[test]
fn a_touch_goes_where_the_turned_screen_shows_it() {
    let m = Machine::new(1);
    let sim = started(&ask("iPhone 17"));
    let mut client = Client::connect(&sim);
    let screen = client.rotate(SimOrientation::LandscapeRight);
    assert_eq!((screen.width, screen.height, screen.turn), (800.0, 400.0, 270));
    client.input(SimInput::Tap { x: 700.0, y: 30.0 }).unwrap();
    assert_eq!(m.done("input").last().unwrap(), "input Down(370,700) Up(370,700)");
    let refused = client.input(SimInput::Tap { x: 30.0, y: 700.0 }).unwrap_err();
    assert_eq!(refused, "(30, 700) isn't on the screen, which is 800 by 400 points");
}

#[test]
fn a_turn_is_done_when_the_screen_has_turned() {
    let m = Machine::new(1);
    let sim = started(&ask("iPhone 17"));
    let mut client = Client::connect(&sim);
    m.knob("slow-turn", "1200");
    client.send(1, SimInput::Rotate { to: SimOrientation::LandscapeRight });
    // Only on the screen once it is sideways. It waits for the turn.
    client.send(2, SimInput::Tap { x: 700.0, y: 30.0 });
    client.answer(1).unwrap();
    client.answer(2).unwrap();
    assert_eq!(m.done("input").last().unwrap(), "input Down(370,700) Up(370,700)");
}

#[test]
fn a_turn_too_slow_to_wait_for_is_still_heard_of() {
    let m = Machine::new(1);
    let sim = started(&ask("iPhone 17"));
    let mut client = Client::connect(&sim);
    m.knob("slow-turn", "7000");
    client.send(1, SimInput::Rotate { to: SimOrientation::LandscapeRight });
    client.answer(1).unwrap();
    let screen = client.status(|s| s.screen.is_some_and(|s| s.width > s.height)).screen;
    assert_eq!(screen.unwrap().turn, 270);
}

#[test]
fn a_screen_an_app_has_turned_is_noticed_with_nobody_watching() {
    let m = Machine::new(1);
    let sim = started(&ask("iPhone 17"));
    let mut client = Client::connect(&sim);
    m.knob("sideways", "");
    client.input(SimInput::Tap { x: 700.0, y: 30.0 }).unwrap();
    client.send(2, SimInput::Tap { x: 30.0, y: 700.0 });
    assert_eq!(client.answer(2).unwrap_err(), "(30, 700) isn't on the screen, which is 800 by 400 points");
    let mut other = Client::connect(&sim);
    assert_eq!(other.status(|_| true).screen.unwrap().width, 800.0, "and everyone is told");
}

#[test]
fn input_that_makes_no_sense_or_fails_is_refused_with_why() {
    let m = Machine::new(1);
    let sim = started(&ask("iPhone 17"));
    let mut client = Client::connect(&sim);
    for (input, why) in [
        (touch(TouchPhase::Up, 1.0, 1.0), "no finger is down"),
        (SimInput::Pinch { x: 1.0, y: 1.0, scale: 0.0, millis: 9 }, "can't pinch"),
        (SimInput::Keys { codes: vec![] }, "between 1 and 10 keys"),
        (SimInput::Swipe { from: (0.0, 0.0), to: (1.0, 1.0), millis: u32::MAX }, "too long"),
        (SimInput::Unknown, "older than its client"),
    ] {
        let refused = client.input(input).unwrap_err();
        assert!(refused.contains(why), "{refused}");
    }
    m.knob("fail-input", "the device is asleep");
    assert_eq!(client.input(SimInput::Tap { x: 1.0, y: 1.0 }).unwrap_err(), "the device is asleep");
}

#[test]
fn a_connection_that_breaks_is_made_again_under_the_same_clients() {
    let m = Machine::new(1);
    let sim = started(&ask("iPhone 17"));
    let mut client = Client::connect(&sim);
    client.say(ClientMessage::Watch { scale: 1.0 });
    client.picture();
    m.knob("drop-link", "");
    m.wait("a second connection", || m.done("connect").len() == 2);
    m.wait("the screen to come back", || m.done("watch").len() == 2);
    client.until(|f| matches!(f, SimFrame::Picture(p) if p.keyframe).then_some(()));
    client.input(SimInput::Tap { x: 1.0, y: 1.0 }).unwrap();
    assert_eq!(m.done("boot").len(), 1, "the device itself went on");
}

#[test]
fn a_capture_that_fails_is_tried_again_until_it_works() {
    let m = Machine::new(1);
    let sim = started(&ask("iPhone 17"));
    m.knob("fail-watch", "the encoder is busy");
    let mut client = Client::connect(&sim);
    client.say(ClientMessage::Watch { scale: 1.0 });
    m.wait("two tries", || m.done("watch").len() >= 2);
    m.unknob("fail-watch");
    assert!(client.picture().keyframe);
    let log = std::fs::read_to_string(sim.paths().unwrap().log()).unwrap();
    assert_eq!(log.matches("the encoder is busy").count(), 1, "said once, not at every try: {log}");
}

#[test]
fn a_host_that_is_killed_is_replaced_and_takes_the_device_over() {
    let m = Machine::new(1);
    let sim = started(&ask("iPhone 17"));
    m.kill_host(&sim.id);
    assert!(m.is_on("A"), "the device goes on without it");
    let project = common::project();
    // The launch it died from was a while ago.
    shelbi_state::simulators::update_simulator(&sim.id, |s| s.launched_at -= chrono::Duration::seconds(60)).unwrap();
    let mut state = Default::default();
    sims::tick(&project, &mut state);
    let paths = sim.paths().unwrap();
    m.wait("another host", || paths.host_alive() && std::os::unix::net::UnixStream::connect(paths.sock()).is_ok());
    let mut client = Client::connect(&sim);
    client.status(|s| s.phase == SimPhase::Running);
    client.input(SimInput::Tap { x: 1.0, y: 1.0 }).unwrap();
    assert_eq!(m.done("boot").len(), 1, "taken over, not started again");
    assert_eq!(sims::find(&sim.id).unwrap().relaunches, 1);

    // One that keeps dying is given up, and its device let go.
    m.kill_host(&sim.id);
    shelbi_state::simulators::update_simulator(&sim.id, |s| {
        s.launched_at -= chrono::Duration::seconds(60);
        s.relaunches = 3;
    })
    .unwrap();
    sims::tick(&project, &mut state);
    assert_eq!(m.wait_failed(&sim.id), "its host process kept ending");
    assert!(!m.is_on("A"));
}

#[test]
fn a_machine_that_cant_do_video_says_so_and_still_shows_the_screen() {
    let m = Machine::new(1);
    m.knob("unsupported", "Needs a newer Xcode.");
    let sim = started(&ask("iPhone 17"));
    let mut client = Client::connect(&sim);
    let view = client.status(|s| s.phase == SimPhase::Running).view;
    assert!(!view.video && !view.input);
    assert_eq!(view.why.as_deref(), Some("Needs a newer Xcode."));
    assert_eq!(client.input(SimInput::Tap { x: 1.0, y: 1.0 }).unwrap_err(), "Needs a newer Xcode.");
    client.say(ClientMessage::Screenshot { seq: 4 });
    let image = client.until(|f| match f {
        SimFrame::Image(image) => Some(image),
        _ => None,
    });
    assert!(image.seq == 4 && image.png.starts_with(b"\x89PNG"));

    // Its settings need no touch.
    client.input(SimInput::Appearance { dark: true }).unwrap();
    client.input(SimInput::TextSize { size: SimTextSize::ExtraLarge }).unwrap();
    assert_eq!(m.done("ui"), ["ui A Appearance { dark: true }", "ui A TextSize(ExtraLarge)"]);
}

#[test]
fn a_host_told_to_go_leaves_the_device_and_closes_its_capture() {
    let m = Machine::new(1);
    let sim = started(&ask("iPhone 17"));
    let mut client = Client::connect(&sim);
    client.say(ClientMessage::Watch { scale: 1.0 });
    client.picture();
    let pid = common::host_pid_of(&m, &sim.id);
    shelbi_core::platform::send_signal(pid, libc::SIGTERM).unwrap();
    let until = Instant::now() + Duration::from_secs(30);
    while sim.paths().unwrap().host_alive() {
        assert!(Instant::now() < until, "{}", m.tell());
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(m.is_on("A") && m.done("shutdown").is_empty());
    let ops = m.ops();
    assert_eq!(ops[ops.len() - 2..], ["unwatch A", "close A"]);
}
