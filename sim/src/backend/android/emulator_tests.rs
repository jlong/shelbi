use std::sync::{Arc, Mutex};

use tokio::net::TcpListener;

use super::*;
#[path = "../../../tests/common/pretend_emulator.rs"]
mod pretend;

const PHONE: Shape = Shape { width: 1080, height: 2400, density: 420 };

/// A pretend emulator, and what was done to it.
async fn emulator() -> (Emulator, Arc<Mutex<Vec<String>>>) {
    let done: Arc<Mutex<Vec<String>>> = Arc::default();
    let tell = done.clone();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let grpc = listener.local_addr().unwrap().port();
    tokio::spawn(pretend::Pretend::new(Arc::new(move |line| tell.lock().unwrap().push(line))).serve(listener));
    (Emulator::connect(&run(grpc, pretend::TOKEN)).await.unwrap(), done)
}

fn run(grpc: u16, token: &str) -> Run {
    Run { pid: 1, started: String::new(), console: 5600, grpc, token: token.into() }
}

/// What reached the device of `events`, sent as one gesture.
async fn sent(events: Vec<Event>, turned: u16) -> Vec<String> {
    let (emulator, done) = emulator().await;
    let mut fingers = emulator.open_input(PHONE, turned);
    for event in events {
        fingers.send(event).await.unwrap();
    }
    Box::new(fingers).finish().await.unwrap();
    let mut done = done.lock().unwrap().clone();
    assert_eq!(done.pop().as_deref(), Some("closed"), "all of it has arrived");
    done
}

#[tokio::test]
async fn every_call_says_the_password() {
    let (emulator, _) = emulator().await;
    assert!(emulator.booted().await.unwrap());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let grpc = listener.local_addr().unwrap().port();
    tokio::spawn(pretend::Pretend::new(Arc::new(|_| {})).serve(listener));
    let other = Emulator::connect(&run(grpc, "guess")).await.unwrap();
    assert!(other.booted().await.unwrap_err().to_string().contains("no token"));
}

/// The spike's measurements: on W by H, a touch at the shown (x, y) is
/// (W - y, x) turned 90 degrees, and (y, H - x) turned 270.
#[test]
fn a_touch_goes_to_the_screen_held_upright() {
    let at = |turned, points: (f64, f64)| pixel(PHONE, turned, points);
    assert_eq!(at(0, (100.0, 40.0)), (263, 105));
    assert_eq!(at(90, (100.0, 40.0)), (1080 - 105, 263));
    assert_eq!(at(270, (100.0, 40.0)), (105, 2400 - 263 + 1), "half a pixel rounds up");
    assert_eq!(at(180, (100.0, 40.0)), (818, 2295));
    // The far corner is the last pixel, not one past it.
    assert_eq!(at(0, (411.5, 914.3)), (1079, 2399));
    assert_eq!(at(90, (0.0, 0.0)), (1079, 0));
}

#[tokio::test]
async fn fingers_come_down_move_and_are_lifted() {
    let touch = |phase, x, y| Event::Touch { phase, x, y };
    let one = vec![touch(TouchPhase::Down, 80.0, 40.0), touch(TouchPhase::Move, 160.0, 40.0), touch(TouchPhase::Up, 160.0, 40.0)];
    assert_eq!(sent(one, 0).await, ["touch 0@210,105", "touch 0@420,105", "touch 0@420,105 up"]);
    let both = |phase, at| Event::TwoTouch { phase, at };
    let two = vec![both(TouchPhase::Down, [(80.0, 40.0), (160.0, 40.0)]), both(TouchPhase::Up, [(80.0, 40.0), (240.0, 40.0)])];
    assert_eq!(sent(two, 0).await, ["touch 0@210,105 1@420,105", "touch 0@210,105 up 1@630,105 up"]);
}

#[tokio::test]
async fn a_swipe_and_a_pinch_are_drawn_from_end_to_end() {
    let swipe = sent(vec![Event::Swipe { from: (80.0, 40.0), to: (80.0, 240.0), millis: 100 }], 0).await;
    assert_eq!((swipe[0].as_str(), swipe.last().unwrap().as_str()), ("touch 0@210,105", "touch 0@210,630 up"));
    assert!(swipe.len() >= 4, "through places between: {swipe:?}");
    // Around the middle, as wide as the screen has room for, and no wider.
    let pinch = sent(vec![Event::Pinch { x: 205.0, y: 457.0, scale: 2.0, millis: 60 }], 0).await;
    assert_eq!(pinch[0], "touch 0@538,600 1@538,1799");
    assert_eq!(pinch.last().unwrap(), "touch 0@538,0 up 1@538,2399 up");
}

#[tokio::test]
async fn what_a_keyboard_has_is_typed_and_the_rest_is_pasted() {
    assert_eq!(sent(vec![Event::Text("Hi\n!".into())], 0).await, [r#"text "H""#, r#"text "i""#, r#"text "\n""#, r#"text "!""#]);
    let paste = |text: &str| vec![format!("clipboard {text:?}"), "keypress Paste".to_string()];
    for text in ["héllo", "日本 ✓", &"long ".repeat(30)] {
        assert_eq!(sent(vec![Event::Text(text.into())], 0).await, paste(text));
    }
}

#[tokio::test]
async fn keys_and_buttons_are_held_and_let_go() {
    let key = |code, down| Event::Key { code, down };
    assert_eq!(sent(vec![key(225, true), key(4, true), key(4, false), key(225, false)], 0).await, [
        "keydown 0x700e1", "keydown 0x70004", "keyup 0x70004", "keyup 0x700e1",
    ]);
    for (button, name) in [(SimButton::Back, "GoBack"), (SimButton::Home, "GoHome"), (SimButton::Recents, "AppSwitch"), (SimButton::Lock, "Power")] {
        let press = [true, false].map(|down| Event::Button { button, down }).to_vec();
        assert_eq!(sent(press, 0).await, [format!("keydown {name}"), format!("keyup {name}")]);
    }
    let (emulator, _) = emulator().await;
    let siri = emulator.open_input(PHONE, 0).send(Event::Button { button: SimButton::Siri, down: true }).await;
    assert!(siri.unwrap_err().to_string().contains("no Siri"));
}

#[tokio::test]
async fn the_device_is_turned_and_says_so() {
    let (emulator, done) = emulator().await;
    for degrees in [90, 270, 0] {
        emulator.turn(degrees).await.unwrap();
        assert_eq!(emulator.turned().await.unwrap(), degrees);
    }
    assert_eq!(*done.lock().unwrap(), ["turned 90", "turned -90", "turned 0"]);
}

/// The live screen, through the shared file and the Mac's encoder.
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[tokio::test(flavor = "multi_thread")]
async fn the_screen_is_live_and_starts_over_when_it_turns() {
    use crate::backend::android::video::{Kept, Video};
    use crate::backend::Pictures;
    let (emulator, _) = emulator().await;
    let dir = tempfile::tempdir().unwrap();
    let encoder = Kept::default();
    encoder.warm(PHONE);
    for _ in 0..2 {
        let mut video = Video::start(&emulator, encoder.clone(), PHONE, 0.5, dir.path()).await.unwrap();
        let first = video.next().await.unwrap().unwrap();
        assert!(first.keyframe && crate::h264::sequence(&first.bytes).is_some(), "a viewer can start here");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0, "the shared file has no name any more");
        // One that isn't waited for isn't lost: it is what comes next.
        let _ = tokio::time::timeout(Duration::from_millis(1), video.next()).await;
        assert!(!video.next().await.unwrap().unwrap().keyframe);
        emulator.turn(90).await.unwrap();
        let upright = crate::h264::sequence(&first.bytes).unwrap().to_vec();
        let turned = loop {
            let picture = video.next().await.unwrap().unwrap();
            if picture.keyframe {
                break picture;
            }
        };
        assert_ne!(crate::h264::sequence(&turned.bytes).unwrap(), upright, "of another size");
        emulator.turn(0).await.unwrap();
        Box::new(video).stop().await;
    }
}
