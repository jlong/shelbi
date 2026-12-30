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
//!
//! When the focus moves, the card slides from the one region to the other
//! ([`ShelbiWindow::slide_card`]), unless what is on screen changed with it.
//! Only the card: the keyboard is already where it went.
//!
//! Settings' sidebar has no focus of its own: it has the keys while they are
//! on the window. Its page has one that covers it (`views/settings_focus.rs`).
//! Which of the two was lit last says where the keys go when nothing has them
//! ([`ShelbiWindow::focus_settings_side`]).

use gpui::{Bounds, Focusable, Pixels, Size};

use super::*;
use crate::panes::PaneHome;
use crate::theme::motion::SharedTrack;

/// What [`ShelbiWindow`] remembers between frames to place its regions.
pub(crate) struct SurfaceState {
    /// Whether the nav had the focus at the last frame that could tell.
    on_nav: bool,
    /// Whether the last frame drew a dialog in a region.
    dialog: bool,
    /// Whether the last look couldn't tell yet.
    unsure: bool,
    /// Whether what floats over the regions had the keyboard last frame.
    elsewhere: bool,
    /// The themes drawn with, derived again only when the app's changes.
    surfaces: Option<Surfaces>,
    /// A focused handle no drawn frame had, already waited a frame for.
    waited: Option<gpui::FocusHandle>,
    /// The focused handle a drawn frame last had: one that isn't drawn any
    /// more has gone, and one that never was may still come.
    seen: Option<gpui::FocusHandle>,
    /// Whether the open workflow or agent editor was opened with the keyboard
    /// on Settings' page, which has it again when the editor closes.
    editor_from_page: bool,
    /// The regions as last drawn, and the card's way between them
    /// ([`card::track`]).
    pub(crate) track: SharedTrack,
    /// What the last frame showed.
    scene: Option<Scene>,
    /// The last frame's was still being put up: whose the keyboard is may
    /// not have been known.
    arriving: bool,
}

impl Default for SurfaceState {
    fn default() -> Self {
        Self {
            on_nav: false,
            dialog: false,
            unsure: false,
            elsewhere: false,
            surfaces: None,
            waited: None,
            seen: None,
            editor_from_page: false,
            track: card::track(),
            scene: None,
            arriving: false,
        }
    }
}

/// What a window shows, as far as the card goes: when any of it changes the
/// regions are other ones, or elsewhere, and the card is put on its region
/// rather than sent there. The panes of a split aren't in it: opening or
/// closing one is the focus moving to or from it.
#[derive(Debug, Clone, PartialEq)]
struct Scene {
    tab: Option<String>,
    page: Option<PaneHome>,
    settings: Option<SettingsPage>,
    /// What the leading column holds, while it shows.
    column: Option<Occupant>,
    /// Whether the tab's machine screen stands in for it.
    machine: bool,
    window: Size<Pixels>,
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
    /// On nothing, over Settings: the control that had them went away or let
    /// them go. The side that had it has them.
    Lost,
}

impl ShelbiWindow {
    /// Send the card to the region with the focus, and give `surfaces` as
    /// they are with it on its way. Where the card is now, while it slides;
    /// `None` once it is there, and at once when what the window shows
    /// changed or is changing (`moving`: the regions themselves are).
    pub(crate) fn slide_card(
        &mut self,
        surfaces: Surfaces,
        nav_shown: bool,
        moving: bool,
        now: Instant,
        window: &Window,
        cx: &App,
    ) -> (Surfaces, Option<Bounds<Pixels>>) {
        let scene = Some(Scene {
            tab: self.tabs.order().iter().find(|id| self.shows(id)).cloned(),
            page: self.pane_home(),
            settings: self.settings_page(cx).map(|_| self.settings_nav.selected()),
            column: nav_shown.then(|| self.column.target()),
            machine: self.machine_screen(cx).is_some(),
            window: window.viewport_size(),
        });
        let changed = std::mem::replace(&mut self.surface.scene, scene.clone()) != scene;
        let place = changed || moving || std::mem::take(&mut self.surface.arriving);
        // A project's first frame, or a view's, can come before the keyboard
        // is given to what it shows.
        self.surface.arriving = self.switch_hold.is_some() || (place && self.surface.unsure);
        let to = match surfaces.nav_is_card() {
            true => card::NAV.into(),
            false => match self.shown_panes().filter(|set| set.lays_out()) {
                Some(set) => set.region(set.layout.focused()),
                None => card::MAIN.into(),
            },
        };
        let mut track = self.surface.track.borrow_mut();
        // A pane just opened grows out of the one it split.
        if let Some(from) = track.selected().cloned() {
            track.expect(&to, &from);
        }
        track.select(Some(to), now, || place);
        if place {
            track.land();
        }
        track.pace(now);
        drop(track);
        self.with_card_on_its_way(surfaces, now)
    }

    /// `surfaces` as the card's place at `now` has them, and that place while
    /// it slides. The regions' colors go by where it is and have no time of
    /// their own.
    fn with_card_on_its_way(&self, surfaces: Surfaces, now: Instant) -> (Surfaces, Option<Bounds<Pixels>>) {
        let mut track = self.surface.track.borrow_mut();
        match track.frame(now) {
            Some(at) => (surfaces.sliding(card::covered(&track, at)), Some(at)),
            None => (surfaces, None),
        }
    }

    /// The themes the frame at `now` was drawn with.
    #[cfg(test)]
    pub(crate) fn drawn_surfaces(&self, now: Instant) -> Surfaces {
        let rest = self.surface.surfaces.clone().expect("a frame was drawn");
        self.with_card_on_its_way(rest, now).0
    }

    /// Whether the card is on its way.
    #[cfg(test)]
    pub(crate) fn card_slides(&self) -> bool {
        self.surface.track.borrow().is_sliding()
    }

    /// Put the card on its region from the next frame: whether it was on its
    /// way.
    #[cfg(test)]
    pub(crate) fn land_card(&mut self) -> bool {
        let slid = self.card_slides();
        self.surface.track.borrow_mut().land();
        slid
    }

    /// Work out which region has the focus and the theme each is drawn with.
    /// `nav_shown`: the leading column is on screen.
    pub(crate) fn sync_surfaces(&mut self, nav_shown: bool, window: &mut Window, cx: &mut Context<Self>) -> Surfaces {
        let dialog = surface::take_dialog_shown(window, cx);
        self.surface.dialog = dialog;
        let settings = self.settings_page(cx);
        let mut keys = match nav_shown || settings.is_some() {
            true => self.region_keys(dialog, window, cx),
            false => Keys::Main,
        };
        let floated = std::mem::replace(&mut self.surface.elsewhere, keys == Keys::Elsewhere);
        if let Some(page) = &settings {
            // A menu or a dialog over them leaves the keys on the window as
            // it closes: they are the side's that had them. (The sidebar is
            // lit already when it was pressed, or Ctrl+H went to it.)
            if floated && keys == Keys::Nav && !self.surface.on_nav {
                page.update(cx, |v, cx| v.refocus(window, cx));
                keys = Keys::Main;
            }
            // With its sidebar hidden the page is all there is, and has the
            // sidebar's keys too.
            if keys == Keys::Lost || (keys == Keys::Nav && !nav_shown) {
                keys = match self.surface.on_nav && nav_shown {
                    true => {
                        self.focus_handle.focus(window, cx);
                        Keys::Nav
                    }
                    false => {
                        page.update(cx, |v, cx| v.focus_page(window, cx));
                        Keys::Main
                    }
                };
            }
            if keys == Keys::Main {
                page.update(cx, |v, cx| v.note_focus(window, cx));
            }
        }
        if self.drawn_once && self.focus_handle.contains_focused(window, cx) {
            self.surface.seen = window.focused(cx);
        }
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
            // The sidebar went while a palette or a dialog was up.
            Keys::Elsewhere | Keys::NotDrawnYet if !nav_shown => self.surface.on_nav = false,
            Keys::Elsewhere | Keys::NotDrawnYet | Keys::Lost => {}
        }
        self.surface.unsure = keys == Keys::NotDrawnYet;
        if keys == Keys::NotDrawnYet {
            self.surface.waited = window.focused(cx);
            cx.defer_in(window, |_, _, cx| cx.notify());
        }
        let app = *cx.global::<Theme>();
        let surfaces = match self.surface.surfaces.take() {
            Some(was) => was.follow(app, self.surface.on_nav),
            None => Surfaces::new(app, self.surface.on_nav),
        };
        self.surface.surfaces = Some(surfaces.clone());
        surfaces
    }

    /// Whose keyboard focus the window's is, with the nav on screen.
    fn region_keys(&self, dialog: bool, window: &Window, cx: &App) -> Keys {
        // Menus, dialogs and the palette (the load menu is one) float over
        // the regions. A name's field is drawn in the nav's header or the tab
        // bar, and gives the keys back when it closes.
        if dialog
            || self.overlay.is_some()
            || self.dialog_open(cx)
            || self.tab_menu.is_open()
            || self.switcher.is_open()
            || self.switcher_focus.is_focused(window)
            || self.image_menu.is_some()
            || self.sim_pill_menu.is_some()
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
            // Settings' sidebar has no focus of its own: the keys are its own
            // on the window, and the page's on the page.
            Occupant::Settings => {
                return match &focused {
                    None => Keys::Lost,
                    Some(_) if on_window => Keys::Nav,
                    Some(_) if drawn => Keys::Main,
                    Some(_) if self.surface.seen == focused => Keys::Lost,
                    // A control still to come (Change Theme's gallery, before
                    // the config is read) is waited for once.
                    Some(_) if gone => Keys::Elsewhere,
                    Some(_) => Keys::NotDrawnYet,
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

    /// Settings while it shows one of its pages: not the workflow or agent
    /// editor, which has the whole window and no sidebar.
    pub(crate) fn settings_page(&self, cx: &App) -> Option<Entity<SettingsView>> {
        match &self.route {
            Route::Settings(view) if !view.read(cx).editing() => Some(view.clone()),
            _ => None,
        }
    }

    /// The settings sidebar is the side to light: it was pressed, or Settings
    /// opened. The keys go to the window.
    pub(crate) fn light_settings_sidebar(&mut self) {
        self.surface.on_nav = true;
    }

    /// Give the keyboard to the side of Settings that was lit: the page (or
    /// the control on it that had it), or the window for the sidebar.
    pub(crate) fn focus_settings_side(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.settings_page(cx).filter(|_| !self.surface.on_nav) {
            Some(page) => page.update(cx, |v, cx| v.refocus(window, cx)),
            None => self.focus_handle.focus(window, cx),
        }
    }

    /// Give Settings' page itself the keyboard: a control on it gave it up.
    pub(crate) fn focus_settings_page(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.settings_page(cx) {
            Some(page) => page.update(cx, |v, cx| v.focus_page(window, cx)),
            None => self.focus_handle.focus(window, cx),
        }
        cx.notify();
    }

    /// The workflow or agent editor is opening over the page: it works from
    /// the window's focus, as it has no page under it.
    pub(crate) fn focus_before_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.surface.editor_from_page = self.settings_page(cx).is_some_and(|v| v.read(cx).page_has_keys(window, cx));
        self.focus_handle.focus(window, cx);
    }

    /// The editor closed: the keyboard goes back to the side it was opened
    /// from.
    pub(crate) fn focus_after_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if std::mem::take(&mut self.surface.editor_from_page) {
            self.focus_settings_page(window, cx);
        } else {
            self.focus_handle.focus(window, cx);
            cx.notify();
        }
    }

    /// A press on Settings' page, once what is under the mouse has had it:
    /// the page has the keys, unless a control on it does.
    pub(crate) fn pressed_settings_page(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.overlay.is_some() || self.dialog_open(cx) {
            return;
        }
        if let Some(page) = self.settings_page(cx).filter(|v| !v.read(cx).page_has_keys(window, cx)) {
            page.update(cx, |v, cx| v.focus_page(window, cx));
            cx.notify();
        }
    }

    /// A press in the window under Settings that reached its frame. On the
    /// page or the sidebar it has moved the keys already; anywhere else (a
    /// notice's band, the gap that resizes the sidebar) it leaves them on the
    /// side that has them, where the window would take them for the sidebar.
    pub(crate) fn pressed_beside_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.surface.on_nav || window.default_prevented() {
            return;
        }
        if let Some(page) = self.settings_page(cx) {
            if !page.read(cx).page_has_keys(window, cx) {
                page.update(cx, |v, cx| v.focus_page(window, cx));
            }
            window.prevent_default();
        }
    }

    /// A key for whichever side of Settings has the keyboard. Whether it was
    /// one.
    pub(crate) fn settings_side_key(
        &mut self,
        chord: shelbi_state::keymap::KeyChord,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.focus_handle.is_focused(window) {
            return self.settings_key(chord, window, cx);
        }
        // A dialog on the page has its own keys, and so does a shortcut being
        // typed.
        let Some(page) = self.settings_page(cx).filter(|v| {
            let v = v.read(cx);
            !self.surface.dialog && !v.holds_keys(cx) && v.page_has_keys(window, cx)
        }) else {
            return false;
        };
        if page.update(cx, |v, cx| v.page_key(chord, window, cx)) {
            return true;
        }
        if chord.code == Key::Esc && chord.mods.is_empty() {
            self.leave_settings(window, cx);
            return true;
        }
        false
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
