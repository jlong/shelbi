//! ⌘` across windows and machines: the glue between the windows and the
//! app's most-recently-used places (`crate::places`, plain data).
//!
//! Every window reports its place when it comes forward and when it changes
//! machine while it's in front ([`ShelbiWindow::note_place`]). A tap of ⌘`
//! (⇧⌘` the other way) in any window, a focused terminal included, steps the
//! app-wide walk; each step brings a window forward and, for a place on
//! another machine, switches it there exactly as a pick in the switcher
//! does ([`ShelbiWindow::pick_from_switcher`]). Letting go of ⌘ commits the
//! walk, wherever the release lands. A quick double tap goes back to where
//! the walk began and opens the machine switcher's menu there, the
//! keyboard in it.

use std::rc::Rc;
use std::time::Instant;

use gpui::{App, Context, Global, Modifiers, WindowId};
use shelbi_app::launch::machines::{MachineId, MachineStatus};

use super::{shelbi_windows, ShelbiWindow};
use crate::machine_registry::MachineRegistry;
use crate::places::{Landed, Place, Places, Step};

/// The app's places and the clock a double tap is timed by.
pub(crate) struct PlaceHistory {
    places: Places<WindowId>,
    clock: Rc<dyn Fn() -> Instant>,
}

impl Global for PlaceHistory {}

impl Default for PlaceHistory {
    fn default() -> Self {
        Self {
            places: Places::default(),
            clock: Rc::new(Instant::now),
        }
    }
}

fn history(cx: &mut App) -> &mut PlaceHistory {
    if !cx.has_global::<PlaceHistory>() {
        cx.set_global(PlaceHistory::default());
    }
    cx.global_mut::<PlaceHistory>()
}

/// The time a double tap is measured by (⌘⌘'s too, `app_command_taps`).
pub(super) fn now(cx: &mut App) -> Instant {
    (history(cx).clock)()
}

/// Whether a walk is in progress (⌘ held since a tap).
pub(crate) fn walking(cx: &App) -> bool {
    cx.try_global::<PlaceHistory>().is_some_and(|h| h.places.walking())
}

/// The places, newest first (tests).
#[cfg(test)]
pub(crate) fn recent_places(cx: &App) -> Vec<Place<WindowId>> {
    cx.try_global::<PlaceHistory>().map(|h| h.places.recent().to_vec()).unwrap_or_default()
}

/// Time a double tap (⌘⌘'s too) by a clock that only the test moves, so how
/// long the test takes between two taps doesn't matter.
#[cfg(test)]
pub(crate) fn hold_tap_clock(cx: &mut gpui::TestAppContext) -> Rc<std::cell::Cell<Instant>> {
    let now = Rc::new(std::cell::Cell::new(Instant::now()));
    let read = now.clone();
    cx.update(|cx| history(cx).clock = Rc::new(move || read.get()));
    now
}

/// A window closed: its places go.
pub(crate) fn forget_window(id: WindowId, cx: &mut App) {
    if cx.has_global::<PlaceHistory>() {
        history(cx).places.forget_window(&id);
    }
}

/// What a walk needs to know of each open window: its machine, and whether
/// a modal dialog keeps it from switching machine.
struct Open {
    id: WindowId,
    machine: MachineId,
    modal: bool,
}

fn open_windows(cx: &App) -> Vec<Open> {
    shelbi_windows(cx)
        .into_iter()
        .filter_map(|h| {
            let w = h.read(cx).ok()?;
            Some(Open { id: h.window_id(), machine: w.machine.clone(), modal: w.modal_open() })
        })
        .collect()
}

/// Whether the walk can go to `place`: its window is open; its machine is
/// this Mac or a remote the app holds that isn't red (connected, or on its
/// way there: the switcher's green and yellow rows); and a window behind a
/// modal dialog keeps its machine.
fn reachable(place: &Place<WindowId>, open: &[Open], registry: &MachineRegistry) -> bool {
    let Some(window) = open.iter().find(|o| o.id == place.window) else {
        return false;
    };
    if window.modal && window.machine != place.machine {
        return false;
    }
    match &place.machine {
        MachineId::Local => true,
        MachineId::Host(host) => matches!(
            registry.status(host),
            MachineStatus::Connected | MachineStatus::Connecting | MachineStatus::Reconnecting
        ),
    }
}

/// One tap of ⌘` (`backward`: ⇧⌘`) by the user on `current`; `menu`:
/// whether a double tap opens the switcher's menu (it shows).
fn tap(current: Place<WindowId>, backward: bool, menu: bool, cx: &mut App) {
    let open = open_windows(cx);
    let registry = crate::machine_registry::registry(cx);
    let recent = history(cx).places.recent().to_vec();
    let live: Vec<Place<WindowId>> =
        recent.into_iter().filter(|p| reachable(p, &open, registry.read(cx))).collect();
    let is_live = |p: &Place<WindowId>| live.contains(p);
    let now = now(cx);
    let step = history(cx).places.tap(current, backward, now, menu, is_live);
    tracing::debug!(?step, "a place step");
    match step {
        Step::Stay => {}
        Step::Go(place) => go(&place, true, cx),
        Step::Menu(landed) => {
            land(&landed, cx);
            open_menu_in(landed.place.window, cx);
        }
    }
}

/// Bring `place`'s window forward, switched to its machine. `walk`: a step
/// of the walk in progress, which remembers the machine the window leaves.
fn go(place: &Place<WindowId>, walk: bool, cx: &mut App) {
    let Some(handle) = shelbi_windows(cx).into_iter().find(|h| h.window_id() == place.window) else {
        return;
    };
    let _ = handle.update(cx, |w, window, cx| {
        if w.machine != place.machine {
            if walk {
                let from = Place::new(place.window, w.machine.clone());
                history(cx).places.note_origin(from);
            }
            w.pick_from_switcher(place.machine.clone(), window, cx);
        }
        window.activate_window();
        cx.notify();
    });
}

/// Put back the windows a walk moved on its way, then go to where it ended.
fn land(landed: &Landed<WindowId>, cx: &mut App) {
    for place in &landed.restore {
        let Some(handle) = shelbi_windows(cx).into_iter().find(|h| h.window_id() == place.window) else {
            continue;
        };
        let _ = handle.update(cx, |w, window, cx| {
            if w.machine != place.machine {
                w.switch_machine(place.machine.clone(), window, cx);
            }
        });
    }
    go(&landed.place, false, cx);
}

/// A double tap: the machine switcher's menu in `window`, the keyboard in
/// it, when the switcher shows there.
fn open_menu_in(window_id: WindowId, cx: &mut App) {
    let Some(handle) = shelbi_windows(cx).into_iter().find(|h| h.window_id() == window_id) else {
        return;
    };
    let _ = handle.update(cx, |w, window, cx| {
        if w.switcher_wanted(cx) {
            w.open_machine_menu(true, window, cx);
        }
    });
}

/// ⌘ came up (or the app lost the keyboard): the walk ends where it is.
pub(crate) fn commit(cx: &mut App) {
    let Some(landed) = history(cx).places.commit() else {
        return;
    };
    tracing::debug!(?landed, "a place walk ended");
    // The landed window is in front already; the others go back.
    for place in &landed.restore {
        let Some(handle) = shelbi_windows(cx).into_iter().find(|h| h.window_id() == place.window) else {
            continue;
        };
        let _ = handle.update(cx, |w, window, cx| {
            if w.machine != place.machine {
                w.switch_machine(place.machine.clone(), window, cx);
            }
        });
    }
}

/// Window ▸ Previous Place / Next Place (a click, or the Linux palette):
/// one step from the front window, committed at once (no ⌘ is held).
pub(crate) fn step_from_menu(backward: bool, cx: &mut App) {
    commit(cx);
    let Some(handle) = cx.active_window().and_then(|w| w.downcast::<ShelbiWindow>()) else {
        return;
    };
    let Some(current) = handle.read(cx).ok().and_then(|w| w.place()) else {
        return;
    };
    tap(current, backward, false, cx);
    commit(cx);
}

impl ShelbiWindow {
    /// The window's place: it, on its machine.
    fn place(&self) -> Option<Place<WindowId>> {
        self.handle.map(|h| Place::new(h.window_id(), self.machine.clone()))
    }

    /// Follow the window's activation for the places: coming forward is a
    /// visit, going to the back may end a walk. (Its own observer: an inert
    /// test window has none of [`Self::observe_window`]'s.)
    pub(super) fn observe_places(&mut self, window: &mut gpui::Window, cx: &mut Context<Self>) {
        self._subscriptions.push(cx.observe_window_activation(window, |this, window, cx| {
            if window.is_window_active() {
                this.note_place(true, cx);
            } else {
                this.place_deactivated(cx);
            }
        }));
        self.observe_command_taps(window, cx);
        self.observe_pane_drag(window, cx);
    }

    /// The user is on this window's place, when it's the window in front
    /// (`active`): it came forward, or changed machine there. A walk's own
    /// moves don't count until it ends.
    pub(super) fn note_place(&self, active: bool, cx: &mut App) {
        if !active {
            return;
        }
        if let Some(place) = self.place() {
            history(cx).places.visit(place);
        }
    }

    /// The place keys, ahead of every view (the capture phase): ⌘` and ⇧⌘`
    /// step the walk, and any key pressed without ⌘ ends one whose release
    /// went missing. `true` when the key was a place key.
    pub(super) fn place_key(&mut self, event: &gpui::KeyDownEvent, cx: &mut Context<Self>) -> bool {
        if walking(cx) && !crate::keys::holds_app_mods(&event.keystroke.modifiers) {
            cx.defer(commit);
        }
        let Some(backward) = crate::keys::chord_from_keystroke(&event.keystroke)
            .as_ref()
            .and_then(crate::keys::place_step)
        else {
            return false;
        };
        // A held key's repeats aren't taps (one could pass for a double tap).
        if event.is_held {
            return true;
        }
        if let Some(current) = self.place() {
            let menu = self.switcher_wanted(cx);
            cx.defer(move |cx| tap(current, backward, menu, cx));
        }
        true
    }

    /// The modifiers changed in this window: ⌘ (Ctrl on Linux) let go
    /// ends a walk, wherever the walk had taken the keyboard.
    pub(super) fn place_modifiers(&mut self, modifiers: &Modifiers, cx: &mut Context<Self>) {
        if walking(cx) && !crate::keys::holds_app_mods(modifiers) {
            cx.defer(commit);
        }
    }

    /// This window went to the back during a walk. If no Shelbi window is in
    /// front a moment later (⌘-Tab away: the release goes to another app),
    /// the walk ends there; a window the walk itself brought forward takes
    /// over in the meantime.
    pub(super) fn place_deactivated(&mut self, cx: &mut Context<Self>) {
        if !walking(cx) {
            return;
        }
        let wait = cx.background_executor().timer(std::time::Duration::from_millis(250));
        cx.spawn(async move |_, cx| {
            wait.await;
            cx.update(|cx| {
                let front = cx.active_window().and_then(|w| w.downcast::<ShelbiWindow>());
                if front.is_none() {
                    commit(cx);
                }
            });
        })
        .detach();
    }
}
