//! The Changelog's version tag: a release's name inside a shipping tag's
//! outline, the body's right corners rounded, its left side a point whose
//! edges run at 45°, with a hole punched near it. The point's tip and its
//! shoulders are softened by small arcs ([`Outline::rounds`]).
//!
//! gpui draws only rounded rectangles, so the tag paints itself as paths
//! behind its text: the outline and the hole as one even-odd fill (the hole
//! shows what's under the tag), then both edges as 1pt strokes.
//!
//! A 1pt stroke on a slanted edge only steps evenly when the edge is at 45°
//! and sits at the same place in every pixel it crosses, so the outline is
//! laid out on the device's pixel grid ([`Outline::snapped`]): the body's
//! edges on whole pixels, and both slanted edges through pixel centers. The
//! arcs at the point's corners only replace the slanted edges' very ends, so
//! the straight runs between them keep that even stepping.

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
/// The point's corners, tighter than the body's: the tip, where the slanted
/// edges meet at a right angle, and the shoulders, where each meets the body
/// at 135°. An arc meets its edges `r·tan(θ/2)` from an inner angle θ's
/// corner: `r` at the tip, but only about `0.41·r` at a shoulder, so the
/// shoulders take a larger radius to soften as visibly. Tuned by eye at 1×
/// (`--visual-figma`): the tip ends in a small flat cap, not a hard point,
/// and still reads as a pointed tag.
pub const TIP_ROUND: f32 = 2.0;
pub const SHOULDER_ROUND: f32 = 3.0;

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

/// A corner rounded by an arc tangent to both its edges: the arc runs
/// from `from` (on the edge coming in) to `to` (on the edge going out),
/// around `center`, `r` from it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Round {
    pub from: (f32, f32),
    pub to: (f32, f32),
    pub center: (f32, f32),
    pub r: f32,
}

/// The corner at `v`, between the edge from `prev` and the edge to `next`,
/// rounded by an arc of radius `r` (less if the edges are too short to hold
/// it: the arc takes at most half of either).
fn round(prev: (f32, f32), v: (f32, f32), next: (f32, f32), r: f32) -> Round {
    let unit = |(x, y): (f32, f32)| {
        let len = x.hypot(y).max(f32::EPSILON);
        ((x / len, y / len), len)
    };
    let (a, len_in) = unit((prev.0 - v.0, prev.1 - v.1));
    let (b, len_out) = unit((next.0 - v.0, next.1 - v.1));
    // Half the angle between the edges, and how far along each the arc
    // meets it.
    let half = (a.0 * b.0 + a.1 * b.1).clamp(-1.0, 1.0).acos() / 2.0;
    let reach = len_in.min(len_out) / 2.0;
    let r = r.max(0.0).min(reach * half.tan());
    let d = r / half.tan().max(f32::EPSILON);
    let (bis, _) = unit((a.0 + b.0, a.1 + b.1));
    let c = r / half.sin().max(f32::EPSILON);
    Round {
        from: (v.0 + a.0 * d, v.1 + a.1 * d),
        to: (v.0 + b.0 * d, v.1 + b.1 * d),
        center: (v.0 + bis.0 * c, v.1 + bis.1 * c),
        r,
    }
}

impl Outline {
    /// The body's right corners' radius, as large as [`RADIUS`] where the
    /// body has room.
    fn body_radius(&self) -> f32 {
        RADIUS.min((self.right - self.top_shoulder.0) / 2.0).min((self.bottom - self.top) / 2.0).max(0.0)
    }

    /// The point's three corners rounded, in the order the outline is
    /// traced (clockwise from the top edge): the bottom shoulder, the tip,
    /// the top shoulder.
    pub fn rounds(&self) -> [Round; 3] {
        let r = self.body_radius();
        [
            round((self.right - r, self.bottom), self.bottom_shoulder, self.tip, SHOULDER_ROUND),
            round(self.bottom_shoulder, self.tip, self.top_shoulder, TIP_ROUND),
            round(self.tip, self.top_shoulder, (self.right - r, self.top), SHOULDER_ROUND),
        ]
    }
}

fn trace(b: &mut PathBuilder, o: Outline, at: &impl Fn((f32, f32)) -> Point<Pixels>) {
    let r = o.body_radius();
    let radii = point(px(r), px(r));
    let corners = o.rounds();
    let [_, _, top_shoulder] = corners;
    b.move_to(at(top_shoulder.to));
    b.line_to(at((o.right - r, o.top)));
    b.arc_to(radii, px(0.0), false, true, at((o.right, o.top + r)));
    b.line_to(at((o.right, o.bottom - r)));
    b.arc_to(radii, px(0.0), false, true, at((o.right - r, o.bottom)));
    for c in corners {
        b.line_to(at(c.from));
        b.arc_to(point(px(c.r), px(c.r)), px(0.0), false, true, at(c.to));
    }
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

    fn dist(a: (f32, f32), b: (f32, f32)) -> f32 {
        (a.0 - b.0).hypot(a.1 - b.1)
    }

    /// Whether `p` lies on the segment from `a` to `b`.
    fn on_segment(p: (f32, f32), a: (f32, f32), b: (f32, f32)) -> bool {
        (dist(a, p) + dist(p, b) - dist(a, b)).abs() < 1e-3
    }

    // The point's corners are tighter than the body's.
    const _: () = assert!(TIP_ROUND < RADIUS && SHOULDER_ROUND < RADIUS);

    #[test]
    fn the_points_corners_are_small_arcs_tangent_to_both_edges() {
        for (origin, size) in [((0.0, 0.0), (80.0, H)), ((10.3, 20.6), (80.4, H)), ((3.75, 1.25), (61.5, 29.5))] {
            for s in [1.0, 2.0] {
                let o = Outline::snapped(origin, size, s);
                let body = (o.right - o.body_radius(), o.top);
                let body_bottom = (o.right - o.body_radius(), o.bottom);
                let [bottom, tip, top] = o.rounds();
                for (c, prev, v, next, r) in [
                    (bottom, body_bottom, o.bottom_shoulder, o.tip, SHOULDER_ROUND),
                    (tip, o.bottom_shoulder, o.tip, o.top_shoulder, TIP_ROUND),
                    (top, o.tip, o.top_shoulder, body, SHOULDER_ROUND),
                ] {
                    let at = format!("@{s}x corner {v:?} of {o:?}: {c:?}");
                    assert!((c.r - r).abs() < 1e-4, "the full radius fits: {at}");
                    assert!(c.r < o.body_radius(), "tighter than the body's corners: {at}");
                    // The arc leaves and joins the very edges it rounds ...
                    assert!(on_segment(c.from, v, prev), "{at}");
                    assert!(on_segment(c.to, v, next), "{at}");
                    // ... each end `r` from the center ...
                    assert!((dist(c.center, c.from) - c.r).abs() < 1e-3, "{at}");
                    assert!((dist(c.center, c.to) - c.r).abs() < 1e-3, "{at}");
                    // ... and square to the edge there, so the arc is
                    // tangent to it: no kink where the edge turns into it.
                    let dot = |p: (f32, f32), q: (f32, f32), e: (f32, f32)| {
                        ((p.0 - c.center.0) * (e.0 - q.0) + (p.1 - c.center.1) * (e.1 - q.1)) / dist(e, q)
                    };
                    assert!(dot(c.from, v, prev).abs() < 1e-3, "tangent coming in: {at}");
                    assert!(dot(c.to, v, next).abs() < 1e-3, "tangent going out: {at}");
                    // A round, not a chamfer: the center is inside the
                    // tag, and the corner itself is cut off by the arc.
                    assert!(c.center.0 > v.0 - 1e-3 && c.center.1 > o.top && c.center.1 < o.bottom, "{at}");
                    assert!(dist(c.center, v) > c.r, "{at}");
                }
                // The tip's right angle gives its arc `r` along each edge;
                // the shoulders' 135° only `r·tan 22.5°`.
                assert!((dist(tip.from, o.tip) - TIP_ROUND).abs() < 1e-3);
                let shoulder_d = SHOULDER_ROUND * (std::f32::consts::PI / 8.0).tan();
                assert!((dist(top.from, o.top_shoulder) - shoulder_d).abs() < 1e-3);
                // Mirror symmetric about the middle.
                assert!((bottom.to.0 - top.from.0).abs() < 1e-3);
                assert!(((bottom.to.1 - o.tip.1) + (top.from.1 - o.tip.1)).abs() < 1e-3);
                assert!((tip.center.1 - o.tip.1).abs() < 1e-3);
            }
        }
    }

    #[test]
    fn the_slanted_edges_between_the_rounds_stay_45_degrees_through_pixel_centers() {
        for (origin, size) in [((0.0, 0.0), (80.0, H)), ((10.3, 20.6), (80.4, H)), ((0.0, 0.0), (80.0, 27.0))] {
            for s in [1.0f32, 2.0] {
                let o = Outline::snapped(origin, size, s);
                let d = |v: f32| v * s;
                let [bottom, tip, top] = o.rounds();
                // The straight runs: tip.to → top.from (up and right), and
                // bottom.to → tip.from (up and left, toward the tip).
                for (a, b, on_line) in [
                    (tip.to, top.from, d(o.top_shoulder.0) + d(o.top)),
                    (bottom.to, tip.from, d(o.bottom_shoulder.0) - d(o.bottom)),
                ] {
                    let (run, rise) = (d(b.0 - a.0), d(b.1 - a.1));
                    assert!((run.abs() - rise.abs()).abs() < 1e-3, "45° @{s}x: {a:?} → {b:?}");
                    assert!(run.abs() > d(10.0), "most of the edge stays straight: {a:?} → {b:?}");
                    // On the same snapped line as the unrounded edge.
                    let top_edge = on_line == d(o.top_shoulder.0) + d(o.top);
                    for p in [a, b] {
                        let along = if top_edge { d(p.0) + d(p.1) } else { d(p.0) - d(p.1) };
                        assert!((along - on_line).abs() < 1e-3, "@{s}x {p:?} off the line in {o:?}");
                    }
                    assert!(whole(on_line), "through pixel centers @{s}x");
                }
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
