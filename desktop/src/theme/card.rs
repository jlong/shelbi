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

use std::cell::RefCell;

use gpui::{
    canvas, div, point, px, quad, size, App, BorderStyle, Bounds, ContentMask, Corners, Div, Edges, Global, Hsla, IntoElement,
    ParentElement, Pixels, Styled, Window, WindowId,
};

use super::{style, Theme};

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
        move |all, _, window, cx| {
            let ground = theme.sidebar;
            let Some(card) = bounds(window, cx) else {
                window.paint_quad(gpui::fill(all, ground));
                return;
            };
            let shadow = style::raised_drops(&theme);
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
        },
    )
    .absolute()
    .top_0()
    .left_0()
    .size_full()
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
