//! The Changelog's version tag: a release's name inside a shipping tag's
//! outline, the body's right corners rounded, its left side a blunt point
//! with a hole punched near it.
//!
//! gpui draws only rounded rectangles, so the tag paints itself as paths
//! behind its text: the outline and the hole as one even-odd fill (the hole
//! shows what's under the tag), then both edges as 1pt strokes.

use gpui::{
    canvas, point, prelude::*, px, Bounds, FillOptions, Hsla, PathBuilder, PathStyle, Pixels,
    Point,
};

/// How far the point reaches left of the body, at the tag's full height.
pub const POINT_W: f32 = 12.0;
/// The hole: its radius, and its center's distance from the tip.
pub const HOLE_R: f32 = 3.0;
pub const HOLE_X: f32 = 11.0;
/// Where the text starts, past the hole.
pub const TEXT_X: f32 = HOLE_X + HOLE_R + 7.0;
/// The body's right corners.
const RADIUS: f32 = 5.0;
/// How much the point's three corners are softened: the tip, and the two
/// shoulders where its sides meet the body.
const TIP_SOFT: f32 = 2.0;
const SHOULDER_SOFT: f32 = 2.5;

/// The outline's corners in a `w` × `h` box, inset by `inset` (half the
/// edge's width, so a stroke stays inside the box): the tip, the top and
/// bottom shoulders, and the body's right edge.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Outline {
    pub tip: (f32, f32),
    pub top_shoulder: (f32, f32),
    pub bottom_shoulder: (f32, f32),
    pub right: f32,
    pub top: f32,
    pub bottom: f32,
}

pub fn outline(w: f32, h: f32, inset: f32) -> Outline {
    let (top, bottom) = (inset, h - inset);
    let x1 = POINT_W.min(w);
    Outline {
        tip: (inset, h / 2.0),
        top_shoulder: (x1, top),
        bottom_shoulder: (x1, bottom),
        right: (w - inset).max(x1),
        top,
        bottom,
    }
}

/// The hole's center in a tag `h` tall.
pub fn hole_center(h: f32) -> (f32, f32) {
    (HOLE_X, h / 2.0)
}

/// `d` along the line from `from` toward `to`.
fn toward(from: (f32, f32), to: (f32, f32), d: f32) -> (f32, f32) {
    let (dx, dy) = (to.0 - from.0, to.1 - from.1);
    let len = dx.hypot(dy);
    if len <= f32::EPSILON {
        return from;
    }
    let t = (d / len).min(0.5);
    (from.0 + dx * t, from.1 + dy * t)
}

fn trace(b: &mut PathBuilder, o: Outline, at: &impl Fn((f32, f32)) -> Point<Pixels>) {
    let r = RADIUS.min((o.right - o.top_shoulder.0) / 2.0).min((o.bottom - o.top) / 2.0).max(0.0);
    let radii = point(px(r), px(r));
    let start = (o.top_shoulder.0 + SHOULDER_SOFT, o.top);
    b.move_to(at(start));
    b.line_to(at((o.right - r, o.top)));
    b.arc_to(radii, px(0.0), false, true, at((o.right, o.top + r)));
    b.line_to(at((o.right, o.bottom - r)));
    b.arc_to(radii, px(0.0), false, true, at((o.right - r, o.bottom)));
    b.line_to(at((o.bottom_shoulder.0 + SHOULDER_SOFT, o.bottom)));
    // Round the bottom shoulder, down the side to the tip, round it, and
    // up the other side to the top shoulder.
    b.curve_to(at(toward(o.bottom_shoulder, o.tip, SHOULDER_SOFT)), at(o.bottom_shoulder));
    b.line_to(at(toward(o.tip, o.bottom_shoulder, TIP_SOFT)));
    b.curve_to(at(toward(o.tip, o.top_shoulder, TIP_SOFT)), at(o.tip));
    b.line_to(at(toward(o.top_shoulder, o.tip, SHOULDER_SOFT)));
    b.curve_to(at(start), at(o.top_shoulder));
    b.close();
}

fn circle(b: &mut PathBuilder, (cx, cy): (f32, f32), r: f32, at: &impl Fn((f32, f32)) -> Point<Pixels>) {
    let radii = point(px(r), px(r));
    b.move_to(at((cx + r, cy)));
    b.arc_to(radii, px(0.0), false, true, at((cx - r, cy)));
    b.arc_to(radii, px(0.0), false, true, at((cx + r, cy)));
    b.close();
}

/// The tag's shape, filling its parent (placed behind the tag's text): a
/// `fill` with the hole cut out, and an `edge` around both.
pub fn tag_shape(fill: Hsla, edge: Hsla) -> impl IntoElement {
    canvas(
        |_, _, _| {},
        move |bounds: Bounds<Pixels>, _, window, _| {
            let (w, h) = (f32::from(bounds.size.width), f32::from(bounds.size.height));
            if w <= 0.0 || h <= 0.0 {
                return;
            }
            let o = bounds.origin;
            let at = |(x, y): (f32, f32)| point(o.x + px(x), o.y + px(y));
            let hole = hole_center(h);
            let mut body = PathBuilder::fill().with_style(PathStyle::Fill(FillOptions::even_odd()));
            trace(&mut body, outline(w, h, 0.5), &at);
            circle(&mut body, hole, HOLE_R, &at);
            if let Ok(path) = body.build() {
                window.paint_path(path, fill);
            }
            let mut stroke = PathBuilder::stroke(px(1.0));
            trace(&mut stroke, outline(w, h, 0.5), &at);
            circle(&mut stroke, hole, HOLE_R, &at);
            if let Ok(path) = stroke.build() {
                window.paint_path(path, edge);
            }
        },
    )
    .absolute()
    .top_0()
    .left_0()
    .size_full()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_point_is_at_the_left_middle_and_the_body_fills_the_rest() {
        let o = outline(80.0, 28.0, 0.5);
        assert_eq!(o.tip, (0.5, 14.0));
        assert_eq!((o.top_shoulder, o.bottom_shoulder), ((POINT_W, 0.5), (POINT_W, 27.5)));
        assert_eq!(o.right, 79.5);
    }

    #[test]
    fn the_hole_sits_inside_the_point_and_clear_of_the_text() {
        let h = 28.0;
        let o = outline(80.0, h, 0.5);
        let (cx, cy) = hole_center(h);
        // The point's half-height at the hole's far left edge, along its
        // sides from the tip: the hole fits with room inside.
        let slope = (o.bottom_shoulder.1 - o.tip.1) / (o.bottom_shoulder.0 - o.tip.0);
        let half = (cx - HOLE_R - o.tip.0) * slope;
        assert!(half > HOLE_R + 2.0, "{half}");
        assert_eq!(cy, h / 2.0);
        assert!(TEXT_X > cx + HOLE_R + 4.0);
    }

    #[test]
    fn a_softened_corner_never_passes_the_middle_of_its_side() {
        assert_eq!(toward((0.0, 0.0), (2.0, 0.0), 5.0), (1.0, 0.0));
        assert_eq!(toward((0.0, 0.0), (10.0, 0.0), 2.0), (2.0, 0.0));
        assert_eq!(toward((1.0, 1.0), (1.0, 1.0), 2.0), (1.0, 1.0));
    }
}
