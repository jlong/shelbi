//! Which of the window's regions is its card ([`crate::theme::surface`],
//! [`crate::theme::card`]): the one with the keyboard.
//!
//! The regions are the nav (whatever the leading column holds) and the main
//! area, or each pane of a split tab. [`ShelbiWindow::sync_surfaces`] works
//! out which has the focus once a frame, before anything is drawn, and the
//! window draws each region on the theme [`Surfaces`] gives it. Nothing else
//! decides a region's surface: a region moved by the keyboard, the mouse or
//! the palette is the window's focus moved, which this reads.
//!
//! Focus that isn't a region's (the palette, a dialog, a menu, the machine
//! switcher, a tab's or project's name being edited) changes nothing: the region that had it keeps the background
//! until a region has it again.

use gpui::Focusable;

use super::*;

/// What [`ShelbiWindow`] remembers between frames to place its regions.
#[derive(Default)]
pub(crate) struct SurfaceState {
    /// Whether the nav had the focus at the last frame that could tell.
    on_nav: bool,
    /// The themes drawn with, derived again only when the app's changes.
    surfaces: Option<Surfaces>,
    /// A focused handle no drawn frame had, already waited a frame for.
    waited: Option<gpui::FocusHandle>,
}

/// Where the keyboard is, as far as the regions are concerned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Keys {
    Nav,
    Main,
    /// On something that isn't a region's: the last answer stands.
    Elsewhere,
    /// On something the last frame didn't draw (a field just opened): the
    /// frame about to be drawn can say whose it is.
    NotDrawnYet,
}

impl ShelbiWindow {
    /// Work out which region has the focus and the theme each is drawn with.
    /// `nav_shown`: the leading column is on screen.
    pub(crate) fn sync_surfaces(&mut self, nav_shown: bool, window: &mut Window, cx: &mut Context<Self>) -> Surfaces {
        let dialog = surface::take_dialog_shown(window, cx);
        let keys = if nav_shown { self.region_keys(dialog, window, cx) } else { Keys::Main };
        match keys {
            Keys::Nav => self.surface.on_nav = true,
            Keys::Main => {
                self.surface.on_nav = false;
                // A press in the main area gave it the keys: the window's own
                // idea of the focus follows, so that closing the palette
                // gives them back there.
                if self.client.focus() == Focus::Sidebar && nav_shown {
                    self.client.focus_main();
                }
            }
            Keys::Elsewhere | Keys::NotDrawnYet => {}
        }
        if keys == Keys::NotDrawnYet {
            self.surface.waited = window.focused(cx);
            cx.defer_in(window, |_, _, cx| cx.notify());
        }
        let app = *cx.global::<Theme>();
        let surfaces = match self.surface.surfaces {
            Some(was) => was.follow(app, self.surface.on_nav),
            None => Surfaces::new(app, self.surface.on_nav),
        };
        self.surface.surfaces = Some(surfaces);
        surfaces
    }

    /// Whose keyboard focus the window's is, with the nav on screen.
    fn region_keys(&self, dialog: bool, window: &Window, cx: &App) -> Keys {
        // Menus, dialogs and the palette (the load menu is one) float over
        // the regions. A name's field is drawn in the nav's header or the tab
        // bar, and gives the keys back when it closes.
        if dialog
            || self.overlay.is_some()
            || self.modal_open()
            || self.tab_menu.is_open()
            || self.switcher.is_open()
            || self.switcher_focus.is_focused(window)
            || self.image_menu.is_some()
            || self.rename_has_keys(window, cx)
        {
            return Keys::Elsewhere;
        }
        let focused = window.focused(cx);
        // Keys nothing in the window takes land on the window itself.
        let on_window = focused.as_ref().is_none_or(|f| *f == self.focus_handle);
        // gpui answers from the last drawn frame, and asserts there is one.
        let drawn = self.drawn_once && self.focus_handle.contains_focused(window, cx);
        // A handle no frame draws (its view is gone) leaves the keys to the
        // window, once a frame has had the chance to draw it.
        let gone = !drawn && self.surface.waited == focused;
        let panel = match self.column.target() {
            Occupant::Sidebar => {
                return match self.client.focus() {
                    Focus::Main => Keys::Main,
                    Focus::Sidebar if on_window || !drawn => Keys::Nav,
                    Focus::Sidebar => Keys::Main,
                };
            }
            // Settings' sidebar has no focus of its own: it takes the keys
            // the page leaves to the window.
            Occupant::Settings => {
                return match (on_window || gone, drawn) {
                    (true, _) => Keys::Nav,
                    (false, true) => Keys::Main,
                    (false, false) => Keys::NotDrawnYet,
                };
            }
            Occupant::Review => self.review.as_ref().map(|r| r.focus_handle(cx)),
            Occupant::Workspace => self.workspace.as_ref().map(|w| w.focus_handle(cx)),
            Occupant::Docs => self.docs.as_ref().map(|d| d.read(cx).focus_handle().clone()),
        };
        let Some(panel) = panel else {
            return Keys::Main;
        };
        if panel.is_focused(window) || (drawn && panel.contains_focused(window, cx)) {
            Keys::Nav
        } else if on_window || drawn || gone {
            Keys::Main
        } else {
            Keys::NotDrawnYet
        }
    }

    /// Whether the main area, or its main pane, has the main area's keys
    /// (in a split tab another pane may).
    pub(crate) fn main_has_pane_focus(&self) -> bool {
        self.shown_panes().is_none_or(|set| !set.lays_out() || set.main_focused())
    }

    /// Whether the shown tab's panes draw their own backgrounds, the main
    /// area under them none.
    pub(crate) fn panes_lay_out(&self) -> bool {
        self.shown_panes().is_some_and(|set| set.lays_out())
    }

    /// Whether the nav has the dark background (tests).
    #[cfg(test)]
    pub(crate) fn nav_is_dark(&self) -> bool {
        self.surface.on_nav
    }
}

/// What a test window painted, by point: the surface a region is on as the
/// screen gets it, rather than as the state says.
#[cfg(test)]
pub(crate) mod painted {
    use gpui::{Bounds, Corners, Hsla, Pixels, Point, Quad, ScaledPixels, Window};

    /// Whether `at` is in `bounds` with its corners rounded by `radii`.
    fn within(at: Point<ScaledPixels>, bounds: Bounds<ScaledPixels>, radii: Corners<ScaledPixels>) -> bool {
        if !bounds.contains(&at) {
            return false;
        }
        let (left, top) = (at.x < bounds.center().x, at.y < bounds.center().y);
        let r = match (left, top) {
            (true, true) => radii.top_left,
            (false, true) => radii.top_right,
            (true, false) => radii.bottom_left,
            (false, false) => radii.bottom_right,
        }
        .as_f32();
        // How far into the corner's square the point is, from its arc's center.
        let into = |near: f32, far: f32| (r - near.min(far)).max(0.0);
        let dx = into((at.x - bounds.left()).as_f32(), (bounds.right() - at.x).as_f32());
        let dy = into((at.y - bounds.top()).as_f32(), (bounds.bottom() - at.y).as_f32());
        dx * dx + dy * dy <= r * r
    }

    /// The color `q` puts at `at`: its border's or its fill's.
    fn color_at(q: &Quad, at: Point<ScaledPixels>) -> Option<Hsla> {
        if !q.content_mask.bounds.contains(&at) || !within(at, q.bounds, q.corner_radii) {
            return None;
        }
        let e = q.border_widths;
        let inner = Bounds::from_corners(
            gpui::point(q.bounds.left() + e.left, q.bounds.top() + e.top),
            gpui::point(q.bounds.right() - e.right, q.bounds.bottom() - e.bottom),
        );
        let radii = q.corner_radii.map(|r| (*r - e.top).max(ScaledPixels::from(0.0)));
        if within(at, inner, radii) {
            q.background.as_solid()
        } else {
            Some(q.border_color)
        }
    }

    /// The fills covering `at` in the last frame, lowest first.
    pub(crate) fn coats(window: &Window, at: Point<Pixels>) -> Vec<Hsla> {
        let at = at.scale(window.scale_factor());
        window
            .painted_quads()
            .iter()
            .filter_map(|q| color_at(q, at))
            .filter(|c| c.a > 0.0)
            .collect()
    }

    /// The surface at `at` in an opaque window: the last solid fill over it
    /// (under an overlay's scrim, if one is up).
    pub(crate) fn fill(window: &Window, at: Point<Pixels>) -> Option<Hsla> {
        coats(window, at).into_iter().rfind(|c| c.a >= 1.0)
    }

    /// Whether `a` and `b` reach the screen as the same color.
    pub(crate) fn same(a: Hsla, b: Hsla) -> bool {
        let rgb8 = |c: Hsla| {
            let c = c.to_rgb();
            [c.r, c.g, c.b, c.a].map(|v| (v * 255.0).round() as i32)
        };
        rgb8(a).iter().zip(rgb8(b)).all(|(a, b)| (a - b).abs() <= 1)
    }
}
