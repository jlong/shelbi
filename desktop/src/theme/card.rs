//! The window's one background and the card on it.
//!
//! The title bar, a resting sidebar, unfocused panes and the gaps between
//! them all show the window's background; the region with the keyboard
//! ([`super::surface`] says which) is a card on it: `canvas`, [`RADIUS`]
//! corners, the raised-card shadow. Three elements draw that:
//!
//! - [`backdrop`], the window's first child: the background and the card.
//! - [`here`], inside the region that is the card: says where it is. A
//!   region's place doesn't depend on whether it is the card, so the focus
//!   moves the card and nothing else.
//! - [`corners`], over the regions and under what floats over them: gpui
//!   clips to rectangles, so a header band, a scrolled row or a scrollbar
//!   that reaches the card's edge would square its corners off. This paints
//!   the background back over them.
//!
//! While the window is translucent each point gets one coat: the background
//! is painted around the card, not under it, and the shadow only below it.
//! Nothing can be painted back over glass, so there [`corners`] does nothing
//! and whatever has a fill of its own at a card's corner rounds it
//! ([`Rounded`]).
//!
//! In the main window the card slides to the region the keyboard went to
//! (`app_surface.rs` decides when), on a [`SlideTrack`] of its own
//! ([`track`]): it moves as the tabs' pill and the sidebar's chip do, in half
//! their time. Each region says where it is under its name
//! ([`NAV`], [`MAIN`], a pane's), the same every frame, card or not. On the
//! way:
//!
//! - the backdrop paints the card where the slide has it, and the regions
//!   paint no background of their own over it ([`Theme::nested`]);
//! - a region's colors go from one of its themes to the other as the card
//!   covers it ([`covered`]);
//! - what has to hide something under it, and so can't let the card show
//!   through, paints the card itself ([`ground`]);
//! - what is only on the card, the line under a pane's header, is cut to it
//!   ([`line`]);
//! - it is the regions' corners that are cleaned up, not the card's, which
//!   is passing under them ([`region_corners`]).

use std::cell::RefCell;
use std::collections::HashMap;

use gpui::{
    canvas, div, point, px, quad, size, App, BorderStyle, Bounds, ContentMask, Corners, Div, Edges, Global, Hsla, IntoElement,
    ParentElement, Pixels, SharedString, Styled, Window, WindowId,
};

use super::motion::{SharedTrack, SlideTrack};
use super::{style, Sides, Theme};

/// The leading column, among the regions the card slides between.
pub const NAV: &str = "nav";
/// The main area, or in a split tab its main pane.
pub const MAIN: &str = "main";

/// A region's corners.
pub const RADIUS: f32 = 12.0;
/// From the window's left, right and bottom edges to a region.
pub const EDGE: f32 = 8.0;
/// From the title bar's foot to a region.
pub const TOP: f32 = 4.0;
/// Between two regions, side by side or stacked.
pub const GAP: f32 = shelbi_app::panes::GAP_PT;
/// The line lit in a gap while it is dragged.
pub const DRAG_LINE: f32 = 2.0;

/// How much of the time other slides of its length take ([`SlideTrack`]) the
/// card's takes. Regions are big and far apart: at the others' pace nearly
/// every slide of it is a long one.
pub const SLIDE_SHARE: f32 = 0.5;

/// The track a window's card slides on.
pub fn track() -> SharedTrack {
    SlideTrack::shared_taking(SLIDE_SHARE)
}

/// Where each window's card is in the frame being drawn.
#[derive(Default)]
struct Cards(RefCell<Vec<(WindowId, Bounds<Pixels>)>>);

impl Global for Cards {}

fn set(card: Option<Bounds<Pixels>>, window: &Window, cx: &mut App) {
    if !cx.has_global::<Cards>() {
        cx.set_global(Cards::default());
    }
    let id = window.window_handle().window_id();
    let mut cards = cx.global::<Cards>().0.borrow_mut();
    cards.retain(|(w, _)| *w != id);
    cards.extend(card.map(|c| (id, c)));
}

/// Where `window`'s card is, in the frame last laid out.
pub fn bounds(window: &Window, cx: &App) -> Option<Bounds<Pixels>> {
    let id = window.window_handle().window_id();
    let cards = cx.try_global::<Cards>()?.0.borrow();
    cards.iter().find(|(w, _)| *w == id).map(|(_, b)| *b)
}

/// The window's background and its card, for a window painted with `theme`
/// (the app's, not a region's). The first child of the window's root, which
/// must be `relative`.
pub fn backdrop(theme: &Theme) -> impl IntoElement {
    let theme = *theme;
    canvas(
        // Before the regions say: a frame with no card has none.
        |_, window, cx| set(None, window, cx),
        move |all, _, window, cx| paint(&theme, all, bounds(window, cx), window),
    )
    .absolute()
    .top_0()
    .left_0()
    .size_full()
}

/// [`backdrop`] in a window whose card slides between the regions in `track`:
/// it is at `sliding`, or where [`here`] says at rest.
pub fn sliding_backdrop(theme: &Theme, track: &SharedTrack, sliding: Option<Bounds<Pixels>>) -> impl IntoElement {
    let (theme, track) = (*theme, track.clone());
    canvas(
        move |_, window, cx| {
            set(None, window, cx);
            // The regions this frame draws say where they are again, and one
            // it doesn't is gone.
            track.borrow_mut().retain(|_| false);
        },
        move |all, _, window, cx| {
            if sliding.is_some() {
                set(sliding, window, cx);
            }
            paint(&theme, all, bounds(window, cx), window);
        },
    )
    .absolute()
    .top_0()
    .left_0()
    .size_full()
}

/// `theme`'s window background over `all`, with `card` on it.
fn paint(theme: &Theme, all: Bounds<Pixels>, card: Option<Bounds<Pixels>>, window: &mut Window) {
    let ground = theme.sidebar;
    let Some(card) = card else {
        window.paint_quad(gpui::fill(all, ground));
        return;
    };
    let shadow = style::raised_drops(theme);
    let radii = Corners::all(px(RADIUS));
    if theme.translucent() {
        around(card, all, ground, window);
        let below = Bounds::from_corners(point(all.left(), card.bottom()), all.bottom_right());
        window.with_content_mask(Some(ContentMask { bounds: below }), |window| {
            window.paint_drop_shadows(card, radii, &shadow);
        });
    } else {
        window.paint_quad(gpui::fill(all, ground));
        window.paint_drop_shadows(card, radii, &shadow);
    }
    window.paint_quad(gpui::fill(card, theme.canvas).corner_radii(radii));
}

/// While the card slides, the window's background and the card as they are
/// behind this element's parent, opaque: for a bar that hides what scrolls
/// under it and would otherwise look like one. The parent's first child; it
/// must be `relative` or `absolute`. `theme` is the region's.
pub fn ground(theme: &Theme) -> Option<impl IntoElement> {
    let moving = theme.card_moving();
    let theme = theme.opaque();
    moving.then(|| {
        canvas(
            |_, _, _| {},
            move |all, _, window, cx| {
                let card = bounds(window, cx);
                window.with_content_mask(Some(ContentMask { bounds: all }), |window| paint(&theme, all, card, window));
            },
        )
        .absolute()
        .top_0()
        .left_0()
        .size_full()
    })
}

/// The part of the window's card in this element's parent, in `color`: a line
/// that is on the card and nowhere else, wherever the card is. It is the card
/// itself painted again, cut to the parent, so it ends where the card does,
/// round corners included. The parent must be `relative` or `absolute`.
pub fn line(color: Hsla) -> impl IntoElement {
    canvas(
        |_, _, _| {},
        move |all, _, window, cx| {
            let Some(card) = bounds(window, cx) else {
                return;
            };
            window.with_content_mask(Some(ContentMask { bounds: all }), |window| {
                window.paint_quad(gpui::fill(card, color).corner_radii(Corners::all(px(RADIUS))));
            });
        },
    )
    .absolute()
    .top_0()
    .left_0()
    .size_full()
}

/// A fill in its parent's shape, its corners `radius`: `sides.on` where the
/// window's card is under it and `sides.off` elsewhere, cut where the card's
/// edge is. For a fill that is the color of the surface it doesn't sit on
/// (the selected row's chip), so each part of it changes as the card reaches
/// it, with the surface around it. The parent's first child, so its content
/// lands over it; the parent must be `relative` or `absolute`.
///
/// Each point of it is painted once, on glass too. The card's own corners are
/// left out: they are at its region's corners, far from any row.
pub fn split_fill(sides: Sides, radius: Pixels) -> impl IntoElement {
    canvas(
        |_, _, _| {},
        move |all, _, window, cx| {
            let radii = Corners::all(radius.min(all.size.width / 2.0).min(all.size.height / 2.0));
            let card = bounds(window, cx).map(|card| all.intersect(&card)).filter(|on| !is_empty(on));
            let mut paint = |part: Bounds<Pixels>, color: Hsla| {
                window.with_content_mask(Some(ContentMask { bounds: part }), |window| {
                    window.paint_quad(gpui::fill(all, color).corner_radii(radii));
                });
            };
            match card {
                Some(on) => {
                    for off in apart(all, on) {
                        paint(off, sides.off);
                    }
                    paint(on, sides.on);
                }
                None => paint(all, sides.off),
            }
        },
    )
    .absolute()
    .top_0()
    .left_0()
    .size_full()
}

fn is_empty(b: &Bounds<Pixels>) -> bool {
    b.size.width <= px(0.0) || b.size.height <= px(0.0)
}

/// What of `all` is outside `inner` (which is in it), as up to four
/// rectangles: above and below it the whole width, beside it its height.
fn apart(all: Bounds<Pixels>, inner: Bounds<Pixels>) -> impl Iterator<Item = Bounds<Pixels>> {
    let from = |l: Pixels, t: Pixels, r: Pixels, b: Pixels| Bounds::from_corners(point(l, t), point(r, b));
    [
        from(all.left(), all.top(), all.right(), inner.top()),
        from(all.left(), inner.bottom(), all.right(), all.bottom()),
        from(all.left(), inner.top(), inner.left(), inner.bottom()),
        from(inner.right(), inner.top(), all.right(), inner.bottom()),
    ]
    .into_iter()
    .filter(|b| !is_empty(b))
}

/// How much of each region in `track` a card at `card` covers, 0 to 1.
pub fn covered(track: &SlideTrack, card: Bounds<Pixels>) -> HashMap<SharedString, f32> {
    let area = |b: Bounds<Pixels>| b.size.width.as_f32().max(0.0) * b.size.height.as_f32().max(0.0);
    track
        .rows()
        .map(|(key, region)| (key.clone(), area(region.intersect(&card)) / area(region).max(1.0)))
        .collect()
}

/// The region this fills is the card. A child of the region, which must be
/// `relative`.
pub fn here() -> impl IntoElement {
    canvas(|bounds, window, cx| set(Some(bounds), window, cx), |_, _, _, _| {})
        .absolute()
        .top_0()
        .left_0()
        .size_full()
}

/// The background over whatever poked past the card's corners. After the
/// regions, before anything that floats over them.
pub fn corners(theme: &Theme) -> impl IntoElement {
    let theme = *theme;
    canvas(
        |_, _, _| {},
        move |_, _, window, cx| {
            if let Some(card) = bounds(window, cx).filter(|_| !theme.translucent()) {
                around(card, card, theme.sidebar, window);
            }
        },
    )
    .absolute()
    .top_0()
    .left_0()
    .size_full()
}

/// [`corners`] in a window whose card slides between the regions in `track`:
/// what is behind each region, over whatever poked past its corners, whether
/// it is the card or not. So nothing changes at a region's corners as the
/// card leaves it or arrives. Under a card on its way (`sliding`) that is the
/// card where it covers the corner.
pub fn region_corners(theme: &Theme, track: &SharedTrack, sliding: bool) -> impl IntoElement {
    let (theme, track) = (*theme, track.clone());
    canvas(
        |_, _, _| {},
        move |_, _, window, cx| {
            let Some(card) = bounds(window, cx).filter(|_| !theme.translucent()) else {
                return;
            };
            if !sliding {
                around(card, card, theme.sidebar, window);
            }
            for (_, region) in track.borrow().rows() {
                if !sliding && region == card {
                    continue;
                }
                around(region, region, theme.sidebar, window);
                let under = region.intersect(&card);
                if sliding && under.size.width > px(0.0) && under.size.height > px(0.0) {
                    around(region, under, theme.canvas, window);
                    // The card's own corners, only where they are in the
                    // region's: anywhere else they pass under its content.
                    for corner in corner_boxes(region) {
                        let corner = corner.intersect(&under);
                        if corner.size.width > px(0.0) && corner.size.height > px(0.0) {
                            around(card, corner, theme.sidebar, window);
                        }
                    }
                }
            }
        },
    )
    .absolute()
    .top_0()
    .left_0()
    .size_full()
}

/// The squares the corners of `b` are rounded in.
fn corner_boxes(b: Bounds<Pixels>) -> [Bounds<Pixels>; 4] {
    let r = size(px(RADIUS), px(RADIUS));
    [
        Bounds::new(b.origin, r),
        Bounds::new(point(b.right() - r.width, b.top()), r),
        Bounds::new(point(b.left(), b.bottom() - r.height), r),
        Bounds::new(point(b.right() - r.width, b.bottom() - r.height), r),
    ]
}

/// `color` over `area` except inside the rounded `card`: the border of a
/// box so much bigger than the card that its inner edge is the card's.
fn around(card: Bounds<Pixels>, area: Bounds<Pixels>, color: Hsla, window: &mut Window) {
    let reach = area.size.width + area.size.height + px(RADIUS);
    let outer = Bounds::new(
        card.origin - point(reach, reach),
        card.size + size(reach * 2.0, reach * 2.0),
    );
    window.with_content_mask(Some(ContentMask { bounds: area }), |window| {
        window.paint_quad(quad(
            outer,
            Corners::all(reach + px(RADIUS)),
            // Clear, but of the same hue: the edge's antialiasing mixes the
            // two.
            color.opacity(0.0),
            Edges::all(reach),
            color,
            BorderStyle::Solid,
        ));
    });
}

/// How a band along the foot of the main area is rounded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BandShape {
    /// Another band follows it down the card.
    Plain,
    /// The card's last: it has the card's bottom corners.
    Foot,
    /// Under a split tab's panes, on the window's background: a bar of its
    /// own.
    Lone,
}

/// Corners for a fill that reaches a card's edge.
pub trait Rounded: Styled + Sized {
    /// A band of `shape`.
    fn band(self, shape: BandShape) -> Self {
        match shape {
            BandShape::Plain => self,
            BandShape::Foot => self.card_foot(),
            BandShape::Lone => self.lone(),
        }
    }

    /// A bar on the window's background, in no card.
    fn lone(self) -> Self {
        self.rounded(px(RADIUS)).border_t_0()
    }

    /// Along the card's top.
    fn card_top(self) -> Self {
        self.rounded_t(px(RADIUS))
    }

    /// Along its foot.
    fn card_foot(self) -> Self {
        self.rounded_b(px(RADIUS))
    }

    /// Down its left side.
    fn card_left(self) -> Self {
        self.rounded_l(px(RADIUS))
    }
}

impl<E: Styled> Rounded for E {}

/// A window's one region, the card, under its title bar: fills the rest of
/// a column with `content`, itself laid out in a column.
pub fn under_title_bar() -> Div {
    div()
        .relative()
        .flex()
        .flex_col()
        .flex_1()
        .min_h_0()
        .mt(px(TOP))
        .mx(px(EDGE))
        .mb(px(EDGE))
        .child(here())
}

#[cfg(test)]
mod tests {
    use gpui::div;

    use super::*;
    use crate::app::surface_host::painted;
    use crate::theme::motion::{origin_probe, probe};

    /// Two regions painted red up to their square corners, over a card at
    /// `card`.
    struct Poking {
        theme: Theme,
        track: SharedTrack,
        card: Option<Bounds<Pixels>>,
    }

    fn at(x: f32, y: f32, w: f32, h: f32) -> Bounds<Pixels> {
        Bounds::new(point(px(x), px(y)), size(px(w), px(h)))
    }

    fn left() -> Bounds<Pixels> {
        at(10.0, 10.0, 100.0, 200.0)
    }

    fn right() -> Bounds<Pixels> {
        at(120.0, 10.0, 100.0, 200.0)
    }

    impl gpui::Render for Poking {
        fn render(&mut self, _: &mut Window, _: &mut gpui::Context<Self>) -> impl IntoElement {
            let region = |b: Bounds<Pixels>, key: &'static str| {
                let place = div().absolute().left(b.left()).top(b.top()).w(b.size.width).h(b.size.height);
                place.bg(gpui::red()).child(probe(&self.track, key))
            };
            div()
                .relative()
                .size_full()
                .child(sliding_backdrop(&self.theme, &self.track, self.card))
                .child(origin_probe(&self.track))
                .child(region(left(), NAV).child(here()))
                .child(region(right(), MAIN))
                .child(region_corners(&self.theme, &self.track, self.card.is_some()))
        }
    }

    /// What pokes past a region's rounded corner is painted over with what is
    /// under it: the card where the card is, the window's background
    /// elsewhere. Nothing inside the corner is touched.
    #[gpui::test]
    fn a_regions_corners_show_what_is_under_them(cx: &mut gpui::TestAppContext) {
        let theme = Theme::resolve(shelbi_state::ThemePreference::Dark, gpui::WindowAppearance::Dark);
        let track = SharedTrack::default();
        let (view, cx) = cx.add_window_view(move |_, _| Poking { theme, track, card: None });
        let corners = |b: Bounds<Pixels>, i: f32| {
            let i = px(i);
            [b.origin + point(i, i), b.top_right() + point(-i, i), b.bottom_left() + point(i, -i), b.bottom_right() + point(-i, -i)]
        };
        let (on, off) = (theme.canvas, theme.sidebar);
        for (card, in_left, in_right) in [
            (None, [off; 4], [off; 4]),
            // Under the one's right half and the other's left.
            (Some(at(60.0, 10.0, 110.0, 200.0)), [off, on, off, on], [on, off, on, off]),
            // Its own round corners just inside the left region's.
            (Some(at(11.0, 10.0, 107.0, 200.0)), [off, on, off, on], [off; 4]),
        ] {
            view.update(cx, |v, cx| {
                v.card = card;
                cx.notify();
            });
            cx.update(|window, cx| window.draw(cx).clear(cx));
            cx.update(|window, _| {
                let fill = |at| painted::fill(window, at).expect("painted");
                for (region, want) in [(left(), in_left), (right(), in_right)] {
                    for (at, want) in corners(region, 1.0).into_iter().zip(want) {
                        assert!(painted::same(fill(at), want), "card {card:?}, {at:?}: {:?}, not {want:?}", fill(at));
                    }
                    for at in corners(region, 6.0) {
                        assert!(painted::same(fill(at), gpui::red()), "card {card:?}, {at:?}: {:?}", fill(at));
                    }
                }
            });
        }
    }
}
