//! ⌘⌘ (`double-tap-cmd`): ⌘ tapped twice on its own opens the machine
//! switcher's menu as ⇧⌘M does, and closes it again. The timing and the
//! missed events are `crate::command_taps`' own tests; these are the
//! window's events: what reaches it, from where, and what cancels it.
//!
//! macOS only: elsewhere the same taps do nothing, which the tests that
//! open the menu check too ([`MAC`]). A focused terminal is in `pane_tests`,
//! a document in `docs_tests`.

use std::cell::Cell;
use std::time::{Duration, Instant};

use gpui::{point, px, Modifiers, MouseButton, MouseMoveEvent, ScrollDelta, ScrollWheelEvent, TestAppContext};
use shelbi_app::launch::machines::{Dot, MachineId};

use super::machine_tests::{machines, open_far_in};
use super::places::set_place_clock;
use super::remote_tests::reach;
use super::window_tests::{bounds_in, draw, frame, open_at, read, tearoff_fixture, update, vcx, Fixture};
use super::*;
use crate::keys::MAC;
use crate::remote_fixture::{FarHost, HOST};
use crate::views::machine_switcher::MenuItem;

gpui::actions!(command_taps_tests, [Taken]);

/// A window on alpha that runs its commands, and the clock its taps are
/// timed by.
struct Rig<'a> {
    cx: &'a mut TestAppContext,
    h: WindowHandle<ShelbiWindow>,
    now: Rc<Cell<Instant>>,
    _f: Fixture,
}

impl<'a> Rig<'a> {
    /// With no remote in use: no switcher.
    fn alone(cx: &'a mut TestAppContext) -> Self {
        let now = Rc::new(Cell::new(Instant::now()));
        let read = now.clone();
        cx.update(|cx| set_place_clock(Rc::new(move || read.get()), cx));
        let f = tearoff_fixture(cx, &["alpha"]);
        let h = open_at(cx, &f, "alpha", 0, frame(0.0, 0.0), &["alpha"]);
        update(cx, h, |w, window, cx| {
            w.tap = None;
            window.activate_window();
            w.focus_handle.focus(window, cx);
        });
        let mut rig = Self { cx, h, now, _f: f };
        rig.draw();
        rig
    }

    /// With devbox held, so the switcher shows.
    fn new(cx: &'a mut TestAppContext) -> Self {
        let mut rig = Self::alone(cx);
        let registry = machines(rig.cx);
        rig.cx.update(|cx| registry.update(cx, |r, cx| r.stage(HOST, Dot::Green, cx)));
        rig.draw();
        rig
    }

    fn draw(&mut self) {
        self.cx.run_until_parked();
        draw(self.cx, self.h);
    }

    fn pass(&self, ms: u64) {
        self.now.set(self.now.get() + Duration::from_millis(ms));
    }

    fn held(&mut self, modifiers: Modifiers) {
        vcx(self.cx, self.h).simulate_modifiers_change(modifiers);
        self.draw();
    }

    /// ⌘ down for 80 ms, and up.
    fn tap(&mut self) {
        self.held(Modifiers::command());
        self.pass(80);
        self.held(Modifiers::none());
    }

    fn double(&mut self) {
        self.tap();
        self.pass(120);
        self.tap();
    }

    fn keys(&mut self, keys: &str) {
        vcx(self.cx, self.h).simulate_keystrokes(keys);
        self.draw();
    }

    /// `key` pressed with ⌘, as fast as a tap.
    fn shortcut(&mut self, key: &str) {
        self.held(Modifiers::command());
        self.pass(40);
        self.keys(key);
        self.pass(40);
        self.held(Modifiers::none());
    }

    fn open(&mut self) -> bool {
        read(self.cx, self.h, |w, _| w.switcher.is_open())
    }

    fn update<R>(&mut self, f: impl FnOnce(&mut ShelbiWindow, &mut Window, &mut Context<ShelbiWindow>) -> R) -> R {
        let r = update(self.cx, self.h, f);
        self.draw();
        r
    }

    /// Nothing opened, and a clean double tap a moment later still does.
    fn assert_cancelled(&mut self, why: &str) {
        assert!(!self.open(), "{why}");
        self.pass(2000);
        self.double();
        assert_eq!(self.open(), MAC, "after {why}, ⌘⌘ works");
        self.pass(2000);
        self.double();
        assert!(!self.open());
        self.pass(2000);
    }
}

#[gpui::test]
fn command_twice_opens_the_menu_on_the_second_release_and_closes_it(cx: &mut TestAppContext) {
    let mut r = Rig::new(cx);
    let before = r.update(|_, window, cx| window.focused(cx));
    r.tap();
    assert!(!r.open(), "one tap");
    r.pass(120);
    r.held(Modifiers::command());
    assert!(!r.open(), "not as it goes down");
    r.pass(80);
    r.held(Modifiers::none());
    assert_eq!(r.open(), MAC);
    if !MAC {
        return;
    }
    // As ⇧⌘M opens it: the window's machine lit, the keys in the menu.
    let lit = |r: &mut Rig| read(r.cx, r.h, |w, _| w.switcher.highlight());
    assert_eq!(lit(&mut r), Some(MenuItem::Machine(0)));
    r.keys("down");
    assert_eq!(lit(&mut r), Some(MenuItem::Machine(1)));
    // Again: closed, the focus where it was.
    r.pass(500);
    r.double();
    assert!(!r.open());
    assert!(r.update(|_, window, cx| window.focused(cx)) == before);
    // ⇧⌘M still opens and closes it.
    r.shortcut("cmd-shift-m");
    assert!(r.open());
    r.shortcut("cmd-shift-m");
    assert!(!r.open());
}

/// The tab bar is beside the element that takes the window's keys, and
/// nothing at all may have the focus.
#[gpui::test]
fn it_works_from_the_sidebar_the_tab_bar_and_with_nothing_focused(cx: &mut TestAppContext) {
    let mut r = Rig::new(cx);
    r.update(|w, window, cx| w.focus_sidebar(window, cx));
    r.double();
    assert_eq!(r.open(), MAC, "the sidebar");
    r.pass(500);
    r.double();
    r.update(|w, window, cx| w.switcher_focus.clone().focus(window, cx));
    r.pass(500);
    r.double();
    assert_eq!(r.open(), MAC, "the switcher's button");
    r.pass(500);
    r.double();
    assert!(!r.open());
    assert!(r.update(|w, window, _| w.switcher_focus.is_focused(window)), "the button has the focus back");
    r.update(|w, window, cx| {
        w.client.set_view(View::Issues);
        w.focus_main(window, cx);
    });
    r.pass(500);
    r.double();
    assert_eq!(r.open(), MAC, "the board");
    r.pass(500);
    r.double();
    // What had the focus is gone (blurred until something takes it).
    r.update(|_, window, cx| window.blur(cx));
    assert!(r.update(|_, window, cx| window.focused(cx)).is_none());
    r.pass(500);
    r.double();
    assert_eq!(r.open(), MAC, "nothing focused");
}

/// The New tab's list takes the keyboard back whenever nothing else has it;
/// the open menu keeps it.
#[gpui::test]
fn the_menu_keeps_the_keyboard_over_the_new_tab(cx: &mut TestAppContext) {
    let mut r = Rig::new(cx);
    r.update(|w, window, cx| w.new_tab(window, cx));
    let on_window = |r: &mut Rig| r.update(|w, window, _| w.focus_handle.is_focused(window));
    assert!(!on_window(&mut r), "the list has it");
    r.double();
    assert_eq!(r.open(), MAC);
    assert_eq!(on_window(&mut r), MAC, "the menu has it");
    r.pass(500);
    r.double();
    assert!(!r.open());
    assert!(!on_window(&mut r), "the list has it back");
}

#[gpui::test]
fn another_key_cancels(cx: &mut TestAppContext) {
    let mut r = Rig::new(cx);
    // Between the taps.
    r.tap();
    r.keys("a");
    r.pass(100);
    r.tap();
    r.assert_cancelled("a key between the taps");
    // ⌘C ⌘V, and a tap then ⌘C.
    r.shortcut("cmd-c");
    r.pass(80);
    r.shortcut("cmd-v");
    r.assert_cancelled("⌘C ⌘V");
    r.tap();
    r.pass(80);
    r.shortcut("cmd-c");
    r.assert_cancelled("a tap, then ⌘C");
}

/// A binding that takes the key (⌘C in a text field) keeps it from every
/// view's key handler.
#[gpui::test]
fn a_shortcut_a_key_binding_takes_cancels_too(cx: &mut TestAppContext) {
    let taken = Rc::new(Cell::new(0));
    let count = taken.clone();
    let mut r = Rig::new(cx);
    r.cx.update(|cx| {
        cx.on_action(move |_: &Taken, _| count.set(count.get() + 1));
        cx.bind_keys(["cmd-c", "cmd-v"].map(|k| gpui::KeyBinding::new(k, Taken, None)));
    });
    r.shortcut("cmd-c");
    r.pass(80);
    r.shortcut("cmd-v");
    assert_eq!(taken.get(), 2, "the bindings ran");
    r.assert_cancelled("⌘C ⌘V taken by bindings");
}

#[gpui::test]
fn another_modifier_cancels(cx: &mut TestAppContext) {
    let mut r = Rig::new(cx);
    let both = Modifiers { shift: true, ..Modifiers::command() };
    r.tap();
    r.pass(80);
    r.held(Modifiers::command());
    r.held(both);
    r.held(Modifiers::command());
    r.held(Modifiers::none());
    r.assert_cancelled("⇧ with the second tap");
    r.tap();
    r.held(Modifiers::shift());
    r.held(Modifiers::none());
    r.tap();
    r.assert_cancelled("⇧ between the taps");
    // The other modifiers alone, twice: nothing on any platform.
    for m in [Modifiers::control(), Modifiers::shift(), Modifiers::alt()] {
        for _ in 0..2 {
            r.held(m);
            r.pass(80);
            r.held(Modifiers::none());
            r.pass(80);
        }
        assert!(!r.open(), "{m:?}");
    }
}

#[gpui::test]
fn the_mouse_cancels(cx: &mut TestAppContext) {
    let mut r = Rig::new(cx);
    // Over the tab bar, outside the main area's element.
    let at = bounds_in(r.cx, r.h, "machine-switcher").expect("the switcher shows").center();
    let empty = point(px(880.0), px(690.0));
    for at in [point(at.x + px(500.0), at.y), empty] {
        r.tap();
        vcx(r.cx, r.h).simulate_click(at, Modifiers::none());
        r.pass(80);
        r.tap();
        r.assert_cancelled("a click between the taps");
    }
    r.tap();
    r.pass(80);
    r.held(Modifiers::command());
    vcx(r.cx, r.h).simulate_click(empty, Modifiers::command());
    r.held(Modifiers::none());
    r.assert_cancelled("a ⌘ click");

    let scroll = |r: &mut Rig, y: f32| {
        vcx(r.cx, r.h).simulate_event(ScrollWheelEvent {
            position: empty,
            delta: ScrollDelta::Pixels(point(px(0.0), px(y))),
            ..Default::default()
        });
    };
    r.tap();
    scroll(&mut r, 3.0);
    r.pass(80);
    r.tap();
    r.assert_cancelled("a scroll");

    let moved = |r: &mut Rig, pressed_button: Option<MouseButton>| {
        vcx(r.cx, r.h).simulate_event(MouseMoveEvent { position: empty, pressed_button, modifiers: Modifiers::none() });
    };
    r.tap();
    moved(&mut r, Some(MouseButton::Left));
    r.pass(80);
    r.tap();
    r.assert_cancelled("a drag already under way");

    // The pointer moving, and fingers resting on the trackpad, don't.
    r.tap();
    moved(&mut r, None);
    scroll(&mut r, 0.0);
    r.pass(80);
    r.tap();
    assert_eq!(r.open(), MAC);
}

#[gpui::test]
fn a_long_hold_and_a_slow_gap_cancel(cx: &mut TestAppContext) {
    let mut r = Rig::new(cx);
    r.held(Modifiers::command());
    r.pass(600);
    r.held(Modifiers::none());
    r.pass(80);
    r.tap();
    r.assert_cancelled("a long hold");
    r.tap();
    r.pass(600);
    r.tap();
    r.assert_cancelled("a slow gap");
}

#[gpui::test]
fn the_window_losing_the_keyboard_cancels(cx: &mut TestAppContext) {
    let mut r = Rig::new(cx);
    let away_and_back = |r: &mut Rig| {
        vcx(r.cx, r.h).deactivate_window();
        r.update(|_, window, _| window.activate_window());
    };
    r.tap();
    away_and_back(&mut r);
    r.pass(80);
    r.tap();
    r.assert_cancelled("the window away between the taps");
    // ⌘Tab: the release went to another app. Back by a click, the next
    // press is one gpui doesn't report, and the pair still opens the menu.
    r.held(Modifiers::command());
    away_and_back(&mut r);
    r.pass(3000);
    r.held(Modifiers::none());
    r.pass(80);
    r.tap();
    assert_eq!(r.open(), MAC);
}

#[gpui::test]
fn with_no_remote_in_use_it_does_nothing(cx: &mut TestAppContext) {
    let mut r = Rig::alone(cx);
    r.double();
    assert!(!r.open());
}

#[gpui::test]
fn a_dialog_or_the_palette_keeps_the_keyboard(cx: &mut TestAppContext) {
    let mut r = Rig::new(cx);
    r.update(|w, window, cx| w.open_palette(window, cx));
    r.double();
    assert!(!r.open(), "the palette");
    assert!(read(r.cx, r.h, |w, _| w.overlay.is_some()), "it stays open");
    r.update(|w, window, cx| w.close_overlay(window, cx));
    r.update(|w, window, cx| w.open_connect(window, cx));
    r.pass(500);
    r.double();
    assert!(!r.open(), "Connect to Remote Session");
    assert!(read(r.cx, r.h, |w, _| w.connect.is_some()));
}

/// A ⌘` walk, its ⌘ let go in whichever window it ended: no tap.
#[gpui::test]
fn a_finished_walk_is_no_tap(cx: &mut TestAppContext) {
    if !MAC {
        return;
    }
    let mut r = Rig::new(cx);
    let far = FarHost::new("ct-walk");
    reach(r.cx, &far);
    open_far_in(r.cx, &far, r.h);
    let machine = |r: &mut Rig| read(r.cx, r.h, |w, _| w.machine.clone());
    assert_eq!(machine(&mut r), MachineId::Host(HOST.into()));
    // One ⌘`, then another, each as quick as a tap, then a lone tap.
    r.shortcut("cmd-`");
    assert_eq!(machine(&mut r), MachineId::Local, "it walked");
    r.pass(80);
    r.shortcut("cmd-`");
    r.pass(80);
    r.tap();
    r.assert_cancelled("two ⌘` and a tap");
    // The double tap of `, then ⌘ let go: the menu it opened stays.
    r.held(Modifiers::command());
    r.keys("cmd-`");
    r.pass(100);
    r.keys("cmd-`");
    assert!(r.open());
    r.held(Modifiers::none());
    r.pass(80);
    r.tap();
    assert!(r.open(), "a lone tap after it closes nothing");
}
