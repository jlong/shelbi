//! ⌘⌘, a double tap of ⌘ on its own: the glue between a window's events and
//! `crate::command_taps` (plain data). It opens and closes the machine
//! switcher's menu as ⇧⌘M does ([`ShelbiWindow::toggle_machine_menu`]).
//!
//! macOS only. On Linux and Windows the app's modifiers are Ctrl+Shift, and
//! Super is the window manager's, so nothing here listens there.
//!
//! What it listens to, and where:
//!
//! - ⌘ itself at the window's root, over the tab bar and the dialogs too:
//!   the main area's own element has neither in it. A focused terminal and a
//!   text field pass modifier changes on. With nothing focused gpui tells no
//!   element, only the keystroke interceptors, and only as a modifier pressed
//!   alone comes up: that has to do there.
//! - Keys as gpui receives them, ahead of key bindings. A binding that runs
//!   (⌘C in a text field) keeps the key from every view's own handler, and
//!   ⌘C ⌘V would look like two bare taps. A key an input method takes for
//!   itself never gets that far, so its release counts too.
//! - The mouse in the capture phase, first of the window's listeners, so
//!   nothing under the pointer can keep a click or a scroll from it.
//!
//! All of it only watches: no event is stopped or changed, so a single tap
//! does what it did, at once, and a terminal's program gets nothing.

use std::cell::RefCell;
use std::rc::Rc;

use gpui::{
    canvas, px, Context, DispatchPhase, IntoElement, IsZero, Keystroke, Modifiers, ModifiersChangedEvent, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, ScrollWheelEvent, Styled, Window,
};

use super::ShelbiWindow;
use crate::command_taps::{CommandTaps, Held};
use crate::keys::MAC;

/// A window's taps, shared with the listeners that cancel them: a keystroke
/// can come while the window's own state is borrowed.
pub(super) type Taps = Rc<RefCell<CommandTaps>>;

fn held(m: &Modifiers) -> Held {
    let other = m.control || m.alt || m.shift || m.function;
    match (m.platform, other) {
        (false, false) => Held::Nothing,
        (true, false) => Held::Command,
        _ => Held::Other,
    }
}

/// gpui's stand-in keystroke for a modifier tapped alone, sent as it comes
/// up: no key was pressed.
fn is_bare_modifier(keystroke: &Keystroke) -> bool {
    matches!(keystroke.key.as_str(), "shift" | "control" | "alt" | "platform" | "function")
}

impl ShelbiWindow {
    /// Follow the keys and the window's activation for ⌘⌘. (With the
    /// places' observer, so an inert test window has it too.)
    pub(super) fn observe_command_taps(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !MAC {
            return;
        }
        self._subscriptions.push(cx.observe_window_activation(window, |this, window, cx| {
            let mut taps = this.command_taps.borrow_mut();
            if window.is_window_active() {
                // gpui read these from the system just now.
                taps.arrived(held(&window.modifiers()), window.capslock().on, super::places::now(cx));
            } else {
                taps.left();
            }
        }));
        let me = window.window_handle();
        let taps = self.command_taps.clone();
        let this = cx.weak_entity();
        self._subscriptions.push(cx.intercept_keystrokes(move |event, window, cx| {
            if window.window_handle() != me {
                return;
            }
            if !is_bare_modifier(&event.keystroke) {
                taps.borrow_mut().cancel(event.keystroke.modifiers.platform);
            } else if event.keystroke.key == "platform" && window.focused(cx).is_none() {
                let now = super::places::now(cx);
                if taps.borrow_mut().lone_release(now) {
                    let this = this.clone();
                    window.defer(cx, move |window, cx| {
                        this.update(cx, |this, cx| this.command_tapped_twice(window, cx)).ok();
                    });
                }
            }
        }));
    }

    /// Watches the mouse for ⌘⌘: the root's first child, so it hears a
    /// press ahead of the rest of the window.
    pub(super) fn command_taps_mouse(&self) -> Option<impl IntoElement> {
        let taps = self.command_taps.clone();
        MAC.then(|| {
            canvas(
                |_, _, _| {},
                move |_, _, window, _| {
                    let t = taps.clone();
                    window.on_mouse_event(move |e: &MouseDownEvent, phase, _, _| {
                        if phase == DispatchPhase::Capture {
                            t.borrow_mut().cancel(e.modifiers.platform);
                        }
                    });
                    let t = taps.clone();
                    window.on_mouse_event(move |e: &MouseUpEvent, phase, _, _| {
                        if phase == DispatchPhase::Capture {
                            t.borrow_mut().cancel(e.modifiers.platform);
                        }
                    });
                    // A drag begun before ⌘ went down; a bare move is nothing.
                    let t = taps.clone();
                    window.on_mouse_event(move |e: &MouseMoveEvent, phase, _, _| {
                        if phase == DispatchPhase::Capture && e.pressed_button.is_some() {
                            t.borrow_mut().cancel(e.modifiers.platform);
                        }
                    });
                    // Fingers resting on a trackpad send scrolls of nothing.
                    let t = taps.clone();
                    window.on_mouse_event(move |e: &ScrollWheelEvent, phase, _, _| {
                        if phase == DispatchPhase::Capture && !e.delta.pixel_delta(px(1.0)).is_zero() {
                            t.borrow_mut().cancel(e.modifiers.platform);
                        }
                    });
                },
            )
            .absolute()
            .size_0()
        })
    }

    /// A key came up: one an input method took never showed as pressed.
    pub(super) fn command_taps_key_up(&mut self, event: &gpui::KeyUpEvent, _: &mut Window, _: &mut Context<Self>) {
        self.command_taps.borrow_mut().cancel(event.keystroke.modifiers.platform);
    }

    /// The modifiers changed somewhere in the window: ⌘ coming up from a
    /// double tap opens the machine switcher's menu, or closes it.
    pub(super) fn command_taps_modifiers(
        &mut self,
        event: &ModifiersChangedEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !MAC {
            return;
        }
        let now = super::places::now(cx);
        let double = self.command_taps.borrow_mut().modifiers(held(&event.modifiers), event.capslock.on, now);
        if double {
            self.command_tapped_twice(window, cx);
        }
    }

    /// ⌘⌘: open the machine switcher's menu or close it, wherever ⇧⌘M would.
    fn command_tapped_twice(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.switcher_shown && !self.keys_are_a_dialogs(cx) {
            self.toggle_machine_menu(window, cx);
        }
    }
}
