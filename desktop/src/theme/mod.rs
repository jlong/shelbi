//! The desktop's colors: its own palette ([`palette`]), the Figma design
//! system's tokens as semantic roles, with the type styles and component
//! shapes that go with them ([`style`]).
//!
//! The TUI keeps the shared tokens ([`shelbi_app::theme`]); the desktop no
//! longer paints them. Views read roles (`theme.sidebar`, `theme.muted`,
//! `theme.icon`), never a hue or a TUI token name. Where a shared view model
//! names a meaning (a [`Tone`], a badge's [`DecorationColor`]),
//! [`Theme::tone`] and [`Theme::decoration`] map it onto the Figma color for
//! the same meaning.
//!
//! The desktop's theme setting (`desktop.theme` / `desktop.appearance` in
//! `~/.shelbi/config.yaml`) picks the theme, through the resolver the TUI
//! shares ([`shelbi_app::theme::resolve`]): unset follows Omarchy where it
//! runs and is Roadster elsewhere; `roadster` is the built-in palette in
//! `appearance` (`auto` follows the window's appearance, and
//! [`follow_system`] re-resolves it when the system switches between light
//! and dark while the app runs; `dark` and `light` pin the theme and the
//! window chrome with it); `omarchy` follows Omarchy's active theme; a
//! theme's id paints that catalog palette ([`omarchy::SystemTheme`]).
//!
//! The window's translucency ([`window`]) is a resolve-time change too: the
//! surface roles take the window opacity as their alpha, and the opaque
//! fills that sit on them become tints of the glass ([`glass`],
//! [`Theme::with_opacity`]); text, icons, borders and overlays keep theirs.
//!
//! So is the contrast setting ([`contrast`]): it moves the palette's roles
//! apart (darker surfaces and brighter text in Dark, the reverse in Light)
//! before the opacity is applied, and leaves the terminals' colors as they
//! are ([`Theme::with_contrast`]).

pub mod card;
pub mod contrast;
pub mod diff;
pub mod fold;
pub mod glass;
pub mod motion;
pub mod omarchy;
pub mod palette;
pub mod spring;
pub mod style;
pub mod surface;
pub mod window;

use std::ops::Deref;

use gpui::{rgba, App, Context, Global, Hsla, Subscription, Window, WindowAppearance};
use shelbi_app::theme::resolve::resolve;
use shelbi_app::theme::contrast::raise;
use shelbi_app::theme::{
    Appearance, ClientTheme, Environment, Paint, Rgb, ThemeChoice, ThemeClient, ThemePreference, Tone,
};
use shelbi_palette::DecorationColor;
use shelbi_term::render::Rgb as TermRgb;

pub use palette::{Palette, Rgba};
pub use surface::Place;

/// The resolved theme, installed as a gpui [`Global`]. Views read the roles
/// through [`Theme::of`] (`Theme::of(cx).muted`), which answers with the
/// theme of the region being drawn ([`surface`]).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Theme {
    /// The desktop's theme setting this theme was resolved from, kept so an
    /// appearance change or an Omarchy switch can re-resolve it.
    pub setting: ClientTheme,
    /// The theme painted, after the resolver's fallbacks.
    pub choice: ThemeChoice,
    colors: Palette<Hsla>,
    /// The terminal element's colors for this appearance.
    pub terminal: TerminalPalette,
    /// The `canvas` role at this theme's contrast, opaque, as a terminal
    /// color: the default background of a pane on
    /// [`TerminalSurface::Canvas`] ([`Theme::terminal_palette`]).
    canvas_rgb: TermRgb,
    /// `terminal`'s default background, as the views under a terminal paint
    /// it ([`Theme::terminal_canvas`]).
    terminal_ground: Hsla,
    /// The window opacity the surface roles carry, 0 to 1 (1 is opaque).
    opacity: f32,
    /// The contrast setting the roles were moved by, in percent (0 is the
    /// palette as designed).
    contrast: u8,
    /// The active Omarchy theme, which following Omarchy paints from in
    /// place of the built-in palette ([`omarchy`]); `None` off Omarchy.
    system: Option<omarchy::SystemTheme>,
    /// The palette painted when it isn't Roadster (Omarchy's, or a catalog
    /// palette), derived once when resolved, so a contrast or opacity
    /// change doesn't derive it again.
    painted: Option<omarchy::SystemTheme>,
    /// The window's appearance this theme was resolved against (which an
    /// Omarchy theme or a pinned setting can paint over), kept so a
    /// re-resolve (the contrast, the opacity, Omarchy coming or going)
    /// starts from the window, not from what was painted.
    window: WindowAppearance,
    /// Which of a window's regions this paints ([`surface`]).
    place: Place,
    /// While the window's card slides over the region ([`Theme::between`]):
    /// the region's other theme, and how far this one is toward it.
    toward: Option<(Place, f32)>,
    /// The window's card is on its way somewhere, and shows through every
    /// region ([`Theme::nested`]).
    card_moving: bool,
    /// While the window's card slides over the region: the fills that trade
    /// colors with the surface they sit on, as the region has them off the
    /// card and on it ([`Theme::chip_sides`]).
    sides: Option<CardSides>,
}

/// A role as a region has it off the window's card and on it, while the card
/// slides over the region: a fill painted with it is cut where the card's
/// edge is ([`card::split_fill`]).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Sides {
    pub off: Hsla,
    pub on: Hsla,
}

/// The roles a region's fills take from the surface on the other side of the
/// card's edge: the selected row's chip (`nav_selected`) is the color of the
/// surface it isn't on, and a badge on the chip is the chip's own
/// (`sidebar`). Mixed, as every other role is, they would pass through the
/// color of what is under them half way and come out the other side
/// inverted, ahead of the card.
#[derive(Debug, Clone, Copy, PartialEq)]
struct CardSides {
    nav_selected: Sides,
    sidebar: Sides,
}

impl Deref for Theme {
    type Target = Palette<Hsla>;

    fn deref(&self) -> &Self::Target {
        &self.colors
    }
}

impl Global for Theme {}

/// A hue a chip or badge is tinted with: its text color and the tint behind
/// it come from the same scale.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hue {
    Neutral,
    Yellow,
    Red,
}

impl Theme {
    /// Roadster in `preference` in a window whose system appearance is
    /// `system`.
    #[cfg(test)]
    pub fn resolve(preference: ThemePreference, system: WindowAppearance) -> Self {
        Self::resolve_with(preference, 0, system)
    }

    /// Roadster in `preference` at `contrast` percent ([`contrast`]), in a
    /// window whose system appearance is `system`. The terminal palette is
    /// the standard palette's at every contrast: a session's default colors
    /// and its ANSI sixteen don't move with the setting.
    #[cfg(any(test, feature = "visual-check"))]
    pub fn resolve_with(preference: ThemePreference, contrast: u8, system: WindowAppearance) -> Self {
        Self::resolve_in(None, ClientTheme::roadster(preference), contrast, system)
    }

    /// The theme for the desktop's `setting` at `contrast` percent, in a
    /// window whose system appearance is `system`, on a machine whose
    /// desktop theme is `source` (the active Omarchy theme, [`omarchy`]):
    /// the shared resolver ([`shelbi_app::theme::resolve`]) picks what to
    /// paint. Following Omarchy paints from `source` and a catalog palette
    /// from its colors, each in its own appearance whatever the window's;
    /// Roadster is the built-in palette.
    pub fn resolve_in(
        source: Option<omarchy::SystemTheme>,
        setting: ClientTheme,
        contrast: u8,
        system: WindowAppearance,
    ) -> Self {
        let env = Environment {
            omarchy: source.map(|s| s.colors),
            system_is_dark: Some(is_dark(system)),
        };
        let resolved = resolve(setting, &env);
        let painted = match resolved.paint {
            Paint::Roadster(_) => None,
            Paint::Omarchy(_) => source,
            Paint::Palette(p) => Some(omarchy::catalog_theme(p)),
        };
        Self::build(Built {
            setting,
            choice: resolved.choice,
            appearance: resolved.paint.appearance(),
            painted,
            system: source,
            contrast,
            window: system,
            place: Place::App,
        })
    }

    /// The theme for what was resolved, at its contrast, opaque.
    fn build(b: Built) -> Self {
        let (standard, terminal) = match b.painted {
            Some(theme) => (theme.palette, theme.terminal),
            None => {
                let standard = Palette::for_appearance(b.appearance);
                (standard, TerminalPalette::for_palette(&standard))
            }
        };
        let contrast = b.contrast.min(*contrast::CONTRAST_RANGE.end());
        let app = standard.with_contrast(contrast);
        let colors = app.placed(b.place);
        let canvas = colors.canvas.rgb;
        // A terminal on its own canvas keeps its own colors; on the
        // sidebar's, its default background is that, whatever the contrast.
        let terminal = match b.place {
            Place::MainResting => terminal.on_surface(&colors),
            Place::App | Place::NavFocused => terminal,
        };
        Self {
            setting: b.setting,
            choice: b.choice,
            terminal,
            terminal_ground: rgb_hsla(terminal.background),
            canvas_rgb: TermRgb::new(canvas.r, canvas.g, canvas.b),
            colors: colors.map(hsla),
            opacity: 1.0,
            contrast,
            system: b.system,
            painted: b.painted,
            window: if is_dark(b.window) { WindowAppearance::Dark } else { WindowAppearance::Light },
            place: b.place,
            toward: None,
            card_moving: false,
            sides: None,
        }
    }

    /// The theme of a region the window's card is sliding over: `away`'s
    /// (without the card) and `on`'s (with it), `t` of the way from the first
    /// to the second. Every role is mixed, so what differs between the two
    /// changes as smoothly as the card moves. A terminal's own colors are the
    /// nearer theme's: mixing them would lay every row out again in every
    /// frame, and what differs in them is slight. The fills that trade colors
    /// with their surface keep both ends, to be cut at the card's edge
    /// ([`Theme::chip_sides`]).
    pub fn between(away: &Theme, on: &Theme, t: f32) -> Theme {
        let sides = |role: fn(&Palette<Hsla>) -> Hsla| Sides { off: role(&away.colors), on: role(&on.colors) };
        let sides = CardSides { nav_selected: sides(|p| p.nav_selected), sidebar: sides(|p| p.sidebar) };
        let (near, far, t) = if t < 0.5 { (away, on, t) } else { (on, away, 1.0 - t) };
        let mix = |a: Hsla, b: Hsla| if a == b { a } else { motion::mix(a, b, t) };
        Theme {
            colors: near.colors.zip(&far.colors, mix),
            terminal_ground: mix(near.terminal_ground, far.terminal_ground),
            toward: (t > 0.0).then_some((far.place, t)),
            card_moving: true,
            sides: Some(sides),
            ..*near
        }
    }

    /// Whether the window's card is on its way somewhere, showing through
    /// this region.
    pub fn card_moving(&self) -> bool {
        self.card_moving
    }

    /// While the window's card slides over this region: the selected row's
    /// chip (`nav_selected`) off the card and on it. The chip is the color of
    /// the surface it doesn't sit on, so it is cut where the card's edge
    /// crosses it rather than mixed. `None` at rest.
    pub fn chip_sides(&self) -> Option<Sides> {
        self.sides.filter(|_| self.card_moving).map(|s| s.nav_selected)
    }

    /// [`Theme::chip_sides`] for a fill on the chip in the region's `sidebar`
    /// (a count badge on the selected row).
    pub fn sidebar_sides(&self) -> Option<Sides> {
        self.sides.filter(|_| self.card_moving).map(|s| s.sidebar)
    }

    /// What this theme was built from, at `contrast`, for `place`:
    /// re-building it re-derives nothing.
    fn rebuilt(&self, contrast: u8, place: Place) -> Self {
        Self::build(Built {
            setting: self.setting,
            choice: self.choice,
            appearance: self.appearance,
            painted: self.painted,
            system: self.system,
            contrast,
            window: self.window,
            place,
        })
    }

    /// This theme as `place`'s region paints it ([`surface`]), its opacity
    /// kept.
    pub fn placed(self, place: Place) -> Self {
        if self.place == place {
            return self;
        }
        self.rebuilt(self.contrast, place).with_opacity(self.opacity)
    }

    /// This theme at `contrast` percent, its opacity kept.
    pub fn with_contrast(self, contrast: u8) -> Self {
        self.rebuilt(contrast, self.place).with_opacity(self.opacity)
    }

    /// This theme on a machine whose desktop theme is now `source`, its
    /// setting, contrast and opacity kept.
    pub fn with_system(self, source: Option<omarchy::SystemTheme>) -> Self {
        Self::resolve_in(source, self.setting, self.contrast, self.window).with_opacity(self.opacity)
    }

    /// What the machine says about the theme now: the active Omarchy
    /// theme's colors and the window's appearance (the resolver's
    /// [`Environment`]).
    pub fn environment(&self) -> Environment {
        Environment {
            omarchy: self.system.map(|s| s.colors),
            system_is_dark: Some(is_dark(self.window)),
        }
    }

    /// Whether this theme paints from the active Omarchy theme.
    pub fn follows_omarchy(&self) -> bool {
        self.choice == ThemeChoice::Omarchy
    }

    /// The contrast setting the roles carry, in percent.
    pub fn contrast(&self) -> u8 {
        self.contrast
    }

    /// The surface a terminal pane sits on: the terminals' own default
    /// background (`canvas` at contrast 0) at the window's opacity. A view
    /// hosting a terminal paints it (through [`Theme::nested`]) so the
    /// grid's insets match the grid whatever the contrast.
    pub fn terminal_canvas(&self) -> Hsla {
        self.terminal_ground.opacity(self.opacity)
    }

    /// The terminal colors for a pane on `surface`: [`Theme::terminal`],
    /// with the default background the `canvas` role at this contrast for
    /// [`TerminalSurface::Canvas`]. The ANSI sixteen, the foreground and the
    /// cursor are the terminal's either way.
    pub fn terminal_palette(&self, surface: TerminalSurface) -> TerminalPalette {
        match surface {
            TerminalSurface::Terminal => self.terminal,
            TerminalSurface::Canvas => TerminalPalette {
                background: self.canvas_rgb,
                ..self.terminal
            },
        }
    }

    /// What a view hosting a terminal pane on `surface` paints (through
    /// [`Theme::nested`]) so the grid's insets match the grid: the
    /// [`terminal_canvas`](Self::terminal_canvas), or the `canvas` role.
    /// Both are at the window's opacity.
    pub fn terminal_surface(&self, surface: TerminalSurface) -> Hsla {
        match surface {
            TerminalSurface::Terminal => self.terminal_canvas(),
            TerminalSurface::Canvas => self.canvas,
        }
    }

    /// This theme in a window `opacity` (0 to 1) opaque: the window's
    /// surfaces, the main area (`canvas`) and the leading column
    /// (`sidebar`), take it as their alpha, and the terminals' default
    /// background follows them (`TerminalElement`). The opaque fills laid on
    /// them (a card, a textbox's well, the workflow badge, the selected nav
    /// row, a keycap) become tints that paint their solid color over the
    /// opaque surface, their alpha scaled by the opacity, so the glass shows
    /// through them too ([`glass`]). Every other role keeps its color: text,
    /// icons and borders stay as they are, and the fills that are already
    /// tints let the glass through by themselves. The command well, the
    /// canvas inside a divider, is the glass itself while translucent (a
    /// second coat would thicken it). At 1 this is the palette exactly.
    pub fn with_opacity(self, opacity: f32) -> Self {
        let opacity = opacity.clamp(0.0, 1.0);
        let mut theme = self.solid();
        theme.opacity = opacity;
        if opacity < 1.0 {
            theme.colors = glass::glass(&theme.colors, opacity);
        }
        theme
    }

    /// This theme in an opaque window: the palette at its contrast, for the
    /// region it paints. For what covers part of its own region and belongs
    /// to it (the task pane over the board, a form's pinned bar): it hides
    /// what is under it and sits on the region's surface, dark with the
    /// focus. What floats over the window paints from [`Theme::opaque`].
    pub fn solid(&self) -> Self {
        let solid = match self.toward {
            _ if !self.translucent() => *self,
            None => self.rebuilt(self.contrast, self.place),
            Some((far, t)) => Self::between(&self.rebuilt(self.contrast, self.place), &self.rebuilt(self.contrast, far), t),
        };
        // It hides what is under it: no card shows through, so no fill of it
        // is cut at the card's edge.
        Self { card_moving: false, sides: None, ..solid }
    }

    /// The tint for the fill role `fill` laid on the fill role `base`
    /// rather than on the canvas (the board's workflow badge on a card): the
    /// tint that paints `fill`'s solid color over `base`'s, at the window
    /// opacity. Both must be roles this theme tints over the canvas
    /// ([`glass::OnGlass::TintOverCanvas`]), or surfaces. The role itself
    /// while opaque.
    pub fn fill_on(&self, fill: Hsla, base: Hsla) -> Hsla {
        if !self.translucent() {
            return fill;
        }
        let canvas = Hsla { a: 1.0, ..self.colors.canvas };
        let solid = |c: Hsla| glass::over(Hsla { a: c.a / self.opacity, ..c }, canvas);
        let tint = glass::unblend(solid(fill), solid(base));
        Hsla { a: tint.a * self.opacity, ..tint }
    }

    /// The line under the focused pane's header: what a pane without the
    /// focus shows, the window's background (`sidebar`), whatever the theme or
    /// contrast. On glass it is the tint that makes the canvas that color
    /// ([`Theme::fill_on`]): a second coat of the background would let less of
    /// the desktop through. So it goes on the window's card and nowhere else
    /// ([`card::line`]), and is the app's own theme's, which the card is
    /// painted with ([`surface::Surfaces::header_line`]).
    pub fn header_line(&self) -> Hsla {
        self.fill_on(self.sidebar, self.canvas)
    }

    /// The window opacity the surfaces carry (1 is opaque).
    pub fn opacity(&self) -> f32 {
        self.opacity
    }

    /// Whether the window's surfaces are see-through.
    pub fn translucent(&self) -> bool {
        self.opacity < 1.0
    }

    /// The app's own theme with opaque surfaces and fills: an overlay (a
    /// dialog, a menu, a notice band) paints from it, so it stays readable
    /// over a translucent window, as does a fill whose drop shadow would
    /// show through it. It is the same whichever region it's asked for in:
    /// what floats over a window looks alike wherever the focus is.
    pub fn opaque(&self) -> Self {
        if self.place == Place::App && self.toward.is_none() {
            self.solid()
        } else {
            self.rebuilt(self.contrast, Place::App)
        }
    }

    /// `surface` for a layer that sits on that same surface (a view in the
    /// main area, a panel in the leading column): the role while the window
    /// is opaque, where it still hides what slides beneath it, and nothing
    /// while it is translucent, where a second coat would thicken the glass.
    /// Nothing either while the window's card slides under the regions
    /// ([`Theme::between`]): the window's background, which is what the
    /// region sits on anyway, has the card in it. A `surface` that isn't the
    /// region's own (a band's fill) stays.
    pub fn nested(&self, surface: Hsla) -> Hsla {
        let shows_card = self.card_moving && (surface == self.canvas || surface == self.sidebar);
        if self.translucent() || shows_card {
            surface.opacity(0.0)
        } else {
            surface
        }
    }

    pub fn is_dark(&self) -> bool {
        self.appearance == Appearance::Dark
    }

    /// A working project's dot at animation `phase` (0..1, one breath per
    /// `shelbi_app::theme::PROJECT_PULSE_PERIOD`): the resting dot's
    /// `icon_green` with its opacity on the shared raised cosine
    /// ([`shelbi_app::theme::project_pulse_alpha`]), fully opaque at the peak
    /// and fully transparent at the trough, so the dot fades into whatever
    /// is behind it (a tab, a menu, the palette) rather than into a gray.
    pub fn project_pulse(&self, phase: f32) -> Hsla {
        self.icon_green.opacity(shelbi_app::theme::project_pulse_alpha(phase))
    }

    /// The color a shared view model names by [`Tone`] (an activity row's
    /// tag, a machines badge): the Figma log color for the TUI hue's
    /// meaning (Activity's `text/ansi_*`).
    pub fn tone(&self, tone: Tone) -> Hsla {
        match tone {
            Tone::White => self.text_loud,
            Tone::Gray | Tone::WorkflowBadge => self.foreground,
            Tone::DarkGray => self.dark_gray,
            Tone::Red | Tone::LightRed => self.red,
            Tone::Green => self.green,
            Tone::Yellow => self.yellow,
            Tone::Blue => self.blue,
            Tone::Magenta => self.magenta,
            Tone::Cyan => self.cyan,
        }
    }

    /// A hue's text color and its chip tint.
    pub fn hue(&self, hue: Hue) -> (Hsla, Hsla) {
        match hue {
            Hue::Neutral => (self.workflow_badge_text, self.workflow_badge),
            Hue::Yellow => (self.yellow, self.yellow_tint),
            Hue::Red => (self.red, self.red_tint),
        }
    }

    /// A notice band's fill (the relaunch bar, a banner along the main
    /// area's foot): `tint`, a tint role of [`Theme::opaque`] (`notice`, a
    /// `*_tint`, the `workflow_badge` [`Hue::Neutral`] takes), laid on the
    /// opaque canvas. Opaque whatever the window's opacity, so the band's
    /// text reads as `pairings` checks it rather than over the desktop.
    pub fn band(&self, tint: Hsla) -> Hsla {
        glass::over(tint, Hsla { a: 1.0, ..self.opaque().canvas })
    }

    /// The color a shared badge decoration paints in, for the meaning the TUI
    /// sidebar's `badge_color` gives it: the Navigation component's status
    /// icons (busy `icon/green`, ready `icon/cyan`, awaiting input
    /// `icon/yellow`, an idle bullet muted), normal text, and the log hues
    /// for the rest.
    pub fn decoration(&self, color: DecorationColor) -> Hsla {
        match color {
            DecorationColor::Green => self.icon_green,
            DecorationColor::DarkGray | DecorationColor::Muted => self.muted,
            DecorationColor::Cyan => self.icon_cyan,
            DecorationColor::Gray | DecorationColor::Default => self.foreground,
            DecorationColor::Yellow => self.icon_yellow,
            DecorationColor::Red => self.red,
            DecorationColor::Blue => self.blue,
        }
    }
}

/// What [`Theme::build`] paints from.
struct Built {
    setting: ClientTheme,
    choice: ThemeChoice,
    /// Roadster's mode, when nothing is `painted`.
    appearance: Appearance,
    painted: Option<omarchy::SystemTheme>,
    system: Option<omarchy::SystemTheme>,
    contrast: u8,
    window: WindowAppearance,
    place: Place,
}

fn is_dark(appearance: WindowAppearance) -> bool {
    matches!(
        appearance,
        WindowAppearance::Dark | WindowAppearance::VibrantDark
    )
}

/// A role's color as gpui's.
pub fn hsla(color: Rgba) -> Hsla {
    let Rgba { rgb, a } = color;
    rgba(u32::from_be_bytes([rgb.r, rgb.g, rgb.b, a])).into()
}

/// What a terminal pane's default background is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TerminalSurface {
    /// The terminals' own (`canvas` at contrast 0, or the Omarchy theme's
    /// terminal background): the contrast setting doesn't move it, so the
    /// canvas around such a pane may be darker.
    #[default]
    Terminal,
    /// The main area's `canvas` at the theme's contrast: the pane reads as
    /// part of the surface it shares with the views beside it (the
    /// Orchestrator pane next to the Issues board), and every terminal in the
    /// main area matches it (a workspace's agent and shell).
    Canvas,
}

/// The terminal element's colors: what a session's default foreground,
/// background, cursor, and sixteen ANSI colors resolve to.
///
/// In the TUI these are the user's own terminal's palette, which a window
/// doesn't have. The defaults come from the palette's roles (the background
/// is `canvas`, the main area the terminal sits in, so a pane is part of the
/// window rather than a hole in it; the foreground `foreground`, bold text
/// in the default color `text_loud` and dim text `muted`, as the terminal
/// frames draw them; the selection is `text_selection`; the matches
/// `search_match` / `search_current`), so they follow the theme. A cell
/// has no alpha, so a translucent role (`text/foreground` at 85%,
/// `text/muted` at 55% in Dark) is composited over the canvas here, once:
/// a change to the shared text tokens reaches the terminal by itself. The
/// ANSI sixteen in the dark theme are `04 Terminal`'s `ansi/regular/*` and
/// `ansi/bold/*` variables (the Sensible palette, [`SENSIBLE`]), not the
/// desktop's `text/ansi_*`; in the light theme a GitHub-light style set,
/// with "white" darkened so it shows on white, takes the Figma terminal
/// colors where Figma has them (red, green and cyan from `other/red` /
/// `other/green` / `other/cyan`; yellow, blue, magenta and bright black
/// from `text/ansi_*`). The user's own colors
/// (`desktop.terminal_colors`) go over either
/// ([`TerminalPalette::with_ansi`]). Indexed colors 16..=255 are the fixed xterm cube and ramp
/// ([`shelbi_term::render::xterm_256`]) and true color passes through. A
/// program's own OSC 4/10/11/12 redefinitions win over these at render time.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TerminalPalette {
    /// The default foreground (`Foreground`): the `foreground` role.
    pub foreground: TermRgb,
    /// Bold text in the default foreground (`BrightForeground`): the
    /// `text_loud` role (`text/bold`, the frames' bold prompt lines).
    pub bold_foreground: TermRgb,
    /// Dim (SGR 2) text in the default foreground (`DimForeground`): the
    /// `muted` role (the frames' tool output and footers).
    pub dim_foreground: TermRgb,
    /// The default background (`Background`): the `canvas` role.
    pub background: TermRgb,
    /// The cursor fill (and the beam / underline / outline color):
    /// `text_loud`.
    pub cursor: TermRgb,
    /// The glyph color under a block cursor: `canvas`.
    pub cursor_text: TermRgb,
    /// The selection highlight behind selected cells: `text_selection`.
    pub selection: TermRgb,
    /// A search match's highlight: `search_match`.
    pub search_match: TermRgb,
    /// The current search match's highlight: `search_current`.
    pub search_current: TermRgb,
    /// ANSI colors 0..=15: black, red, green, yellow, blue, magenta, cyan,
    /// white, then the bright eight.
    pub ansi: [TermRgb; 16],
}

impl TerminalPalette {
    /// The terminal palette for a resolved palette. Every default is opaque:
    /// a translucent role is flattened over the terminal's background.
    pub fn for_palette(palette: &Palette) -> Self {
        let under = palette.canvas.rgb;
        let c = |role: Rgba| {
            let rgb = role.over(under);
            TermRgb::new(rgb.r, rgb.g, rgb.b)
        };
        let ansi = if palette.appearance == Appearance::Dark {
            SENSIBLE.map(TermRgb::hex)
        } else {
            let mut ansi = [
                0x24292f, 0xcf222e, 0x116329, 0x7d4e00, 0x0969da, 0x8250df, 0x1b7c83, 0x6e7781,
                0x57606a, 0xa40e26, 0x1a7f37, 0x9a6700, 0x218bff, 0xa475f9, 0x3192aa, 0x8c959f,
            ]
            .map(TermRgb::hex);
            // The Figma terminal colors, in their ANSI slots.
            for (slot, role) in [
                (1, palette.theme_red),
                (2, palette.theme_green),
                (3, palette.yellow),
                (4, palette.blue),
                (5, palette.magenta),
                (6, palette.theme_cyan),
                (8, palette.dark_gray),
            ] {
                ansi[slot] = c(role);
            }
            ansi
        };
        Self {
            foreground: c(palette.foreground),
            bold_foreground: c(palette.text_loud),
            dim_foreground: c(palette.muted),
            background: c(palette.canvas),
            cursor: c(palette.text_loud),
            cursor_text: c(palette.canvas),
            selection: c(palette.text_selection),
            search_match: c(palette.search_match),
            search_current: c(palette.search_current),
            ansi,
        }
    }

    /// These colors on `resting`'s canvas in place of their own background:
    /// a terminal without the focus. The highlights are laid over it, and a
    /// text color that reads worse there than where it came from moves just
    /// far enough to read as it did, or to [`AA`](palette::AA) where it read
    /// better than that.
    fn on_surface(self, resting: &Palette) -> Self {
        let under = resting.canvas.rgb;
        let rgb = |c: TermRgb| Rgb::new(c.r, c.g, c.b);
        let term = |c: Rgb| TermRgb::new(c.r, c.g, c.b);
        let own = rgb(self.background);
        let text = |c: TermRgb| {
            let was = rgb(c).contrast_ratio(own);
            // A color that is the background (an Omarchy theme's black) has
            // no contrast to keep.
            if was < 1.05 {
                return c;
            }
            let c = Rgba { rgb: rgb(c), a: 0xff };
            term(raise(c, under, was.min(palette::AA)).rgb)
        };
        let over = |role: Rgba| term(role.over(under));
        Self {
            foreground: text(self.foreground),
            bold_foreground: text(self.bold_foreground),
            dim_foreground: text(self.dim_foreground),
            background: term(under),
            cursor: text(self.cursor),
            cursor_text: term(under),
            selection: over(resting.text_selection),
            search_match: over(resting.search_match),
            search_current: over(resting.search_current),
            ansi: self.ansi.map(text),
        }
    }
}

/// The dark theme's ANSI sixteen: `04 Terminal`'s (the Settings ▸ Terminal
/// frame's, `2252:28494`) `ansi/regular/*` (0 to 7) and `ansi/bold/*` (8 to
/// 15), the palette its Reset restores ("Reset to Sensible"). Red, green and
/// cyan match `other/red`, `other/green` and `other/cyan`.
pub const SENSIBLE: [u32; 16] = [
    0x000000, 0xe04f52, 0x5acd25, 0xdbc300, 0x5893d6, 0xd259d7, 0x00a6b2, 0xbababa,
    0x666666, 0xe69589, 0x9bdaa6, 0xe6d77b, 0x5abdff, 0xdc8de6, 0x82e6e5, 0xffffff,
];

/// A terminal [`TermRgb`] as a gpui color.
pub fn rgb_hsla(c: TermRgb) -> Hsla {
    gpui::rgb(u32::from_be_bytes([0, c.r, c.g, c.b])).into()
}

/// The window chrome (title bar, borders) for the desktop's `setting` on a
/// machine whose Omarchy theme is `source`: pinned in Light and Dark mode;
/// the system's in Auto (so a system switch reaches the window and swaps
/// the theme) and while following Omarchy (as before each client had its
/// own theme).
fn chrome_appearance(setting: ClientTheme, source: Option<omarchy::SystemTheme>) -> Option<WindowAppearance> {
    match setting.mode_or_default(source.is_some()) {
        ThemePreference::Dark => Some(WindowAppearance::Dark),
        ThemePreference::Light => Some(WindowAppearance::Light),
        ThemePreference::Auto | ThemePreference::Omarchy => None,
    }
}

/// Read the desktop's theme setting (`desktop.appearance` and its
/// `light_theme` / `dark_theme`, else the legacy `desktop.theme` or shared
/// `theme:`) and
/// the window translucency and install the resolved theme. Call once at
/// startup, before the first window opens. A missing config is a new
/// install's (Roadster dark off Omarchy, translucent); an unreadable one
/// takes the default theme, opaque.
pub fn init(cx: &mut App) {
    let cfg = shelbi_state::load_user_config().unwrap_or_default();
    let (setting, unknown) = ClientTheme::from_config(&cfg, ThemeClient::Desktop);
    for unknown in unknown {
        tracing::warn!(id = %unknown.id, key = unknown.key(), "names no theme Shelbi ships for that mode; showing Roadster");
    }
    let source = omarchy::load_current();
    cx.set_window_appearance(chrome_appearance(setting, source));
    window::init(window::Translucency::from_config(&cfg.desktop), cx);
    let opacity = window::WindowLook::current(cx).effective().alpha();
    let contrast = contrast::from_config(&cfg.desktop);
    install(
        Theme::resolve_in(source, setting, contrast, cx.window_appearance()).with_opacity(opacity),
        cx,
    );
}

/// Switch to `setting` now (the settings view's theme choice): re-resolve
/// against `window`'s appearance, pin or release the window chrome, and
/// repaint.
pub fn apply_setting(setting: ClientTheme, window: &Window, cx: &mut App) {
    let current = *cx.global::<Theme>();
    cx.set_window_appearance(chrome_appearance(setting, current.system));
    install(
        Theme::resolve_in(current.system, setting, current.contrast, window.appearance())
            .with_opacity(current.opacity),
        cx,
    );
}

/// Paint `setting` now without saving it: the Theme gallery's live preview,
/// and putting the kept theme back after one. Re-resolves against the
/// window appearance the current theme was (not the chrome a previewed
/// theme pinned), keeps the contrast and opacity, and pins or releases the
/// window chrome as [`apply_setting`] does. Nothing when it already shows.
pub fn preview_setting(setting: ClientTheme, cx: &mut App) {
    let current = *cx.global::<Theme>();
    if current.setting == setting {
        return;
    }
    cx.set_window_appearance(chrome_appearance(setting, current.system));
    install(
        Theme::resolve_in(current.system, setting, current.contrast, current.window).with_opacity(current.opacity),
        cx,
    );
}

/// Roadster's card in a mode's gallery: the built-in palette in
/// `appearance`, flattened over its canvas (the sidebar's tint over it too,
/// as the window paints it).
pub fn roadster_preview(appearance: Appearance) -> shelbi_app::settings::theme_gallery::Preview {
    let p = Palette::for_appearance(appearance);
    let under = p.canvas.rgb;
    let c = |role: Rgba| role.over(under);
    shelbi_app::settings::theme_gallery::Preview {
        background: under,
        sidebar: c(p.sidebar),
        sidebar_item: c(p.muted),
        title: c(p.text_loud),
        body: c(p.foreground),
        accent: c(p.accent),
        selection: c(p.text_selection),
        hues: [c(p.red), c(p.yellow), c(p.green), c(p.blue), c(p.magenta)],
    }
}

/// The machine's desktop theme changed (an Omarchy theme switch, or Omarchy
/// gone): re-resolve and repaint every window, if the colors moved.
pub fn set_system(source: Option<omarchy::SystemTheme>, cx: &mut App) {
    let current = *cx.global::<Theme>();
    let next = current.with_system(source);
    if next != current {
        install(next, cx);
    }
}

/// Change the contrast setting now (Settings' slider, as it moves): every
/// open window repaints with it.
pub fn set_contrast(contrast: u8, cx: &mut App) {
    let current = *cx.global::<Theme>();
    if current.contrast != contrast {
        install(current.with_contrast(contrast), cx);
    }
}

/// Make `theme` current: our global, and gpui-kit's light/dark mode with its
/// colors set from our roles, so its widgets (markdown, inputs, text areas)
/// read as the same family. Repaints every window.
pub(crate) fn install(theme: Theme, cx: &mut App) {
    let mode = if theme.is_dark() {
        gpui_kit::component::ThemeMode::Dark
    } else {
        gpui_kit::component::ThemeMode::Light
    };
    tracing::info!(
        setting = ?theme.setting,
        theme = theme.choice.id(),
        appearance = ?theme.appearance,
        contrast = theme.contrast,
        omarchy = theme.follows_omarchy(),
        "theme resolved"
    );
    cx.set_global(theme);
    // Every open session, on this machine or another, answers its program's
    // color queries with these. Not from a test: the tests share a process.
    if !cfg!(test) {
        shelbi_client::colors::report(session_colors(&theme));
    }
    gpui_kit::component::Theme::change(mode, None, cx);
    gpui_kit::component::Theme::update(cx, |kit| kit_colors(&mut kit.colors, &theme));
    cx.refresh_windows();
}

/// The default foreground and background a terminal pane draws with, as its
/// program is told them.
fn session_colors(theme: &Theme) -> shelbi_proto::ClientColors {
    let rgb = |c: TermRgb| shelbi_proto::Rgb { r: c.r, g: c.g, b: c.b };
    shelbi_proto::ClientColors {
        foreground: rgb(theme.terminal.foreground),
        background: rgb(theme.terminal.background),
    }
}

/// gpui-kit's widget colors from our roles.
fn kit_colors(c: &mut gpui_kit::component::ThemeColor, t: &Theme) {
    // A widget's own background sits on our surfaces.
    c.background = t.nested(t.canvas);
    c.foreground = t.foreground;
    c.border = t.divider_strong;
    c.input = t.input_border;
    c.ring = t.focus_ring;
    // The Textbox component draws its cursor in `focus/default/ring` (the
    // palette's own caret is the same family, `text/cyan`).
    c.caret = t.focus_ring;
    c.selection = t.text_selection;
    c.muted = t.background;
    c.muted_foreground = t.muted;
    c.accent = t.background;
    c.accent_foreground = t.text_loud;
    c.popover = t.raised;
    c.popover_foreground = t.foreground;
    c.overlay = t.scrim;
    c.primary = t.success_fill;
    c.primary_hover = t.success_fill_hover;
    c.primary_active = t.success_fill_active;
    c.primary_foreground = t.success_label;
    c.secondary = t.background;
    c.secondary_hover = t.background_hover;
    c.secondary_active = t.background_active;
    c.secondary_foreground = t.text_loud;
    c.link = t.link;
    c.link_hover = t.link_hover;
    c.link_active = t.link_hover;
    c.list_hover = t.background;
    c.list_active = t.row_selected;
    c.scrollbar_thumb = t.muted;
    c.scrollbar_thumb_hover = t.icon;
    c.danger = t.danger_fill;
    c.danger_foreground = t.error;
    c.success = t.success;
    c.warning = t.warning;
    c.info = t.info;
}

/// Keep the theme in step with `window`'s appearance: re-resolve now (the
/// window's appearance is authoritative once it exists) and again whenever
/// the system switches between light and dark. Hold the returned
/// subscription for the window's lifetime.
pub fn follow_system<V: 'static>(window: &mut Window, cx: &mut Context<V>) -> Subscription {
    sync(window, cx);
    cx.observe_window_appearance(window, |_, window, cx| sync(window, cx))
}

fn sync(window: &Window, cx: &mut App) {
    let current = *cx.global::<Theme>();
    let next = Theme::resolve_in(current.system, current.setting, current.contrast, window.appearance())
        .with_opacity(current.opacity);
    if next != current {
        install(next, cx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Tokyo Night, as Omarchy ships it.
    fn tokyo_night() -> omarchy::SystemTheme {
        let text = "mode = \"dark\"\naccent = \"#7aa2f7\"\nselection = \"#292e42\"\nmuted = \"#414868\"\n\
                    background = \"#1a1b26\"\nforeground = \"#a9b1d6\"\nbright_foreground = \"#c0caf5\"\n";
        omarchy::SystemTheme::from_colors(&shelbi_app::theme::ThemeColors::parse(text).unwrap())
    }

    /// The same colors painted (the setting each came from aside).
    fn same_paint(a: &Theme, b: &Theme) -> bool {
        **a == **b && a.terminal == b.terminal && a.opacity() == b.opacity() && a.contrast() == b.contrast()
    }

    /// The legacy `desktop.theme: id` with `appearance`, as read.
    fn named(id: &str, appearance: ThemePreference) -> ClientTheme {
        ClientTheme::read(&shelbi_app::theme::ThemeSetting {
            theme: Some(id.into()),
            appearance: Some(appearance),
            ..Default::default()
        })
        .0
    }

    #[test]
    fn the_default_paints_from_the_omarchy_theme_and_roadster_does_not() {
        let omarchy = tokyo_night();
        for setting in [ClientTheme::default(), named("omarchy", ThemePreference::Light)] {
            for system in [WindowAppearance::Dark, WindowAppearance::Light] {
                let t = Theme::resolve_in(Some(omarchy), setting, 0, system);
                assert!(t.follows_omarchy() && t.is_dark(), "Omarchy's mode wins over the window's");
                assert_eq!(t.canvas, hsla(Rgba::hex(0x1a1b26)));
                assert_eq!(t.terminal, omarchy.terminal);
            }
        }
        let pinned = Theme::resolve_in(Some(omarchy), ClientTheme::roadster(ThemePreference::Light), 0, WindowAppearance::Dark);
        assert!(!pinned.follows_omarchy());
        assert_eq!(pinned.canvas, hsla(Palette::light().canvas));
        // Off Omarchy, the default (and `omarchy` itself) is Roadster, auto.
        let roadster = Theme::resolve(ThemePreference::Auto, WindowAppearance::Dark);
        for setting in [ClientTheme::default(), named("omarchy", ThemePreference::Auto)] {
            let off = Theme::resolve_in(None, setting, 0, WindowAppearance::Dark);
            assert!(same_paint(&off, &roadster) && off.choice == ThemeChoice::Roadster);
        }
    }

    /// A session launched with no window showing it answers with what this
    /// app will draw it in, so opening its pane doesn't repaint its agent.
    #[test]
    fn a_session_starts_in_the_colors_its_pane_draws() {
        use shelbi_app::theme::{session, Appearance};
        for (preference, appearance) in [(ThemePreference::Dark, Appearance::Dark), (ThemePreference::Light, Appearance::Light)] {
            for contrast in [0, 50, 100] {
                let t = Theme::resolve(preference, WindowAppearance::Dark).with_contrast(contrast).with_opacity(0.8);
                assert_eq!(session_colors(&t), session::roadster(appearance), "{appearance:?} at contrast {contrast}");
            }
        }
        for palette in shelbi_app::theme::catalog::PALETTES {
            let t = Theme::resolve_in(None, named(palette.id, ThemePreference::Auto), 50, WindowAppearance::Dark);
            assert_eq!(session_colors(&t), session::painted(shelbi_app::theme::Paint::Palette(palette)), "{}", palette.id);
        }
    }

    #[test]
    fn a_catalog_palette_paints_in_its_own_mode_with_its_terminal_colors() {
        let latte = shelbi_app::theme::catalog::palette("catppuccin-latte").unwrap();
        let want = omarchy::SystemTheme::from_colors(&latte.colors());
        for source in [None, Some(tokyo_night())] {
            let t = Theme::resolve_in(source, named("catppuccin-latte", ThemePreference::Dark), 30, WindowAppearance::Dark);
            assert_eq!(t.choice, ThemeChoice::Palette(latte));
            assert!(!t.is_dark() && !t.follows_omarchy(), "its own mode, whatever the window or Omarchy");
            assert_eq!(t.terminal, want.terminal);
            assert_eq!(*t, want.palette.with_contrast(30).map(hsla));
            // Contrast and opacity keep the palette.
            let glass = t.with_opacity(0.8).with_contrast(0);
            assert_eq!(glass.choice, t.choice);
            assert_eq!(*glass.opaque(), want.palette.map(hsla));
        }
        // An id Shelbi doesn't ship is the default.
        let unknown = Theme::resolve_in(None, ClientTheme::read(&shelbi_app::theme::ThemeSetting {
            theme: Some("ristretto".into()),
            appearance: Some(ThemePreference::Light),
            ..Default::default()
        }).0, 0, WindowAppearance::Dark);
        assert!(same_paint(&unknown, &Theme::resolve(ThemePreference::Light, WindowAppearance::Dark)));
    }

    #[test]
    fn the_omarchy_theme_survives_contrast_opacity_and_a_switch() {
        let omarchy = tokyo_night();
        let t = Theme::resolve_in(Some(omarchy), ClientTheme::default(), 0, WindowAppearance::Light)
            .with_opacity(0.8)
            .with_contrast(40);
        assert!(t.follows_omarchy());
        assert_eq!(t.opaque().terminal_canvas(), hsla(Rgba::hex(0x1a1b26)));
        assert_eq!((t.contrast(), t.opacity()), (40, 0.8));
        // Omarchy gone: back to the built-in palette for the window's own
        // appearance (Light here, though Tokyo Night was dark), settings
        // kept.
        let off = t.with_system(None);
        assert!(!off.follows_omarchy() && !off.is_dark());
        assert_eq!((off.contrast(), off.opacity()), (40, 0.8));
        assert!(same_paint(
            &off,
            &Theme::resolve(ThemePreference::Auto, WindowAppearance::Light).with_contrast(40).with_opacity(0.8)
        ));
    }

    fn rgba8(c: Hsla) -> (u8, u8, u8, u8) {
        let c = c.to_rgb();
        let q = |v: f32| (v * 255.0).round() as u8;
        (q(c.r), q(c.g), q(c.b), q(c.a))
    }

    #[test]
    fn every_role_maps_to_its_exact_color() {
        for (palette, system) in [
            (Palette::dark(), WindowAppearance::Dark),
            (Palette::light(), WindowAppearance::Light),
        ] {
            let theme = Theme::resolve(ThemePreference::Auto, system);
            assert_eq!(theme.appearance, palette.appearance);
            for ((name, want), (_, got)) in palette.roles().into_iter().zip(theme.roles()) {
                assert_eq!(
                    rgba8(got),
                    (want.rgb.r, want.rgb.g, want.rgb.b, want.a),
                    "{name}"
                );
            }
        }
    }

    #[test]
    fn the_opaque_theme_keeps_the_contrast_setting() {
        // The task pane paints from `opaque()` in a translucent window: it
        // drops the glass but follows Contrast like the rest of the UI.
        for system in [WindowAppearance::Dark, WindowAppearance::Light] {
            let raised = Theme::resolve_with(ThemePreference::Auto, 60, system);
            let glass = raised.with_opacity(0.85).opaque();
            assert_eq!(glass.contrast(), 60);
            for ((name, want), (_, got)) in raised.roles().into_iter().zip(glass.roles()) {
                assert_eq!(rgba8(got), rgba8(want), "{name}");
            }
            let standard = Theme::resolve(ThemePreference::Auto, system);
            assert_ne!(rgba8(glass.text_loud), rgba8(standard.text_loud), "the contrast moved the text");
        }
    }

    #[test]
    fn the_window_opacity_reaches_the_surfaces_and_their_fills_only() {
        for system in [WindowAppearance::Dark, WindowAppearance::Light] {
            let opaque = Theme::resolve(ThemePreference::Auto, system);
            assert!(!opaque.translucent());
            assert_eq!((opaque.canvas.a, opaque.sidebar.a, opaque.well.a), (1.0, 1.0, 1.0), "surfaces are opaque");
            assert_eq!(opaque.nested(opaque.canvas), opaque.canvas, "an opaque layer still hides what is under it");
            let glass = opaque.with_opacity(0.85);
            assert!(glass.translucent());
            for (name, role) in [("canvas", glass.canvas), ("sidebar", glass.sidebar)] {
                assert_eq!(role.a, 0.85, "{name}");
            }
            assert_eq!(glass.well.a, 0.0, "the well is the glass inside its divider");
            assert_eq!(glass.nested(glass.canvas).a, 0.0, "no second coat");
            for ((name, want), (_, got)) in opaque.roles().into_iter().zip(glass.roles()) {
                if glass::on_glass(name) == glass::OnGlass::Kept {
                    assert_eq!(got, want, "{name} keeps its color");
                } else {
                    assert!(got.a < 1.0, "{name} lets the glass through");
                }
            }
            // Same hue: only the alpha moved.
            assert_eq!(rgba8(Hsla { a: 1.0, ..glass.canvas }), rgba8(opaque.canvas));
            assert_eq!(glass.terminal, opaque.terminal, "the terminal palette stays opaque");
            assert_eq!(glass.opaque(), opaque, "an overlay paints the opaque theme");
            assert_eq!(opaque.with_opacity(3.0), opaque, "clamped");
        }
    }

    #[test]
    fn contrast_leaves_the_terminals_colors_alone() {
        for system in [WindowAppearance::Dark, WindowAppearance::Light] {
            let standard = Theme::resolve(ThemePreference::Auto, system);
            for contrast in [1, 25, 50, 75, 100, 255] {
                let t = Theme::resolve_with(ThemePreference::Auto, contrast, system);
                assert_eq!(t.terminal, standard.terminal, "{system:?} at {contrast}%");
                assert_eq!(t.terminal_canvas(), standard.canvas, "the panes' surface");
                if contrast >= 25 && system == WindowAppearance::Dark {
                    assert_ne!(t.canvas, standard.canvas, "the UI's canvas did move");
                }
                if contrast >= 25 {
                    assert_ne!(t.foreground, standard.foreground, "{system:?}: the UI's text did move");
                }
                let glass = t.with_opacity(0.8);
                assert_eq!(glass.terminal, standard.terminal, "translucency doesn't move them either");
                assert_eq!(glass.terminal_canvas().a, 0.8, "the panes' surface is the window's glass");
            }
        }
    }

    #[test]
    fn a_canvas_pane_is_the_canvas_at_every_contrast_and_opacity() {
        let omarchy = tokyo_night();
        for source in [None, Some(omarchy)] {
            let settings = [
                ClientTheme::default(),
                ClientTheme::roadster(ThemePreference::Auto),
                ClientTheme::roadster(ThemePreference::Dark),
                ClientTheme::roadster(ThemePreference::Light),
                named("nord", ThemePreference::Auto),
            ];
            for pref in settings {
                for system in [WindowAppearance::Dark, WindowAppearance::Light] {
                    for contrast in [0, 25, 50, 100] {
                        let t = Theme::resolve_in(source, pref, contrast, system);
                        let at = format!("{source:?} {pref:?} {system:?} at {contrast}%");
                        let canvas = t.terminal_palette(TerminalSurface::Canvas);
                        assert_eq!(rgb_hsla(canvas.background), t.canvas, "{at}: the board's canvas");
                        assert_eq!(t.terminal_surface(TerminalSurface::Canvas), t.canvas, "{at}");
                        assert_eq!(
                            TerminalPalette { background: t.terminal.background, ..canvas },
                            t.terminal,
                            "{at}: only the default background moves"
                        );
                        assert_eq!(t.terminal_palette(TerminalSurface::Terminal), t.terminal, "{at}");
                        assert_eq!(t.terminal_surface(TerminalSurface::Terminal), t.terminal_canvas(), "{at}");
                        let glass = t.with_opacity(0.8);
                        assert_eq!(glass.terminal_surface(TerminalSurface::Canvas), glass.canvas, "{at}");
                        assert_eq!(glass.terminal_palette(TerminalSurface::Canvas), canvas, "{at}: stays opaque");
                    }
                }
            }
        }
    }

    #[test]
    fn contrast_composes_with_the_window_opacity() {
        for system in [WindowAppearance::Dark, WindowAppearance::Light] {
            let standard = Theme::resolve(ThemePreference::Auto, system).with_opacity(0.9);
            let more = standard.with_contrast(60);
            assert_eq!((more.contrast(), more.opacity()), (60, 0.9), "each keeps the other");
            assert_eq!(more.canvas.a, 0.9, "still translucent");
            assert_eq!(more.well.a, 0.0);
            let opaque_more = Theme::resolve_with(ThemePreference::Auto, 60, system);
            assert_eq!(Hsla { a: 1.0, ..more.canvas }, opaque_more.canvas, "the adjusted color, at the opacity");
            assert_eq!(more.opaque(), opaque_more, "an overlay paints the adjusted, opaque theme");
            assert_eq!(more.with_contrast(0), standard, "back to the palette exactly");
            let lum = |c: Hsla| c.l;
            if system == WindowAppearance::Dark {
                assert!(lum(more.canvas) < lum(standard.canvas) && lum(more.sidebar) < lum(standard.sidebar));
            } else {
                // No nearer to its white canvas: the two stay told apart.
                assert_eq!(more.sidebar, standard.sidebar);
            }
        }
    }

    #[test]
    fn body_text_holds_3_to_1_at_the_opacity_floor_over_mid_gray() {
        use shelbi_app::theme::Rgb;
        let floor = *window::OPACITY_RANGE.start() as f32 / 100.0;
        let gray = Rgb::new(128, 128, 128);
        let palettes = [Palette::dark(), Palette::light()];
        for palette in palettes.into_iter().chain(palettes.map(|p| p.with_contrast(100))) {
            let surface = gray.lerp(palette.canvas.rgb, floor);
            let text = palette.foreground.over(surface);
            let ratio = text.contrast_ratio(surface);
            assert!(ratio >= 3.0, "{:?}: {ratio:.2}", palette.appearance);
        }
    }

    #[test]
    fn the_desktop_no_longer_paints_the_tui_tokens() {
        // The TUI's dark main area was #1c1c1c and its sidebar pure black;
        // the desktop's are Figma's blue-slate canvas and its lighter tint.
        let t = Theme::resolve(ThemePreference::Dark, WindowAppearance::Light);
        assert!(t.is_dark());
        assert_eq!(rgba8(t.sidebar), (0x33, 0x39, 0x48, 0xff));
        assert_eq!(rgba8(t.canvas), (0x1e, 0x23, 0x30, 0xff));
        let tui = shelbi_app::theme::Theme::dark();
        assert_eq!(tui.canvas.rgb, shelbi_app::theme::Rgb::hex(0x1c1c1c), "TUI unchanged");
    }

    #[test]
    fn terminal_palette_follows_the_theme() {
        for system in [WindowAppearance::Dark, WindowAppearance::Light] {
            let t = Theme::resolve(ThemePreference::Auto, system);
            assert_eq!(rgb_hsla(t.terminal.background), t.canvas, "the main surface");
            assert_eq!(rgb_hsla(t.terminal.cursor), t.text_loud);
            assert_eq!(rgb_hsla(t.terminal.cursor_text), t.canvas);
        }
        let dark = Theme::resolve(ThemePreference::Dark, WindowAppearance::Dark).terminal;
        assert_eq!(dark.background, TermRgb::hex(0x1e2330), "theme.canvas");
        // `text/foreground` (#f2f3f7 at 85%) composited over the canvas.
        assert_eq!(dark.foreground, TermRgb::hex(0xd2d4d9));
        assert_eq!(dark.ansi[1], TermRgb::hex(0xe04f52), "theme.red");
        assert_eq!(dark.ansi, SENSIBLE.map(TermRgb::hex), "the Terminal frame's ansi/*");
        assert_eq!(dark.ansi[9], TermRgb::hex(0xe69589), "ansi/bold/red");
        // Bold and dim default text: the frames' bold prompts (`text/bold`,
        // opaque) and dim tool output (`text/muted`, #f2f3f7 at 55% over the
        // canvas).
        assert_eq!(dark.bold_foreground, TermRgb::hex(0xf2f3f7));
        assert_eq!(dark.dim_foreground, TermRgb::hex(0x92959d));
        assert_eq!(dark.ansi[2], TermRgb::hex(0x5acd25), "theme.green");
        assert_eq!(dark.ansi[6], TermRgb::hex(0x00a6b2), "theme.cyan");
        assert_eq!(dark.ansi[4], TermRgb::hex(0x5893d6), "ansi/regular/blue");
        let light = Theme::resolve(ThemePreference::Light, WindowAppearance::Light).terminal;
        assert_eq!(light.ansi[1], TermRgb::hex(0xc23b3e), "theme.red");
        assert_eq!(light.ansi[2], TermRgb::hex(0x367b16), "theme.green");
        assert_eq!(light.ansi[6], TermRgb::hex(0x007a83), "theme.cyan");
        assert_eq!(light.bold_foreground, TermRgb::hex(0x020303), "text/bold");
        // `text/muted` (#444c65 at 50%) over white.
        assert_eq!(light.dim_foreground, TermRgb::hex(0xa1a5b2));
        assert_ne!(
            light.ansi[7], light.background,
            "ANSI white must show on the light surface"
        );
    }

    #[test]
    fn terminal_text_stays_legible_on_both_surfaces() {
        // The default foreground (plain and bold), dim text and the ANSI
        // foreground hues a CLI (Claude Code included) prints in, on the
        // canvas. 3:1 for the hues and dim text (a terminal palette, not UI
        // text), AA for the default foreground.
        for system in [WindowAppearance::Dark, WindowAppearance::Light] {
            let t = Theme::resolve(ThemePreference::Auto, system).terminal;
            let rgb = |c: TermRgb| shelbi_app::theme::Rgb::new(c.r, c.g, c.b);
            let bg = rgb(t.background);
            assert!(rgb(t.foreground).contrast_ratio(bg) >= 4.5, "{system:?} fg");
            assert!(rgb(t.bold_foreground).contrast_ratio(bg) >= 4.5, "{system:?} bold fg");
            // Dim text is de-emphasis by design (`text/muted`): held to the
            // hues' 3:1, except Light's, where Figma's `#444c65` at 50% is
            // 2.46 on white (`docs/theme.md`, "Exceptions"). The floor keeps
            // it from sliding further unnoticed.
            let dim = rgb(t.dim_foreground).contrast_ratio(bg);
            let floor = if system == WindowAppearance::Light { 2.4 } else { 3.0 };
            assert!(dim >= floor, "{system:?} dim fg: {dim:.2}");
            for (i, c) in t.ansi.iter().enumerate() {
                // Skip black (0) and its bright (8) in dark, white (7, 15) in
                // light: the slot that matches the background by design.
                let skip = if system == WindowAppearance::Dark { [0, 8] } else { [7, 15] };
                if skip.contains(&i) {
                    continue;
                }
                let ratio = rgb(*c).contrast_ratio(bg);
                assert!(ratio >= 3.0, "{system:?} ansi {i}: {ratio:.2}");
            }
        }
    }

    #[test]
    fn shared_meanings_map_onto_figma_colors() {
        let t = Theme::resolve(ThemePreference::Light, WindowAppearance::Light);
        assert_eq!(t.decoration(DecorationColor::Green), t.icon_green, "working");
        assert_eq!(t.decoration(DecorationColor::Cyan), t.icon_cyan, "ready");
        assert_eq!(t.decoration(DecorationColor::Yellow), t.icon_yellow, "awaiting input");
        assert_eq!(t.decoration(DecorationColor::Muted), t.muted, "idle");
        assert_eq!(t.tone(Tone::Magenta), t.magenta, "[review]");
        assert_eq!(t.tone(Tone::Green), t.green, "[done]");
        assert_eq!(t.tone(Tone::Yellow), t.yellow, "[in progress]");
        assert_eq!(t.tone(Tone::Blue), t.blue, "[ready]");
    }

    #[test]
    fn auto_follows_the_window_and_overrides_win() {
        use ThemePreference::*;
        use WindowAppearance as W;
        for (pref, system, dark) in [
            (Auto, W::Dark, true),
            (Auto, W::VibrantDark, true),
            (Auto, W::Light, false),
            (Auto, W::VibrantLight, false),
            (Dark, W::Light, true),
            (Dark, W::Dark, true),
            (Light, W::Dark, false),
            (Light, W::Light, false),
        ] {
            let theme = Theme::resolve(pref, system);
            assert_eq!(theme.is_dark(), dark, "{pref:?} under {system:?}");
            assert_eq!(theme.setting, ClientTheme::roadster(pref));
        }
        let chrome = |pref| chrome_appearance(ClientTheme::roadster(pref), None);
        assert_eq!(chrome(Auto), None, "auto leaves the chrome to the system");
        assert_eq!(chrome(Dark), Some(W::Dark));
        assert_eq!(chrome(Light), Some(W::Light));
        assert_eq!(chrome_appearance(ClientTheme::default(), Some(tokyo_night())), None, "following Omarchy");
        assert_eq!(chrome_appearance(named("catppuccin-latte", Dark), None), Some(W::Light), "a palette's own mode");
        // Auto leaves it to the system whatever each mode's theme, so a
        // system switch reaches the window and swaps the theme.
        let auto = ClientTheme::roadster(Auto).with_slot(Appearance::Dark, ThemeChoice::parse("nord").unwrap());
        assert_eq!(chrome_appearance(auto, None), None);
        assert_eq!(chrome_appearance(named("omarchy", Light), None), None, "the Omarchy mode off Omarchy is Auto");
    }
}
