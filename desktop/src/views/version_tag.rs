//! The Changelog's version tag: a release's name inside a shipping tag's
//! outline, the body's right corners rounded, its left side a point whose
//! edges run at 45°, with a hole punched near it.
//!
//! gpui draws only rounded rectangles, so the tag paints itself as paths
//! behind its text: the outline and the hole as one even-odd fill (the hole
//! shows what's under the tag), then both edges as 1pt strokes.
//!
//! A 1pt stroke on a slanted edge only steps evenly when the edge is at 45°
//! and sits at the same place in every pixel it crosses, so the outline is
//! laid out on the device's pixel grid ([`Outline::snapped`]): the body's
//! edges on whole pixels, and both slanted edges through pixel centers.

use gpui::{
    canvas, point, prelude::*, px, Bounds, FillOptions, Hsla, PathBuilder, PathStyle, Pixels,
    Point,
};

/// The edge's width.
const STROKE: f32 = 1.0;
/// How far in from the box's left edge the tip sits: past the reach of the
/// stroke's mitered corner there (`STROKE / √2`), so it's never clipped.
const TIP_IN: f32 = STROKE;
/// The hole: its radius, and its center's distance from the point's
/// shoulders (in from where the slanted edges meet the body).
pub const HOLE_R: f32 = 3.0;
const HOLE_IN: f32 = 4.0;
/// The room between the hole and the text.
const TEXT_GAP: f32 = 7.0;
/// The body's right corners.
const RADIUS: f32 = 5.0;

/// How far the point reaches left of the body in a tag `h` tall, from the
/// tip to the shoulders: half the outline's height, so its edges are at 45°.
pub fn point_w(h: f32) -> f32 {
    (h - STROKE) / 2.0
}

/// Where the text starts in a tag `h` tall: past the hole.
pub fn text_x(h: f32) -> f32 {
    (TIP_IN + point_w(h) - HOLE_IN + HOLE_R + TEXT_GAP).round()
}

/// The outline (the stroke's middle, so its 1pt edge stays inside the box)
/// in window coordinates: the tip, the top and bottom shoulders where the
/// slanted edges meet the body, the body's right edge, and the hole's
/// center.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Outline {
    pub tip: (f32, f32),
    pub top_shoulder: (f32, f32),
    pub bottom_shoulder: (f32, f32),
    pub right: f32,
    pub top: f32,
    pub bottom: f32,
    pub hole: (f32, f32),
}

impl Outline {
    /// The outline of a tag at `origin`, `size`, on a display `scale`
    /// device pixels to the point. The box's edges round to whole device
    /// pixels, so the body's 1pt edges each cover whole pixels. The tip sits
    /// at their middle, its slanted edges at exactly 45° and passing through
    /// pixel centers: every pixel row a slanted edge crosses is shaded the
    /// same, at 1× and 2×, and the bottom edge mirrors the top. The hole's
    /// center sits on the grid the same way as the tip's middle.
    pub fn snapped(origin: (f32, f32), size: (f32, f32), scale: f32) -> Outline {
        let s = scale.max(f32::EPSILON);
        let dev = |v: f32| (v * s).round();
        let (l, t) = (dev(origin.0), dev(origin.1));
        let (r, b) = (dev(origin.0 + size.0), dev(origin.1 + size.1));
        let inset = STROKE * s / 2.0;
        let (top, bottom, right) = (t + inset, b - inset, r - inset);
        let mid = (t + b) / 2.0;
        let half = (mid - top).max(0.0);
        // A slanted edge through the top shoulder runs along x + y = shoulder
        // + top, through pixel centers when that's whole (a center's x + y
        // is). The first such shoulder with the tip at least TIP_IN in.
        let shoulder = ((l + TIP_IN * s + half + top) - 1e-3).ceil() - top;
        let tip = shoulder - half;
        let right = right.max(shoulder);
        // The hole's center in the same place in its pixel as the middle.
        let hole_x = shoulder - HOLE_IN * s;
        let hole_x = (hole_x - mid).round() + mid;
        let pt = |v: f32| v / s;
        Outline {
            tip: (pt(tip), pt(mid)),
            top_shoulder: (pt(shoulder), pt(top)),
            bottom_shoulder: (pt(shoulder), pt(bottom)),
            right: pt(right),
            top: pt(top),
            bottom: pt(bottom),
            hole: (pt(hole_x), pt(mid)),
        }
    }
}

fn trace(b: &mut PathBuilder, o: Outline, at: &impl Fn((f32, f32)) -> Point<Pixels>) {
    let r = RADIUS.min((o.right - o.top_shoulder.0) / 2.0).min((o.bottom - o.top) / 2.0).max(0.0);
    let radii = point(px(r), px(r));
    b.move_to(at(o.top_shoulder));
    b.line_to(at((o.right - r, o.top)));
    b.arc_to(radii, px(0.0), false, true, at((o.right, o.top + r)));
    b.line_to(at((o.right, o.bottom - r)));
    b.arc_to(radii, px(0.0), false, true, at((o.right - r, o.bottom)));
    b.line_to(at(o.bottom_shoulder));
    b.line_to(at(o.tip));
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
            let origin = (f32::from(bounds.origin.x), f32::from(bounds.origin.y));
            let o = Outline::snapped(origin, (w, h), window.scale_factor());
            let at = |(x, y): (f32, f32)| point(px(x), px(y));
            let mut body = PathBuilder::fill().with_style(PathStyle::Fill(FillOptions::even_odd()));
            trace(&mut body, o, &at);
            circle(&mut body, o.hole, HOLE_R, &at);
            if let Ok(path) = body.build() {
                window.paint_path(path, fill);
            }
            let mut stroke = PathBuilder::stroke(px(STROKE));
            trace(&mut stroke, o, &at);
            circle(&mut stroke, o.hole, HOLE_R, &at);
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

    /// Whether `v` (in device pixels) is whole, give or take float error.
    fn whole(v: f32) -> bool {
        (v - v.round()).abs() < 1e-3
    }

    const H: f32 = 28.0;

    #[test]
    fn the_point_is_half_the_tags_height_wide_so_its_edges_run_at_45_degrees() {
        assert_eq!(point_w(H), (H - STROKE) / 2.0);
        for scale in [1.0, 2.0] {
            let o = Outline::snapped((0.0, 0.0), (80.0, H), scale);
            let height = o.bottom - o.top;
            assert_eq!(o.top_shoulder.0 - o.tip.0, height / 2.0, "@{scale}x: {o:?}");
            assert_eq!(o.top_shoulder.0 - o.tip.0, point_w(H));
            assert_eq!(o.top_shoulder.0, o.bottom_shoulder.0);
            // Rise over run is 1 on both sides: 45°.
            assert_eq!(o.tip.1 - o.top_shoulder.1, o.top_shoulder.0 - o.tip.0);
            assert_eq!(o.bottom_shoulder.1 - o.tip.1, o.bottom_shoulder.0 - o.tip.0);
            assert_eq!(o.tip.1, H / 2.0, "the tip at the middle");
            assert_eq!((o.top, o.bottom, o.right), (0.5, H - 0.5, 79.5));
            assert_eq!(o.tip.0, TIP_IN, "in by the stroke's corner");
        }
    }

    #[test]
    fn a_taller_tag_has_a_wider_point() {
        let o = Outline::snapped((0.0, 0.0), (80.0, 40.0), 1.0);
        assert_eq!(o.top_shoulder.0 - o.tip.0, point_w(40.0));
        assert_eq!(point_w(40.0), 19.5);
    }

    #[test]
    fn the_outline_snaps_to_the_device_pixel_grid_at_1x_and_2x() {
        // Off the grid at either scale, and an odd height in pixels too.
        for (origin, size) in [((10.3, 20.6), (80.4, H)), ((0.0, 0.0), (80.0, 27.0)), ((3.75, 1.25), (61.5, 29.5))] {
            for s in [1.0f32, 2.0] {
                let o = Outline::snapped(origin, size, s);
                let d = |v: f32| v * s;
                // Each body edge's stroke covers whole pixels: its middle half
                // a stroke in from a pixel boundary.
                for edge in [o.top, o.bottom, o.right] {
                    assert!(whole(d(edge) - s / 2.0), "@{s}x {origin:?} {size:?}: {edge} in {o:?}");
                }
                assert_eq!(o.top_shoulder.1, o.top);
                assert_eq!(o.bottom_shoulder.1, o.bottom);
                // The box itself moved less than half a pixel.
                assert!((d(o.top - 0.5) - d(origin.1)).abs() <= 0.5);
                assert!((d(o.right + 0.5) - d(origin.0 + size.0)).abs() <= 0.5);
                // Both slanted edges pass through pixel centers (where
                // x + y and x - y are whole), so each row they cross is
                // shaded alike.
                let (sx, tx, ty) = (d(o.top_shoulder.0), d(o.tip.0), d(o.tip.1));
                assert!(whole(sx + d(o.top)), "top edge @{s}x: {o:?}");
                assert!(whole(sx - d(o.bottom)), "bottom edge @{s}x: {o:?}");
                assert!(whole(tx + ty) && whole(tx - ty), "the tip on both edges @{s}x: {o:?}");
                // Still 45°, the tip at the middle, the bottom mirroring the top.
                assert!((d(o.tip.1 - o.top) - d(o.top_shoulder.0 - o.tip.0)).abs() < 1e-3);
                assert!((d(o.bottom - o.tip.1) - d(o.tip.1 - o.top)).abs() < 1e-3);
                // The tip clear of the box's left edge by the stroke's corner.
                assert!(d(o.tip.0) - d(origin.0).round() >= TIP_IN * s - 1e-3, "@{s}x: {o:?}");
                assert!(d(o.tip.0) - d(origin.0).round() < TIP_IN * s + 1.0);
                // The hole on the grid as the middle is.
                assert!(whole(d(o.hole.0) - d(o.hole.1)));
                assert_eq!(o.hole.1, o.tip.1);
            }
        }
    }

    #[test]
    fn the_hole_sits_inside_the_point_and_clear_of_the_text() {
        for s in [1.0, 2.0] {
            let o = Outline::snapped((0.0, 0.0), (80.0, H), s);
            let (cx, cy) = o.hole;
            // Its ring's distance from each slanted edge (along the normal,
            // past both strokes' halves): room inside the point.
            let to_edge = (cx - o.tip.0) / 2f32.sqrt() - HOLE_R - STROKE;
            assert!(to_edge >= 2.0, "@{s}x: {to_edge}");
            assert!(cx + HOLE_R < o.top_shoulder.0, "within the point");
            assert_eq!(cy, H / 2.0);
            assert!(text_x(H) >= cx + HOLE_R + TEXT_GAP - 0.5, "text clear of the hole: {} {cx}", text_x(H));
        }
    }
}
