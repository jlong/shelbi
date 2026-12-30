//! The window's half of a pane dragged by its header ([`crate::panes::drag`]):
//! the press that holds it, the mouse from there on, the drop, and what ends
//! a drag with the panes as they were.
//!
//! Every pane keeps its id, its view and its session through a move, so its
//! program only learns of it by the size it has after the drop.

use gpui::{
    canvas, AnyElement, Context, DispatchPhase, IntoElement, MouseButton, MouseMoveEvent, MouseUpEvent, Pixels, Point,
    Styled, Window,
};
use shelbi_app::panes::PaneId;

use super::ShelbiWindow;
use crate::panes::drag::{Grip, PaneDrag};
use crate::panes::header::PaneSpot;
use crate::theme::Theme;

impl ShelbiWindow {
    /// End a drag on Esc and when the window stops being the active one.
    pub(super) fn observe_pane_drag(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self._subscriptions.push(cx.observe_window_activation(window, |this, window, cx| {
            if !window.is_window_active() && this.pane_drag.take().is_some() {
                cx.notify();
            }
        }));
        let (me, held, this) = (window.window_handle(), self.pane_drag.clone(), cx.entity_id());
        // Ahead of key bindings: a text field's own Esc would keep it from
        // every view's handler.
        self._subscriptions.push(cx.intercept_keystrokes(move |event, window, cx| {
            if window.window_handle() != me || event.keystroke.key != "escape" {
                return;
            }
            if held.borrow_mut().take_if(|drag| drag.lifted()).is_some() {
                cx.stop_propagation();
                cx.notify(this);
            }
        }));
    }

    /// A press on the header of the pane at `spot`, which may go on to drag
    /// it.
    pub(crate) fn hold_pane(&mut self, spot: &PaneSpot, grip: &Grip, at: Point<Pixels>) {
        let held = self.panes_of(&spot.at).and_then(|set| PaneDrag::hold(set, spot, grip, at));
        *self.pane_drag.borrow_mut() = held;
    }

    /// The pane being dragged.
    pub(crate) fn lifted_pane(&self) -> Option<PaneId> {
        self.pane_drag.borrow().as_ref().filter(|drag| drag.lifted()).map(|drag| drag.id.clone())
    }

    /// Let go of a pane whose page, place or program went away, or which
    /// something opened over. Called once a frame.
    pub(crate) fn follow_pane_drag(&mut self) {
        let covered = self.overlay.is_some() || self.modal_open();
        let stands = |drag: &mut PaneDrag| {
            !covered
                && self.pane_home_shown(&drag.spot.at)
                && self.panes.get(&drag.spot.at).is_some_and(|set| drag.stands(set))
        };
        self.pane_drag.borrow_mut().take_if(|drag| !stands(drag));
    }

    /// End the drag, as Esc does (`--visual-figma`).
    #[cfg(feature = "visual-check")]
    pub(crate) fn offscreen_let_go_of_pane(&mut self, cx: &mut Context<Self>) {
        self.pane_drag.take();
        cx.notify();
    }

    /// What the drag draws over the window.
    pub(crate) fn render_pane_drag(&self, reduce_motion: bool, theme: &Theme, window: &mut Window) -> Option<AnyElement> {
        let mut held = self.pane_drag.borrow_mut();
        let drag = held.as_mut().filter(|drag| drag.lifted())?;
        let (layer, sliding) = drag.render(self.panes.get(&drag.spot.at)?, (self.clock)(), reduce_motion, theme);
        if sliding {
            crate::frame_trace::request(window, "pane-drag");
        }
        Some(layer)
    }

    /// Follows the mouse while a pane is held: the root's last child. It
    /// hears a release before the button that was pressed, so that a drag
    /// from a header's name isn't a click on it.
    pub(crate) fn pane_drag_mouse(&self, cx: &Context<Self>) -> impl IntoElement {
        let (held, this) = (self.pane_drag.clone(), cx.weak_entity());
        canvas(
            |_, _, _| {},
            move |_, _, window, _| {
                let (moving, id) = (held.clone(), this.entity_id());
                window.on_mouse_event(move |e: &MouseMoveEvent, phase, _, cx| {
                    if phase != DispatchPhase::Capture {
                        return;
                    }
                    let mut held = moving.borrow_mut();
                    if e.pressed_button != Some(MouseButton::Left) {
                        // Let go where the window couldn't hear it.
                        if held.take().is_some() {
                            cx.notify(id);
                        }
                        return;
                    }
                    let Some(drag) = held.as_mut() else {
                        return;
                    };
                    drag.moved(e.position);
                    if drag.lifted() {
                        cx.stop_propagation();
                        cx.notify(id);
                    }
                });
                window.on_mouse_event(move |e: &MouseUpEvent, phase, window, cx| {
                    if phase != DispatchPhase::Bubble || e.button != MouseButton::Left {
                        return;
                    }
                    let Some(mut drag) = held.borrow_mut().take().filter(PaneDrag::lifted) else {
                        return;
                    };
                    cx.stop_propagation();
                    drag.moved(e.position);
                    this.update(cx, |w, cx| w.drop_pane(&drag, window, cx)).ok();
                });
            },
        )
        .absolute()
        .size_0()
    }

    /// Put the pane where it was let go of. Where that is nowhere, the panes
    /// stay as they are.
    fn drop_pane(&mut self, drag: &PaneDrag, window: &mut Window, cx: &mut Context<Self>) {
        cx.notify();
        let Some(set) = self.panes_of(&drag.spot.at).filter(|set| drag.stands(set)) else {
            return;
        };
        let (Some(to), Some(area)) = (drag.landing(set), set.area_rect()) else {
            return;
        };
        let metrics = set.metrics;
        if set.layout.land(&drag.id, &to.onto, to.place, area, &metrics).is_ok() {
            set.close_confirm = None;
            self.pane_header_pressed(&drag.spot, window, cx);
        }
    }
}
