use chrono::Duration as Ago;
use crossterm::event::{KeyCode, KeyModifiers};
use std::time::Duration;

use super::*;

/// The plan's setup: devbox, mac2 (already in the project) and ohmacky, which
/// was last seen two hours ago.
pub(crate) fn plan_peers() -> Vec<TailnetPeer> {
    let peer = |name: &str, os: &str| TailnetPeer {
        name: name.into(),
        os: os.into(),
        host: name.into(),
        state: PeerState::Online,
        ..TailnetPeer::default()
    };
    vec![
        peer("devbox", "linux"),
        TailnetPeer { added: true, ..peer("mac2", "macOS") },
        TailnetPeer {
            state: PeerState::Offline,
            last_seen: Some(Utc::now() - Ago::minutes(125)),
            ..peer("ohmacky", "linux")
        },
    ]
}

pub(crate) fn reader(peers: Vec<TailnetPeer>) -> PeersReader {
    Arc::new(move || peers.clone())
}

/// A picker whose first reading of `peers` is in.
pub(crate) fn picker(peers: Vec<TailnetPeer>) -> TailnetPicker {
    let mut picker = TailnetPicker::new(reader(peers));
    read(&mut picker, Instant::now());
    picker
}

/// Start the reading due at `now` and wait for it.
fn read(picker: &mut TailnetPicker, now: Instant) {
    picker.poll(now);
    assert!(picker.reading.is_some(), "a reading starts");
    let deadline = Instant::now() + Duration::from_secs(5);
    while picker.reading.is_some() {
        assert!(Instant::now() < deadline, "the reading lands");
        picker.poll(now);
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn press(picker: &mut TailnetPicker, code: KeyCode) -> Took {
    picker.key(KeyEvent::new(code, KeyModifiers::NONE))
}

fn ctrl_t(picker: &mut TailnetPicker) -> Took {
    picker.key(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::CONTROL))
}

fn text(picker: &TailnetPicker, width: usize) -> Vec<String> {
    let mut out: FormLines<Row> = FormLines::new(width);
    picker.lines(&mut out, Utc::now(), |row| row);
    let lines = out.lines.iter().map(|l| l.spans.iter().map(|s| s.content.as_ref()).collect::<String>());
    lines.map(|l| l.trim_end().to_string()).collect()
}

#[test]
fn the_list_opens_moves_picks_and_closes() {
    let mut picker = picker(plan_peers());
    assert_eq!(text(&picker, 60), [HINT]);
    assert_eq!(press(&mut picker, KeyCode::Down), Took::Pass, "closed, every other key is the form's");
    assert_eq!(ctrl_t(&mut picker), Took::Moved);
    assert_eq!(
        text(&picker, 60),
        [
            OPEN_HINT,
            " ● devbox   Linux  devbox",
            " ● mac2     macOS  mac2     Added",
            " ○ ohmacky  Linux  ohmacky  offline · last seen 2h ago",
        ]
    );
    assert_eq!(picker.focus(), Some(Row::Peer(0)));
    assert_eq!(press(&mut picker, KeyCode::Down), Took::Moved);
    assert_eq!(picker.focus(), Some(Row::Peer(2)), "past the one that's added");
    let Took::Picked(peer) = press(&mut picker, KeyCode::Enter) else {
        panic!("Enter picks");
    };
    assert_eq!(peer.host, "ohmacky", "an offline machine can be picked");
    assert!(!picker.is_open());

    for close in [KeyCode::Esc, KeyCode::Tab, KeyCode::Char('d')] {
        ctrl_t(&mut picker);
        let want = if close == KeyCode::Esc { Took::Moved } else { Took::Pass };
        assert_eq!(press(&mut picker, close), want, "{close:?}");
        assert!(!picker.is_open(), "{close:?}");
    }
    ctrl_t(&mut picker);
    ctrl_t(&mut picker);
    assert!(!picker.is_open(), "Ctrl+T again closes it");
}

#[test]
fn without_machines_there_is_no_hint_and_the_chord_does_nothing() {
    let mut picker = picker(Vec::new());
    assert!(text(&picker, 60).is_empty());
    assert_eq!(ctrl_t(&mut picker), Took::Pass);
    assert!(!picker.is_open());
}

#[test]
fn the_machines_are_read_again_on_the_poll_interval() {
    let mut picker = picker(plan_peers());
    let soon = picker.due - Duration::from_secs(1);
    picker.poll(soon);
    assert!(picker.reading.is_none());
    ctrl_t(&mut picker);
    picker.reader = reader(Vec::new());
    let due = picker.due;
    read(&mut picker, due);
    assert!(!picker.is_open() && text(&picker, 60).is_empty(), "Tailscale stopped");
}

#[test]
fn a_narrow_form_keeps_the_names_and_drops_the_rest_in_turn() {
    let mut picker = picker(plan_peers());
    ctrl_t(&mut picker);
    let last = |w: usize| text(&picker, w).pop().unwrap();
    for (from, to, want) in [
        (55, 60, " ○ ohmacky  Linux  ohmacky  offline · last seen 2h ago"),
        (36, 54, " ○ ohmacky  Linux  ohmacky  offline"),
        (29, 35, " ○ ohmacky  ohmacky  offline"),
        (20, 28, " ○ ohmacky  offline"),
        (11, 19, " ○ ohmacky"),
        (9, 9, " ○ ohma…"),
    ] {
        assert_eq!((last(from), last(to)), (want.into(), want.into()), "{from} to {to}");
    }
    for w in 0..61 {
        for line in text(&picker, w) {
            assert!(panel::display_width(&line) <= w.max(Columns::FRAME), "{w}: {line:?}");
        }
    }
}

#[test]
fn machines_without_the_shelbi_tag_come_under_a_heading() {
    let mut peers = plan_peers();
    peers[0].tagged = true;
    let mut picker = picker(peers);
    ctrl_t(&mut picker);
    let shown = text(&picker, 60);
    assert!(shown[1].contains("devbox"), "{shown:#?}");
    assert_eq!(shown[2], " Other machines");
    assert!(shown[3].contains("mac2"));
}

#[test]
fn a_long_list_shows_a_few_machines_around_the_selected_one() {
    let many = (0..40).map(|i| TailnetPeer { name: format!("m{i:02}"), host: format!("m{i:02}"), ..TailnetPeer::default() });
    let mut picker = picker(many.collect());
    ctrl_t(&mut picker);
    let shown = text(&picker, 60);
    assert_eq!(shown.len(), 2 + MOST_SHOWN);
    assert_eq!(shown.last().unwrap(), " 1–8 of 40");
    for _ in 0..50 {
        press(&mut picker, KeyCode::Down);
    }
    let shown = text(&picker, 60);
    assert!(shown[MOST_SHOWN].contains("m39"), "{shown:#?}");
    assert_eq!(shown.last().unwrap(), " 33–40 of 40");
}

#[test]
fn a_click_opens_the_list_and_picks_but_not_an_added_machine() {
    let mut picker = picker(plan_peers());
    assert_eq!(picker.click(Row::Hint), Took::Moved);
    assert_eq!(picker.click(Row::Peer(1)), Took::Moved);
    assert!(picker.is_open());
    assert!(matches!(picker.click(Row::Peer(0)), Took::Picked(p) if p.host == "devbox"));
}
