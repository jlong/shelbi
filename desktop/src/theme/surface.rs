//! Which surface each region of a window sits on: the dark background
//! follows the focus.
//!
//! A window is made of regions: the nav (whatever the leading column holds:
//! the sidebar, a review's or a workspace's panel, Settings' sidebar, the
//! docs' tree) and the main area, or in a split tab each of its panes. The
//! one with the keyboard sits on `canvas`, every other one on `sidebar`, so
//! exactly one region is on `canvas` at any time. The window works out which
//! (`app_surface.rs`) and [`Surfaces`] turns that into the
//! theme each region paints from; nothing else decides a region's surface.
//!
//! A view doesn't ask where it is. The window builds and draws a region
//! [`on`] its theme, and while it does, [`Theme::of`] (which every view
//! reads) answers with that theme: one whose `canvas` is the main area's
//! surface as it is now, and whose `sidebar` is the nav's. So a board, a
//! document and a terminal all paint `theme.canvas` as they always did, and
//! land on the surface their region sits on, its tints worked out over it.
//! Only a few roles differ per region ([`Palette::placed`]): its surface,
//! what is worked out from it, and a text color that wouldn't read there.
//!
//! While the card slides from one region to another ([`super::card`]), each
//! region it touches paints from a mix of its two themes, by how much of it
//! the card covers ([`Surfaces::sliding`], [`Theme::between`]): what differs
//! between them changes with what the region sits on.
//!
//! What floats over the window (menus, dialogs, the palette, a notice band)
//! isn't a region: it paints from [`Theme::opaque`], which is the app's own
//! theme wherever it is asked for. The task pane over the board is part of
//! the main area, and paints from [`Theme::solid`], the region's.
//!
//! The two surfaces have to be told apart at a glance in every palette, so a
//! palette whose own are closer than [`MIN_STEP`] has its `sidebar` moved
//! ([`Palette::told_apart`]).

use std::borrow::BorrowMut;
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, VecDeque};

use gpui::{
    canvas, prelude::*, AnyElement, App, Bounds, Element, ElementId, Global, GlobalElementId, Hsla, InspectorElementId, IntoElement,
    LayoutId, Pixels, SharedString, Window, WindowId,
};
use shelbi_app::theme::{Appearance, Rgb};

use super::palette::{pairing_list, Pairing, Palette, Rgba, AA};
use super::{card, Theme};
use crate::panes::header::PaneFrame;

/// Where a theme is painted. Anything but [`Place::App`] is one region's.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Place {
    /// The app's own theme: the nav at rest, a focused main area, and
    /// everything that isn't a region.
    #[default]
    App,
    /// The nav with the focus: on `canvas`.
    NavFocused,
    /// The main area, or a pane, without it: on `sidebar`.
    MainResting,
}

/// The themes a window's regions paint from.
#[derive(Debug, Clone, PartialEq)]
pub struct Surfaces {
    app: Theme,
    nav_focused: Theme,
    main_resting: Theme,
    /// Whether the nav has the focus now (else the main area, or one of its
    /// panes, does).
    on_nav: bool,
    /// How much of each region the card covers (0 to 1), while it slides.
    covered: Option<HashMap<SharedString, f32>>,
}

impl Surfaces {
    /// The regions of a window painted with `app`, the nav focused or not.
    pub fn new(app: Theme, on_nav: bool) -> Self {
        Self {
            app,
            nav_focused: app.placed(Place::NavFocused),
            main_resting: app.placed(Place::MainResting),
            on_nav,
            covered: None,
        }
    }

    /// These for a window painted with `app`, its card at rest, re-deriving
    /// only what changed.
    pub fn follow(self, app: Theme, on_nav: bool) -> Self {
        if self.app == app {
            Self { on_nav, covered: None, ..self }
        } else {
            Self::new(app, on_nav)
        }
    }

    /// These while the card is on its way, covering this much of each region.
    pub fn sliding(self, covered: HashMap<SharedString, f32>) -> Self {
        Self { covered: Some(covered), ..self }
    }

    /// The theme of region `key`, `away` without the card and `on` with it:
    /// `is_card` says which at rest.
    fn region(&self, key: &str, is_card: bool, away: &Theme, on: &Theme) -> Theme {
        match &self.covered {
            Some(covered) => Theme::between(away, on, covered.get(key).copied().unwrap_or(0.0)),
            None if is_card => *on,
            None => *away,
        }
    }

    /// The app's own theme, for what isn't a region's.
    pub fn app(&self) -> &Theme {
        &self.app
    }

    /// The nav's theme.
    pub fn nav(&self) -> Theme {
        self.region(card::NAV, self.on_nav, &self.app, &self.nav_focused)
    }

    /// Whether the nav is the window's card ([`super::card`]), or will be
    /// once it has slid there.
    pub fn nav_is_card(&self) -> bool {
        self.on_nav
    }

    /// Whether the main area, or a pane, is the card (or will be, once it
    /// has slid there): `focused` as for [`Self::pane`].
    pub fn pane_is_card(&self, focused: bool) -> bool {
        focused && !self.on_nav
    }

    /// The theme of the main area, or of one pane, which is region `key`:
    /// `focused` when the main area's keys are its (a lone main area's always
    /// are).
    pub fn pane(&self, key: &str, focused: bool) -> Theme {
        self.region(key, self.pane_is_card(focused), &self.main_resting, &self.app)
    }

    /// The color of the line under the header of the main area, or of one
    /// pane, region `key`, for [`card::line`]. `None` while no part of the
    /// card is on it. `focused` as for [`Self::pane`].
    pub fn header_line(&self, key: &str, focused: bool) -> Option<Hsla> {
        let on_card = match &self.covered {
            Some(covered) => covered.get(key).is_some_and(|share| *share > 0.0),
            None => self.pane_is_card(focused),
        };
        on_card.then(|| self.app.header_line())
    }

    /// The theme of what is drawn on the window's background, in the main
    /// area but in no pane (a divider's line).
    pub fn between_panes(&self) -> &Theme {
        &self.main_resting
    }
}

impl Theme {
    /// The theme to paint with now: the region's being drawn ([`on`]), else
    /// the app's.
    pub fn of(cx: &App) -> Theme {
        cx.try_global::<Painting>().and_then(|p| p.theme.get()).unwrap_or_else(|| *cx.global::<Theme>())
    }
}

/// The theme of the region being built or drawn. A [`Cell`], so entering and
/// leaving a region in every frame tells no observer of [`Theme`] that the
/// theme changed. With it goes the pane the region is, for its header
/// ([`on_pane`]).
///
/// It also notes which windows drew a dialog inside a region
/// ([`dialog_shown`]) since they were last asked.
#[derive(Default)]
struct Painting {
    theme: Cell<Option<Theme>>,
    pane: RefCell<Option<PaneFrame>>,
    dialogs: RefCell<Vec<WindowId>>,
}

impl Global for Painting {}

/// The pane being built or drawn now, if one is.
pub fn pane_frame(cx: &App) -> Option<PaneFrame> {
    cx.try_global::<Painting>().and_then(|p| p.pane.borrow().clone())
}

/// Run `f` with [`Theme::of`] answering `theme`, and [`pane_frame`] answering
/// `pane` where there is one.
fn scoped<C: BorrowMut<App>, R>(theme: Theme, pane: Option<&PaneFrame>, cx: &mut C, f: impl FnOnce(&mut C) -> R) -> R {
    if !cx.borrow().has_global::<Painting>() {
        cx.borrow_mut().set_global(Painting::default());
    }
    let painting = cx.borrow().global::<Painting>();
    let outer = painting.theme.replace(Some(theme));
    let outer_pane = pane.map(|pane| painting.pane.replace(Some(pane.clone())));
    let out = f(cx);
    let painting = cx.borrow().global::<Painting>();
    painting.theme.set(outer);
    if let Some(outer) = outer_pane {
        painting.pane.replace(outer);
    }
    out
}

/// Says, while it is drawn, that a dialog is up inside a region (Settings'
/// own, over its page): its fields have the keyboard, and it is no region.
/// Every dialog's scrim carries one.
pub fn dialog_shown() -> impl IntoElement {
    canvas(
        |_, window, cx| {
            if let Some(painting) = cx.try_global::<Painting>() {
                painting.dialogs.borrow_mut().push(window.window_handle().window_id());
            }
        },
        |_, _, _, _| {},
    )
    .absolute()
    .size_0()
}

/// Whether the last frame of `window` drew a dialog inside a region.
pub fn take_dialog_shown(window: &Window, cx: &App) -> bool {
    let Some(painting) = cx.try_global::<Painting>() else {
        return false;
    };
    let id = window.window_handle().window_id();
    let mut dialogs = painting.dialogs.borrow_mut();
    let drawn = dialogs.len();
    dialogs.retain(|w| *w != id);
    dialogs.len() < drawn
}

/// A region's content on `theme`: built now with it, and drawn with it,
/// whatever views it holds.
pub fn on<C: BorrowMut<App>, E: IntoElement>(theme: &Theme, cx: &mut C, build: impl FnOnce(&Theme, &mut C) -> E) -> OnSurface {
    let child = scoped(*theme, None, cx, |cx| build(theme, cx).into_any_element());
    OnSurface { theme: *theme, pane: None, child }
}

/// [`on`] for a region that is a pane, whose header reads `pane`.
pub fn on_pane<C: BorrowMut<App>, E: IntoElement>(
    theme: &Theme,
    pane: PaneFrame,
    cx: &mut C,
    build: impl FnOnce(&Theme, &mut C) -> E,
) -> OnSurface {
    let child = scoped(*theme, Some(&pane), cx, |cx| build(theme, cx).into_any_element());
    OnSurface { theme: *theme, pane: Some(pane), child }
}

/// See [`on`]. It takes no room of its own: the child lays out as if it
/// stood here.
pub struct OnSurface {
    theme: Theme,
    pane: Option<PaneFrame>,
    child: AnyElement,
}

impl IntoElement for OnSurface {
    type Element = Self;

    fn into_element(self) -> Self {
        self
    }
}

impl Element for OnSurface {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        (scoped(self.theme, self.pane.as_ref(), cx, |cx| self.child.request_layout(window, cx)), ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _request_layout: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        scoped(self.theme, self.pane.as_ref(), cx, |cx| {
            self.child.prepaint(window, cx);
        });
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _request_layout: &mut (),
        _prepaint: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        scoped(self.theme, self.pane.as_ref(), cx, |cx| self.child.paint(window, cx));
    }
}

// ---- The palette's side -------------------------------------------------------

/// The least two surfaces differ by, in CIE L* (0 black, 100 white): a step
/// of 1 is about the least anyone sees between two touching fields, and 3.5
/// is plain on a laptop's screen at either end of the scale.
pub const MIN_STEP: f32 = 3.5;

/// A surface only moves darker while this much lightness is left under it:
/// below that a screen shows every near-black alike.
const DARK_ROOM: f32 = 2.0;

/// `c`'s CIE lightness, 0 to 100.
pub fn lightness(c: Rgb) -> f32 {
    let y = c.relative_luminance() as f32;
    if y > 0.008_856 {
        116.0 * y.cbrt() - 16.0
    } else {
        903.3 * y
    }
}

/// `c` moved the least distance that leaves it `step` of lightness from
/// `from`, the way it already differs. A color with no room left below
/// `from` goes above it instead.
pub fn set_apart(c: Rgb, from: Rgb, step: f32) -> Rgb {
    let base = lightness(from);
    let far_enough = |c: Rgb| (lightness(c) - base).abs() >= step;
    if far_enough(c) {
        return c;
    }
    let gap = lightness(c) - base;
    let darker = gap < 0.0 || (gap == 0.0 && base > 50.0);
    let (start, end) = match darker {
        true if base >= step + DARK_ROOM => (c, Rgb::hex(0x000000)),
        true => (from, Rgb::hex(0xffffff)),
        false => (c, Rgb::hex(0xffffff)),
    };
    (1..=200u16).map(|t| start.lerp(end, f32::from(t) / 200.0)).find(|c| far_enough(*c)).unwrap_or(end)
}

impl Palette {
    /// This palette with its `sidebar` at least [`MIN_STEP`] from its
    /// `canvas`. One that already is comes back as it is.
    pub fn told_apart(self) -> Self {
        let sidebar = Rgba { rgb: set_apart(self.sidebar.rgb, self.canvas.rgb, MIN_STEP), a: self.sidebar.a };
        Self { sidebar, ..self }
    }

    /// The nav's surfaces while it has the focus: `sidebar`, which its views
    /// paint, is the canvas, and the selected row's chip the sidebar's color
    /// (it was the canvas, which the row now sits on).
    fn nav_focused(self) -> Self {
        Self { sidebar: self.canvas, nav_selected: self.sidebar, ..self }
    }

    /// The main area's surfaces (or a pane's) without the focus: `canvas`,
    /// which its views paint, is the sidebar's color, and so is the command
    /// well, the canvas inside a divider. A card and a textbox keep the step
    /// they have from the canvas where the sidebar's color came too near
    /// them. The two heaviest tints under loud text, a selected row's and a
    /// pressed button's, thin where the lighter ground would lift them too
    /// near it: that text has no room left to move.
    fn main_resting(self) -> Self {
        let canvas = self.sidebar;
        let kept = |fill: Rgba| {
            let step = (lightness(fill.rgb) - lightness(self.canvas.rgb)).abs().min(MIN_STEP);
            Rgba { rgb: set_apart(fill.rgb, canvas.rgb, step), a: fill.a }
        };
        Self {
            canvas,
            well: if self.well == self.canvas { canvas } else { self.well },
            card: kept(self.card),
            textbox: kept(self.textbox),
            selection: self.thinned(self.selection, |p| p.canvas, canvas),
            background_active: self.thinned(
                self.background_active,
                |p| p.canvas,
                canvas,
            ),
            ..self
        }
    }

    /// `tint` as opaque as it can be for `text_loud` to read on it with this
    /// palette on `canvas` as it does now, or at AA; `ground` is what it lies
    /// on.
    fn thinned(self, tint: Rgba, ground: impl Fn(&Self) -> Rgba, canvas: Rgba) -> Rgba {
        let reads = |p: &Self, tint: Rgba| {
            let bg = tint.over(ground(p).rgb);
            p.text_loud.over(bg).contrast_ratio(bg)
        };
        let least = reads(&self, tint).min(AA);
        let there = Self { canvas, ..self };
        (0..=tint.a).rev().map(|a| Rgba { a, ..tint }).find(|t| reads(&there, *t) >= least).unwrap_or(tint)
    }

    /// This palette as `place`'s region paints it: the region's surface in
    /// place, and each text, icon and edge role that reads worse there than
    /// it does in the app's own palette moved just far enough to read as
    /// well, or to its minimum where it read better than that. The last few
    /// are kept: every window asks for the same two, and a slider's drag for
    /// the same ones at each opacity.
    pub fn placed(self, place: Place) -> Self {
        if place == Place::App {
            return self;
        }
        thread_local! {
            static PLACED: RefCell<VecDeque<(Palette, Place, Palette)>> = const { RefCell::new(VecDeque::new()) };
        }
        const KEPT: usize = 8;
        PLACED.with(|kept| {
            let mut kept = kept.borrow_mut();
            if let Some((.., placed)) = kept.iter().find(|(p, at, _)| *at == place && *p == self) {
                return *placed;
            }
            let surfaces = match place {
                Place::NavFocused => self.nav_focused(),
                _ => self.main_resting(),
            };
            let placed = surfaces.reading_as(&self);
            kept.truncate(KEPT - 1);
            kept.push_front((self, place, placed));
            placed
        })
    }

    /// This palette, on surfaces of its own, with each role drawn in front
    /// reading as it does in `app`: one that falls short of the ratio it has
    /// there (or of its minimum, where it is better than that) moves toward
    /// the text's end of the scale, the least that meets every pairing it is
    /// drawn in.
    fn reading_as(mut self, app: &Palette) -> Self {
        let least: Vec<f64> = pairing_list(app).iter().map(|x| x.ratio().min(x.min)).collect();
        let ink = Rgb::hex(if self.appearance == Appearance::Dark { 0xffffff } else { 0x000000 });
        // A role moved can be what another is drawn on (a checked box under
        // its mark), so look again until nothing moves.
        for _ in 0..4 {
            let pairings = pairing_list(&self);
            let mut short: Vec<&str> = Vec::new();
            for (x, least) in pairings.iter().zip(&least) {
                if x.ratio() < *least && !short.contains(&x.fg_role()) {
                    short.push(x.fg_role());
                }
            }
            if short.is_empty() {
                break;
            }
            for role in short {
                let drawn: Vec<(&Pairing, f64)> =
                    pairings.iter().zip(least.iter().copied()).filter(|(x, _)| x.fg_role() == role).collect();
                let moved = |c: Rgba, t: f32| Rgba {
                    rgb: c.rgb.lerp(ink, t),
                    a: (f32::from(c.a) + (255.0 - f32::from(c.a)) * t).round() as u8,
                };
                let reads = |t: f32| {
                    drawn.iter().all(|(x, least)| {
                        let bg = x.bg.rgb;
                        moved(x.fg, t).over(bg).contrast_ratio(bg) >= *least
                    })
                };
                if let Some(t) = (1..=200u16).map(|t| f32::from(t) / 200.0).find(|t| reads(*t)) {
                    self = self.map_named(|name, c| if name == role { moved(c, t) } else { c });
                }
            }
        }
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::palette::NON_TEXT;
    use crate::theme::{omarchy, rgb_hsla, TerminalSurface};
    use gpui::WindowAppearance;
    use shelbi_app::theme::catalog::PALETTES;
    use shelbi_app::theme::{ClientTheme, ThemePreference};
    use shelbi_term::render::Rgb as TermRgb;

    /// Every palette the desktop can paint: Roadster's two and the catalog's
    /// (which an Omarchy machine's theme is one of).
    fn palettes() -> Vec<(String, Palette)> {
        let mut all = vec![("roadster dark".to_string(), Palette::dark()), ("roadster light".to_string(), Palette::light())];
        all.extend(PALETTES.iter().map(|p| (p.id.to_string(), omarchy::catalog_theme(p).palette)));
        all
    }

    fn gap(p: &Palette) -> f32 {
        (lightness(p.canvas.rgb) - lightness(p.sidebar.rgb)).abs()
    }

    /// The test the two surfaces hang on: which region has the focus is told
    /// by them alone.
    #[test]
    fn the_two_surfaces_are_told_apart_in_every_palette_at_every_contrast() {
        let mut close = Vec::new();
        for (name, p) in palettes() {
            for contrast in [0, 1, 25, 50, 75, 100] {
                let at = p.with_contrast(contrast);
                if gap(&at) < MIN_STEP {
                    close.push(format!("{name} at {contrast}%: {:.2}", gap(&at)));
                }
                // The regions swap the same two, whichever has the focus.
                let (nav, main) = (at.placed(Place::NavFocused), at.placed(Place::MainResting));
                assert_eq!((nav.sidebar, main.canvas), (at.canvas, at.sidebar), "{name} at {contrast}%");
                assert_eq!(nav.nav_selected, at.sidebar, "{name}: the selected row stands off the focused nav");
            }
        }
        assert!(close.is_empty(), "too close to tell apart:\n{}", close.join("\n"));
    }

    /// What is drawn on a region reads on either surface: as well as the
    /// app's own palette has it, or past its minimum.
    #[test]
    fn every_pairing_holds_on_either_surface() {
        let mut lost = Vec::new();
        for (name, p) in palettes() {
            for contrast in [0, 50, 100] {
                let at = p.with_contrast(contrast);
                let own = pairing_list(&at);
                for place in [Place::NavFocused, Place::MainResting] {
                    for (was, now) in own.iter().zip(pairing_list(&at.placed(place))) {
                        if now.ratio() + 0.01 < was.ratio().min(was.min) {
                            lost.push(format!("{name} at {contrast}%, {place:?}: {} {:.2} -> {:.2}", now.what, was.ratio(), now.ratio()));
                        }
                    }
                }
            }
        }
        assert!(lost.is_empty(), "{}", lost.join("\n"));
    }

    /// Only surfaces and the text that needs it change: nothing else about a
    /// region says where the focus is.
    #[test]
    fn a_region_changes_its_surface_and_what_is_worked_out_from_it() {
        use crate::theme::contrast::{class, Class};
        for (name, p) in palettes() {
            for place in [Place::NavFocused, Place::MainResting] {
                for ((role, was), (_, now)) in p.roles().into_iter().zip(p.placed(place).roles()) {
                    if was == now {
                        continue;
                    }
                    let may = match class(role) {
                        Some(Class::Surface) => ["canvas", "sidebar", "well", "card", "textbox", "nav_selected"].contains(&role),
                        Some(Class::Kept) => ["check_fill", "selection", "background_active"].contains(&role),
                        _ => true,
                    };
                    assert!(may, "{name}, {place:?}: {role} moved from {was:?} to {now:?}");
                }
            }
            assert_eq!(p.placed(Place::App), p);
        }
    }

    /// A terminal's colors on both surfaces: the sixteen and the defaults
    /// read on the sidebar's color as they do on the canvas, or at AA.
    #[test]
    fn terminal_colors_read_on_both_surfaces() {
        let ratio = |c: TermRgb, bg: TermRgb| Rgb::new(c.r, c.g, c.b).contrast_ratio(Rgb::new(bg.r, bg.g, bg.b));
        let mut themes: Vec<(String, Theme)> = [ThemePreference::Dark, ThemePreference::Light]
            .map(|p| (format!("{p:?}"), Theme::resolve(p, WindowAppearance::Dark)))
            .into();
        for p in PALETTES {
            let appearance = match p.colors().mode {
                shelbi_app::theme::Appearance::Dark => ThemePreference::Dark,
                shelbi_app::theme::Appearance::Light => ThemePreference::Light,
            };
            themes.push((p.id.into(), Theme::resolve_in(None, named(p.id, appearance), 0, WindowAppearance::Dark)));
        }
        let mut lost = Vec::new();
        for (name, theme) in themes {
            let resting = theme.placed(Place::MainResting);
            for surface in [TerminalSurface::Terminal, TerminalSurface::Canvas] {
                let (own, on) = (theme.terminal_palette(surface), resting.terminal_palette(surface));
                assert_eq!(rgb_hsla(on.background), theme.sidebar, "{name}: the nav's color");
                assert_eq!(resting.terminal_surface(surface), theme.sidebar, "{name}: its insets too");
                let defaults = [
                    ("foreground", own.foreground, on.foreground, AA),
                    ("bold", own.bold_foreground, on.bold_foreground, AA),
                    ("dim", own.dim_foreground, on.dim_foreground, NON_TEXT),
                    ("cursor", own.cursor, on.cursor, AA),
                ];
                let ansi = own.ansi.into_iter().zip(on.ansi).map(|(a, b)| ("ansi", a, b, AA));
                for (ix, (what, was, now, min)) in defaults.into_iter().chain(ansi).enumerate() {
                    let least = ratio(was, own.background).min(min);
                    if ratio(now, on.background) + 0.01 < least {
                        lost.push(format!("{name}: {what} #{ix}: {:.2} < {least:.2}", ratio(now, on.background)));
                    }
                }
            }
            // With the focus, and beside a focused nav's chip, nothing moved.
            assert_eq!(theme.placed(Place::App), theme, "{name}");
            assert_eq!(theme.placed(Place::NavFocused).terminal, theme.terminal, "{name}");
        }
        assert!(lost.is_empty(), "{}", lost.join("\n"));
    }

    fn named(id: &str, appearance: ThemePreference) -> ClientTheme {
        ClientTheme::read(&shelbi_app::theme::ThemeSetting {
            theme: Some(id.into()),
            appearance: Some(appearance),
            ..Default::default()
        })
        .0
    }

    #[test]
    fn set_apart_moves_the_least_it_can() {
        // Far enough already: as it is.
        let (c, from) = (Rgb::hex(0x2c3140), Rgb::hex(0x1e2330));
        assert_eq!(set_apart(c, from, MIN_STEP), c);
        // Too close: away from the canvas, the way it already was, no
        // further than it takes.
        for (c, from) in [(0xfcfcfd, 0xffffff), (0x1a1b26, 0x1c1d28), (0x202028, 0x1e1e26)] {
            let (c, from) = (Rgb::hex(c), Rgb::hex(from));
            let moved = set_apart(c, from, MIN_STEP);
            let d = |c: Rgb| lightness(c) - lightness(from);
            assert_eq!(d(c) < 0.0, d(moved) < 0.0);
            assert!((MIN_STEP..MIN_STEP + 1.0).contains(&d(moved).abs()), "{moved:?}: {}", d(moved));
        }
        // Darker than a near-black has nowhere to go: lighter than it.
        let black = Rgb::hex(0x050505);
        let moved = set_apart(Rgb::hex(0x030303), black, MIN_STEP);
        assert!(lightness(moved) >= lightness(black) + MIN_STEP, "{moved:?}");
    }

    /// The opaque theme an overlay paints from is the app's wherever it is
    /// asked for; the solid one is the region's.
    #[test]
    fn an_overlay_is_the_same_over_every_region() {
        let app = Theme::resolve(ThemePreference::Dark, WindowAppearance::Dark).with_opacity(0.7);
        for place in [Place::NavFocused, Place::MainResting] {
            let region = app.placed(place);
            assert_eq!(region.opaque(), app.opaque());
            assert_eq!(region.opacity(), 0.7);
            assert!(region.translucent() && !region.solid().translucent());
            assert_eq!(region.solid(), app.opaque().placed(place));
        }
        assert_eq!(app.placed(Place::MainResting).solid().canvas, app.opaque().sidebar);
    }
}
