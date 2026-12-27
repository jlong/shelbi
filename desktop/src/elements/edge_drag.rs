//! An edge that follows the mouse while it is held: a divider between two
//! panes, the sidebar's edge, a floating pane's.
//!
//! gpui calls an element's `on_mouse_move` only while the element is hovered,
//! and whatever blocks the mouse under the pointer (the cover over a pane
//! without the focus, a floating pane) ends that. So [`follow`] listens to the
//! window: the edge's own element takes the press, and from there on the
//! pointer may go anywhere, also out of the window.
//!
//! The host keeps where on the edge it was pressed, so that the edge stays at
//! that spot under the pointer, and works out the edge's place from the
//! pointer alone, so that one stopped at a limit is picked up again when the
//! pointer comes back.

use gpui::{
    canvas, prelude::*, Context, CursorStyle, DispatchPhase, MouseButton, MouseMoveEvent, MouseUpEvent, Pixels, Point,
    Subscription, Window,
};

/// Ends the drag when the window stops being the active one. It lives as
/// long as frames are drawn with the edge held.
struct EndsWithWindow {
    _activation: Subscription,
}

/// Follows the mouse while an edge of the view is held (`held`), wherever the
/// pointer is: `moved` for each move, `released` once, when the button comes
/// up, was let go where the window couldn't hear it, or the window stops
/// being the active one. `cursor` is the held edge's this frame, shown over
/// the whole window. `id` tells the view's edges apart.
///
/// A child of the view that is there on every frame, held or not: the first
/// move may come before the frame after the press.
pub fn follow<V: 'static>(
    id: &'static str,
    cursor: Option<CursorStyle>,
    held: fn(&mut V) -> bool,
    moved: fn(&mut V, Point<Pixels>, &mut Window, &mut Context<V>),
    released: fn(&mut V, &mut Context<V>),
    cx: &Context<V>,
) -> impl IntoElement {
    let this = cx.weak_entity();
    let ends = this.clone();
    canvas(
        move |_, window, cx| {
            if cursor.is_none() {
                return;
            }
            window.use_keyed_state(id, cx, |window, cx| EndsWithWindow {
                _activation: cx.observe_window_activation(window, move |_, window, cx| {
                    if !window.is_window_active() {
                        ends.update(cx, |v, cx| if held(v) { released(v, cx) }).ok();
                    }
                }),
            });
        },
        move |_, _, window, _cx| {
            if let Some(cursor) = cursor {
                window.set_window_cursor_style(cursor);
                #[cfg(test)]
                _cx.set_global(ShownCursor(Some(cursor)));
            }
            let moving = this.clone();
            window.on_mouse_event(move |e: &MouseMoveEvent, phase, window, cx| {
                if phase != DispatchPhase::Capture {
                    return;
                }
                let followed = moving.update(cx, |v, cx| {
                    if !held(v) {
                        return false;
                    }
                    if e.pressed_button != Some(MouseButton::Left) {
                        released(v, cx);
                        return false;
                    }
                    moved(v, e.position, window, cx);
                    true
                });
                // Nothing under the pointer lights up on the way.
                if followed.unwrap_or(false) {
                    cx.stop_propagation();
                }
            });
            window.on_mouse_event(move |e: &MouseUpEvent, phase, _, cx| {
                if phase == DispatchPhase::Capture && e.button == MouseButton::Left {
                    this.update(cx, |v, cx| if held(v) { released(v, cx) }).ok();
                }
            });
        },
    )
    .absolute()
    .size_0()
}

/// The cursor a held edge last put over the window (gpui doesn't tell).
#[cfg(test)]
pub struct ShownCursor(pub Option<CursorStyle>);

#[cfg(test)]
impl gpui::Global for ShownCursor {}
