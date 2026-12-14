//! ⌘` across windows and machines (`cmd-backtick-machines`): the app's
//! most-recently-used places, walked from the keys of any window. A place is
//! a window on a machine; a single ⌘` goes back to the last one, holding ⌘
//! walks further, letting go commits, ⇧⌘` walks the other way, and a quick
//! double tap opens the machine switcher's menu where the walk began.
//!
//! The far host is a [`FarHost`] reached as the app reaches a real one;
//! the double tap is timed by a clock the test moves.

use std::cell::Cell;
use std::time::{Duration, Instant};

use gpui::{Modifiers, TestAppContext};
use shelbi_app::launch::machines::MachineId;
use shelbi_app::launch::remote::RemoteError;

use super::machine_tests::{machines, open_far_in};
use super::places::{recent_places, set_place_clock, walking};
use super::remote_tests::reach;
use super::window_tests::{draw, frame, open_at, read, tearoff_fixture, update, vcx, Fixture};
use super::*;
use crate::places::Place;
use crate::remote_fixture::{FarHost, HOST};

fn devbox() -> MachineId {
    MachineId::Host(HOST.into())
}

/// A clock the test moves, timing the double tap.
struct Clock(Rc<Cell<Instant>>);

impl Clock {
    fn install(cx: &mut TestAppContext) -> Self {
        let now = Rc::new(Cell::new(Instant::now()));
        let read = now.clone();
        cx.update(|cx| set_place_clock(Rc::new(move || read.get()), cx));
        Self(now)
    }

    fn pass(&self, ms: u64) {
        self.0.set(self.0.get() + Duration::from_millis(ms));
    }
}

fn place_keys(backward: bool) -> String {
    let chord = if backward {
        crate::keys::next_place_chord()
    } else {
        crate::keys::previous_place_chord()
    };
    crate::menus::tree::keystroke(&chord).expect("a keystroke")
}

/// The app modifiers held, as a walk starts (⌘, Ctrl+Shift on Linux).
fn app_mods() -> Modifiers {
    if crate::keys::MAC {
        Modifiers::command()
    } else {
        Modifiers { control: true, shift: true, ..Modifiers::default() }
    }
}

/// Tap ⌘` (`backward`: ⇧⌘`) in `h`, ⌘ held after.
fn tap_in(cx: &mut TestAppContext, h: WindowHandle<ShelbiWindow>, backward: bool) {
    let mut v = vcx(cx, h);
    v.simulate_modifiers_change(app_mods());
    v.simulate_keystrokes(&place_keys(backward));
    cx.run_until_parked();
}

/// Let go of ⌘ in `h`.
fn release_in(cx: &mut TestAppContext, h: WindowHandle<ShelbiWindow>) {
    vcx(cx, h).simulate_modifiers_change(Modifiers::none());
    cx.run_until_parked();
}

/// Tap in the window in front, then let go: a single ⌘`.
fn single(cx: &mut TestAppContext, backward: bool) {
    let h = front(cx).expect("a window in front");
    tap_in(cx, h, backward);
    let h = front(cx).expect("a window in front");
    release_in(cx, h);
}

fn front(cx: &mut TestAppContext) -> Option<WindowHandle<ShelbiWindow>> {
    cx.update(|cx| cx.active_window().and_then(|w| w.downcast::<ShelbiWindow>()))
}

fn activate(cx: &mut TestAppContext, h: WindowHandle<ShelbiWindow>) {
    update(cx, h, |_, window, _| window.activate_window());
    cx.run_until_parked();
}

fn machine_of(cx: &mut TestAppContext, h: WindowHandle<ShelbiWindow>) -> MachineId {
    read(cx, h, |w, _| w.machine.clone())
}

fn place(h: WindowHandle<ShelbiWindow>, machine: MachineId) -> Place<WindowId> {
    Place::new(h.window_id(), machine)
}

fn recent(cx: &mut TestAppContext) -> Vec<Place<WindowId>> {
    cx.update(|cx| recent_places(cx))
}

fn is_walking(cx: &mut TestAppContext) -> bool {
    cx.update(|cx| walking(cx))
}

/// Local windows a, b and c on alpha, visited a, b, c (c in front).
fn three_windows(cx: &mut TestAppContext) -> (Fixture, [WindowHandle<ShelbiWindow>; 3]) {
    let f = tearoff_fixture(cx, &["alpha"]);
    let a = open_at(cx, &f, "alpha", 0, frame(0.0, 0.0), &["alpha"]);
    let b = open_at(cx, &f, "alpha", 1, frame(1000.0, 0.0), &["alpha"]);
    let c = open_at(cx, &f, "alpha", 2, frame(2000.0, 0.0), &["alpha"]);
    for h in [a, b, c] {
        activate(cx, h);
    }
    (f, [a, b, c])
}

/// A window on alpha, visited on this Mac and then on devbox, where it is
/// left.
fn one_window_two_machines(cx: &mut TestAppContext, tag: &str) -> (Fixture, FarHost, WindowHandle<ShelbiWindow>) {
    let f = tearoff_fixture(cx, &["alpha"]);
    let far = FarHost::new(tag);
    reach(cx, &far);
    let a = open_at(cx, &f, "alpha", 0, frame(0.0, 0.0), &["alpha"]);
    activate(cx, a);
    open_far_in(cx, &far, a);
    assert_eq!(machine_of(cx, a), devbox());
    (f, far, a)
}

#[gpui::test]
fn a_single_tap_flips_between_the_last_two_windows_with_no_remote(cx: &mut TestAppContext) {
    let _clock = Clock::install(cx);
    let (_f, [a, b, c]) = three_windows(cx);
    assert_eq!(recent(cx)[..3], [place(c, MachineId::Local), place(b, MachineId::Local), place(a, MachineId::Local)]);
    single(cx, false);
    assert_eq!(front(cx), Some(b));
    assert!(!is_walking(cx));
    assert_eq!(recent(cx)[0], place(b, MachineId::Local), "the landing place is the newest");
    single(cx, false);
    assert_eq!(front(cx), Some(c), "and back");
    // Nothing switched machine: no remote is in use.
    for h in [a, b, c] {
        assert_eq!(machine_of(cx, h), MachineId::Local);
    }
}

#[gpui::test]
fn holding_walks_further_back_release_commits_and_shift_walks_forward(cx: &mut TestAppContext) {
    let clock = Clock::install(cx);
    let (_f, [a, b, c]) = three_windows(cx);
    tap_in(cx, c, false);
    assert_eq!(front(cx), Some(b));
    clock.pass(500);
    tap_in(cx, b, false);
    assert_eq!(front(cx), Some(a), "the third most recent");
    assert!(is_walking(cx), "⌘ still held");
    assert_eq!(recent(cx)[0], place(c, MachineId::Local), "nothing committed yet");
    // ⇧⌘` steps back toward the start.
    clock.pass(500);
    tap_in(cx, a, true);
    assert_eq!(front(cx), Some(b));
    // Shift coming up alone doesn't end the walk.
    vcx(cx, b).simulate_modifiers_change(app_mods());
    cx.run_until_parked();
    assert!(is_walking(cx));
    release_in(cx, b);
    assert!(!is_walking(cx));
    assert_eq!(recent(cx)[..3], [place(b, MachineId::Local), place(c, MachineId::Local), place(a, MachineId::Local)]);
    // A first ⇧⌘` goes to the oldest place.
    single(cx, true);
    assert_eq!(front(cx), Some(a));
}

#[gpui::test]
fn without_the_switcher_a_quick_second_tap_just_walks(cx: &mut TestAppContext) {
    let clock = Clock::install(cx);
    let (_f, [a, b, c]) = three_windows(cx);
    tap_in(cx, c, false);
    clock.pass(100);
    tap_in(cx, b, false);
    assert_eq!(front(cx), Some(a), "a double tap does nothing extra");
    assert!(!read(cx, a, |w, _| w.switcher.is_open()));
    release_in(cx, a);
    assert_eq!(recent(cx)[0], place(a, MachineId::Local));
}

#[gpui::test]
fn a_tap_flips_one_window_between_its_machines(cx: &mut TestAppContext) {
    let _clock = Clock::install(cx);
    let (_f, _far, a) = one_window_two_machines(cx, "pl-flip");
    assert_eq!(recent(cx)[..2], [place(a, devbox()), place(a, MachineId::Local)]);
    let tabs_on_devbox = read(cx, a, |w, _| w.tabs.order().to_vec());
    single(cx, false);
    assert_eq!(machine_of(cx, a), MachineId::Local, "switched as a switcher pick does");
    assert!(read(cx, a, |w, _| w.tabs.order().iter().any(|t| t == "alpha")), "this Mac's tabs back");
    assert_eq!(recent(cx)[0], place(a, MachineId::Local));
    single(cx, false);
    assert_eq!(machine_of(cx, a), devbox(), "and back to devbox");
    assert_eq!(read(cx, a, |w, _| w.tabs.order().to_vec()), tabs_on_devbox, "its tabs restored");
}

#[gpui::test]
fn a_walk_goes_across_windows_and_machines(cx: &mut TestAppContext) {
    let clock = Clock::install(cx);
    let (f, _far, a) = one_window_two_machines(cx, "pl-across");
    // Window b on this Mac, in front: places b@mac, a@devbox, a@mac.
    let b = open_at(cx, &f, "alpha", 1, frame(1000.0, 0.0), &["alpha"]);
    activate(cx, b);
    assert_eq!(recent(cx)[..3], [place(b, MachineId::Local), place(a, devbox()), place(a, MachineId::Local)]);
    single(cx, false);
    assert_eq!(front(cx), Some(a));
    assert_eq!(machine_of(cx, a), devbox(), "a comes forward as it is");
    single(cx, false);
    assert_eq!(front(cx), Some(b));
    // Hold and walk to a@mac, the third place: a switches.
    tap_in(cx, b, false);
    clock.pass(400);
    tap_in(cx, a, false);
    assert_eq!(front(cx), Some(a));
    assert_eq!(machine_of(cx, a), MachineId::Local);
    release_in(cx, a);
    assert_eq!(recent(cx)[0], place(a, MachineId::Local));
}

#[gpui::test]
fn a_window_the_walk_passed_through_is_put_back(cx: &mut TestAppContext) {
    let clock = Clock::install(cx);
    let (f, _far, a) = one_window_two_machines(cx, "pl-put-back");
    // a back on this Mac, then b in front: b@mac, a@mac, a@devbox.
    single(cx, false);
    assert_eq!(machine_of(cx, a), MachineId::Local);
    let b = open_at(cx, &f, "alpha", 1, frame(1000.0, 0.0), &["alpha"]);
    activate(cx, b);
    assert_eq!(recent(cx)[..3], [place(b, MachineId::Local), place(a, MachineId::Local), place(a, devbox())]);
    // Walk b → a@mac → a@devbox → round to b, and let go on b.
    tap_in(cx, b, false);
    clock.pass(400);
    tap_in(cx, a, false);
    assert_eq!(machine_of(cx, a), devbox(), "passing through switches it");
    clock.pass(400);
    tap_in(cx, a, false);
    assert_eq!(front(cx), Some(b));
    release_in(cx, b);
    assert_eq!(machine_of(cx, a), MachineId::Local, "put back where the walk found it");
    assert_eq!(recent(cx)[0], place(b, MachineId::Local));
}

#[gpui::test]
fn closed_windows_and_red_or_disconnected_remotes_are_skipped(cx: &mut TestAppContext) {
    let _clock = Clock::install(cx);
    let (f, _far, a) = one_window_two_machines(cx, "pl-skip");
    single(cx, false);
    // Window b, then a in front again: a@mac, b@mac, a@devbox.
    let b = open_at(cx, &f, "alpha", 1, frame(1000.0, 0.0), &["alpha"]);
    activate(cx, b);
    activate(cx, a);
    // devbox goes red: a@devbox is skipped, so ⌘` from a goes to b.
    let registry = machines(cx);
    cx.update(|cx| registry.update(cx, |r, cx| r.fail_now(HOST, RemoteError::DaemonStopped { host: HOST.into() }, cx)));
    cx.run_until_parked();
    assert_eq!(recent(cx)[..3], [place(a, MachineId::Local), place(b, MachineId::Local), place(a, devbox())]);
    single(cx, false);
    assert_eq!(front(cx), Some(b));
    single(cx, false);
    assert_eq!(front(cx), Some(a));
    assert_eq!(machine_of(cx, a), MachineId::Local, "never to the red machine");
    // Disconnected: the same.
    cx.update(|cx| registry.update(cx, |r, cx| r.disconnect(HOST, cx)));
    cx.run_until_parked();
    single(cx, false);
    assert_eq!(front(cx), Some(b));
    assert_eq!(machine_of(cx, a), MachineId::Local);
    // b closes: a is the only place left, and ⌘` does nothing.
    activate(cx, a);
    cx.update(|cx| b.update(cx, |_, window, _| window.remove_window()).unwrap());
    cx.run_until_parked();
    assert!(recent(cx).iter().all(|p| p.window != b.window_id()));
    tap_in(cx, a, false);
    assert!(!is_walking(cx), "one place: nothing to walk");
    assert_eq!(front(cx), Some(a));
    assert_eq!(machine_of(cx, a), MachineId::Local);
}

#[gpui::test]
fn a_double_tap_opens_the_switcher_menu_where_the_walk_began(cx: &mut TestAppContext) {
    let clock = Clock::install(cx);
    let (_f, _far, a) = one_window_two_machines(cx, "pl-double");
    let before = recent(cx);
    // The first tap switches at once...
    tap_in(cx, a, false);
    assert_eq!(machine_of(cx, a), MachineId::Local);
    // ...and a second inside the double-tap window comes back and opens
    // the menu, the keyboard in it.
    clock.pass(200);
    tap_in(cx, a, false);
    assert_eq!(machine_of(cx, a), devbox(), "back where it began");
    assert!(read(cx, a, |w, _| w.switcher.is_open()), "the machine menu");
    draw(cx, a);
    assert_eq!(
        read(cx, a, |w, _| w.switcher.highlight().and_then(|i| w.switcher.row(i).map(|r| r.id.clone()))),
        Some(devbox()),
        "lit on the window's machine, as from the keys"
    );
    assert!(!is_walking(cx));
    release_in(cx, a);
    assert_eq!(recent(cx), before, "the double tap moved nothing");
    assert!(read(cx, a, |w, _| w.switcher.is_open()), "⌘ coming up leaves the menu open");
    // The menu has the keys: Esc closes it.
    vcx(cx, a).simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(!read(cx, a, |w, _| w.switcher.is_open()));
}

#[gpui::test]
fn a_tap_slower_than_a_double_tap_walks(cx: &mut TestAppContext) {
    let clock = Clock::install(cx);
    let (_f, _far, a) = one_window_two_machines(cx, "pl-slow");
    tap_in(cx, a, false);
    clock.pass(450);
    tap_in(cx, a, false);
    assert_eq!(machine_of(cx, a), devbox(), "round to the start: two places");
    assert!(!read(cx, a, |w, _| w.switcher.is_open()), "no menu");
    release_in(cx, a);
}

#[gpui::test]
fn window_menu_previous_place_steps_once(cx: &mut TestAppContext) {
    use crate::menus::tree::{AppCommand, MenuAction};
    let _clock = Clock::install(cx);
    let (_f, [_a, b, c]) = three_windows(cx);
    let invoke = |cx: &mut TestAppContext, h: WindowHandle<ShelbiWindow>, command: AppCommand| {
        vcx(cx, h).dispatch_action(menus::MenuInvoke { target: MenuAction::App(command), generation: 0 });
        cx.run_until_parked();
    };
    invoke(cx, c, AppCommand::PreviousPlace);
    assert_eq!(front(cx), Some(b));
    assert!(!is_walking(cx), "committed at once");
    invoke(cx, b, AppCommand::PreviousPlace);
    assert_eq!(front(cx), Some(c));
}

