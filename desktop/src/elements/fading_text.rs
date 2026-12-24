//! A one-line label that fades out before something drawn over its end (a
//! project tab's name under its ⌘N).
//!
//! The text itself fades, so it looks right over any background: a selected
//! tab's chip, a hover fill partway in, the bare glass of a translucent
//! window. A gradient drawn over the text would have to match whatever is
//! behind it, and over glass nothing can. gpui has no gradient for text, so
//! the line is painted once per step of the fade, each time clipped to that
//! step's slice and a little fainter. The slices meet on whole device
//! pixels, so no column is painted twice or missed.
//!
//! The fade is an element opacity, not a text color, because an emoji has no
//! color to fade.

use std::cell::Cell;
use std::rc::Rc;

use gpui::{canvas, div, point, prelude::*, px, Bounds, ContentMask, Div, Pixels, SharedString, TextAlign};

/// Where the text has faded out: a window x, set by what covers its end as
/// that is laid out (any time before the text paints). Until it is set the
/// text paints whole.
pub type FadeEdge = Rc<Cell<Option<Pixels>>>;

/// How far before the edge the fade starts.
pub const FADE_W: f32 = 16.0;

/// How many slices the fade is painted in: a point each.
const STEPS: usize = 16;

/// How far each slice's clip is held inside its pixels. gpui grows a clip to
/// the pixels it touches, so a rounding error past one would add a column.
const INSET: f32 = 0.01;

/// `text` on one line over its parent (which is `relative`, and gives it its
/// size), in the inherited text style, faded out at `edge`. It takes no room
/// and no clicks.
pub fn fading_text(text: impl Into<SharedString>, edge: FadeEdge) -> Div {
    let text: SharedString = text.into();
    // The shaper takes one line.
    let text = if text.contains(['\n', '\r']) { text.replace(['\n', '\r'], " ").into() } else { text };
    let layer = |step: Option<usize>| {
        let (text, edge) = (text.clone(), edge.clone());
        let paint = canvas(
            |_, _, _| {},
            move |bounds, _, window, cx| {
                let Some((from, to)) = slice(step, bounds, edge.get(), window.scale_factor()) else {
                    return;
                };
                let style = window.text_style();
                let rem = window.rem_size();
                let run = style.to_run(text.len());
                let line = window.text_system().shape_line(text.clone(), style.font_size.to_pixels(rem), &[run], None);
                let clip = Bounds::from_corners(point(from, bounds.top()), point(to, bounds.bottom()));
                window.with_content_mask(Some(ContentMask { bounds: clip }), |window| {
                    let _ = line.paint(bounds.origin, style.line_height_in_pixels(rem), TextAlign::Left, None, window, cx);
                });
            },
        )
        .size_full();
        div().absolute().inset_0().opacity(step.map_or(1.0, opacity)).child(paint)
    };
    div()
        .absolute()
        .inset_0()
        .child(layer(None))
        .children((0..STEPS).map(|step| layer(Some(step))))
}

/// How strong the text is in a step of the fade: near 1 in the first, near 0
/// in the last.
fn opacity(step: usize) -> f32 {
    1.0 - (step as f32 + 0.5) / STEPS as f32
}

/// The x range a layer paints: a step of the fade, or (`None`) all the text
/// before it. `None` when nothing of it is inside the text.
fn slice(step: Option<usize>, bounds: Bounds<Pixels>, edge: Option<Pixels>, scale: f32) -> Option<(Pixels, Pixels)> {
    let Some(edge) = edge else {
        return step.is_none().then(|| (bounds.left(), bounds.right()));
    };
    let start = edge.as_f32() - FADE_W;
    // In whole device pixels, both ends of every slice rounded alike.
    let pixel = |x: f32| (x * scale).round();
    let at = |step: usize| pixel(start + FADE_W * step as f32 / STEPS as f32);
    // The text's own left edge, as its clip at rest has it.
    let text_left = (bounds.left().as_f32() * scale).floor();
    let (from, to) = match step {
        None => (text_left, at(0)),
        Some(step) => (at(step).max(text_left), at(step + 1)),
    };
    (from < to).then(|| (px(from / scale + INSET), px(to / scale - INSET)))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The device pixel columns a layer paints, as gpui grows its clip.
    fn columns(step: Option<usize>, left: f32, edge: f32, scale: f32) -> Vec<i32> {
        let bounds = Bounds::from_corners(point(px(left), px(0.0)), point(px(left + 80.0), px(20.0)));
        slice(step, bounds, Some(px(edge)), scale)
            .map(|(from, to)| {
                let (from, to) = (from.as_f32() * scale, to.as_f32() * scale);
                (from.floor() as i32..to.ceil() as i32).collect()
            })
            .unwrap_or_default()
    }

    /// Every pixel column up to the edge is painted by exactly one layer, at
    /// the scales displays have, wherever the text and the edge land.
    #[test]
    fn the_slices_meet_without_a_gap_or_an_overlap() {
        for scale in [1.0, 1.25, 1.5, 1.75, 2.0, 3.0] {
            for (left, edge) in [(100.0, 160.0), (100.3, 151.7), (411.25, 420.9), (88.5, 88.6), (50.0, 40.0)] {
                let mut painted = columns(None, left, edge, scale);
                for step in 0..STEPS {
                    painted.extend(columns(Some(step), left, edge, scale));
                }
                let pixel = |x: f32| (x * scale).round() as i32;
                let expected: Vec<i32> = ((left * scale).floor() as i32..pixel(edge)).collect();
                assert_eq!(painted, expected, "text at {left}, edge at {edge}, {scale}x");
            }
        }
    }

    #[test]
    fn the_fade_runs_from_nearly_whole_to_nearly_gone() {
        let steps: Vec<f32> = (0..STEPS).map(opacity).collect();
        assert!(steps[0] > 0.95 && steps[STEPS - 1] < 0.05, "{steps:?}");
        assert!(steps.windows(2).all(|w| w[0] > w[1]), "{steps:?}");
    }

    #[test]
    fn text_with_nothing_over_it_paints_whole() {
        let bounds = Bounds::from_corners(point(px(10.0), px(0.0)), point(px(60.0), px(20.0)));
        assert_eq!(slice(None, bounds, None, 2.0), Some((px(10.0), px(60.0))));
        assert_eq!(slice(Some(0), bounds, None, 2.0), None);
    }
}
