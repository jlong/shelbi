//! The TUI's colors: the shared tokens ([`shelbi_app::theme`]) as ratatui
//! colors.
//!
//! The theme is chosen at startup from the TUI's own keys in
//! `~/.shelbi/config.yaml` (`tui.appearance`, `tui.light_theme`,
//! `tui.dark_theme`, [`install_from_config`]) and changes live when Settings ▸ General saves a
//! new one ([`install`] again); every surface reads it through [`palette`]
//! (`palette().gray`, `palette().selection`, ...) as it draws, never a color
//! literal or a color kept from an earlier frame, so the next frame paints
//! everything in the new theme. The `auto` mode follows the terminal the TUI
//! runs in: light when its background is light ([`set_host`]), and dark when
//! it won't say.
//!
//! The sessions the TUI shows are told the colors it draws them in, at
//! startup and at every change ([`session_colors`]), so an agent with an
//! automatic theme of its own follows along.
//!
//! The setting is resolved by the shared resolver
//! ([`shelbi_app::theme::resolve`]), as the desktop's is, into one of:
//!
//! - **Roadster**, Shelbi's own. A token with a terminal palette slot
//!   ([`Swatch::term`]) converts to that slot (`Color::DarkGray`,
//!   `Color::Indexed(236)`), so Roadster Dark paints exactly what the TUI
//!   always has and follows the user's terminal colors. Roadster Light is
//!   exact RGB. Either way the ground is the terminal's own.
//! - **A palette** (a catalog theme, or Omarchy's active one under Follow
//!   Omarchy): every token is the exact RGB the shared engine resolves,
//!   ignoring the terminal's palette. On a terminal that doesn't advertise
//!   truecolor the tokens are quantized to xterm-256 and the shared contrast
//!   pass runs again on what that left ([`quantize`]). The theme's
//!   background paints the whole frame ([`paint_frame`]), and session panes
//!   take its 16 colors, background, cursor and selection
//!   ([`FramePaint::terminal`]).
//!
//! Each look is built once per process and kept ([`Installed`]), so a
//! preview stepping through the list costs nothing after its first pass.
//! [`OmarchyFollow`] polls Omarchy's active theme from the shell's loop and
//! installs it again when Omarchy switches.

use std::cell::Cell;
use std::sync::{LazyLock, Mutex, RwLock};
use std::time::{Duration, Instant};

use ratatui::style::Color;
use shelbi_app::theme::{
    omarchy, resolve, session, Ansi, Appearance, ClientTheme, Contrast, Environment, Pairing, Paint, Rgb, Rgba, Swatch,
    TermColor, TerminalColors, Theme, ThemeClient, ThemePreference,
};
use shelbi_proto::ClientColors;

/// The theme as ratatui colors, one field per shared token.
pub type Palette = Theme<Color>;

/// One token as a ratatui color: its terminal palette slot when it has one,
/// else its exact RGB.
pub fn to_color(swatch: Swatch) -> Color {
    match swatch.term {
        Some(TermColor::Ansi(ansi)) => ansi_color(ansi),
        Some(TermColor::Indexed(index)) => Color::Indexed(index),
        None => Color::Rgb(swatch.rgb.r, swatch.rgb.g, swatch.rgb.b),
    }
}

fn ansi_color(ansi: Ansi) -> Color {
    match ansi {
        Ansi::Black => Color::Black,
        Ansi::Red => Color::Red,
        Ansi::Green => Color::Green,
        Ansi::Yellow => Color::Yellow,
        Ansi::Blue => Color::Blue,
        Ansi::Magenta => Color::Magenta,
        Ansi::Cyan => Color::Cyan,
        Ansi::Gray => Color::Gray,
        Ansi::DarkGray => Color::DarkGray,
        Ansi::LightRed => Color::LightRed,
        Ansi::LightGreen => Color::LightGreen,
        Ansi::LightYellow => Color::LightYellow,
        Ansi::LightBlue => Color::LightBlue,
        Ansi::LightMagenta => Color::LightMagenta,
        Ansi::LightCyan => Color::LightCyan,
        Ansi::White => Color::White,
    }
}

/// A 24-bit image pixel as the terminal can show it: the exact color on a
/// truecolor terminal, else its nearest xterm-256 index.
pub(crate) fn pixel(r: u8, g: u8, b: u8, truecolor: bool) -> Color {
    if truecolor {
        Color::Rgb(r, g, b)
    } else {
        Color::Indexed(rgb_to_xterm256(r, g, b))
    }
}

/// A theme color as the terminal can show it: an RGB one becomes its nearest
/// xterm-256 index when the terminal doesn't advertise truecolor.
pub(crate) fn fit_color(color: Color, truecolor: bool) -> Color {
    match color {
        Color::Rgb(r, g, b) if !truecolor => Color::Indexed(rgb_to_xterm256(r, g, b)),
        other => other,
    }
}

/// A pairing QR code's style: [`shelbi_app::theme::QR_INK`] on
/// [`shelbi_app::theme::QR_PAPER`], the same in every theme so a camera can
/// read it (xterm-256's exact black and white on a terminal without
/// truecolor).
pub(crate) fn qr_style() -> ratatui::style::Style {
    let exact = |rgb: Rgb| fit_color(Color::Rgb(rgb.r, rgb.g, rgb.b), truecolor());
    ratatui::style::Style::default()
        .fg(exact(shelbi_app::theme::QR_INK))
        .bg(exact(shelbi_app::theme::QR_PAPER))
}

/// The diff view's line tints: a changed line's background, and the stronger
/// one on the words that changed within it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct DiffTints {
    pub add_bg: Color,
    pub del_bg: Color,
    pub add_word: Color,
    pub del_word: Color,
}

/// The tints for the theme in effect. Each is picked for both color depths:
/// quantizing the truecolor ones lands the dark pair on one gray, so a 256-color
/// terminal couldn't tell an addition from a deletion.
pub(crate) fn diff_tints(truecolor: bool) -> DiffTints {
    let tint = |(r, g, b): (u8, u8, u8), indexed: u8| {
        if truecolor {
            Color::Rgb(r, g, b)
        } else {
            Color::Indexed(indexed)
        }
    };
    let look = installed();
    if look.frame.is_some() {
        // A palette: its green and red laid over its canvas, at two
        // strengths. Quantized on a 256-color terminal, a weak tint can land
        // on the canvas's own gray; the stronger mix keeps the two apart.
        let t = &look.tokens;
        let (canvas, green, red) = (t.canvas.rgb, t.ansi_green.rgb, t.ansi_red.rgb);
        let mix = |hue: Rgb, amount: f32| {
            let c = canvas.lerp(hue, amount);
            fit_color(Color::Rgb(c.r, c.g, c.b), truecolor)
        };
        let (line, word) = if truecolor { (0.16, 0.32) } else { (0.24, 0.42) };
        return DiffTints {
            add_bg: mix(green, line),
            del_bg: mix(red, line),
            add_word: mix(green, word),
            del_word: mix(red, word),
        };
    }
    if look.tokens.appearance == Appearance::Light {
        DiffTints {
            add_bg: tint((218, 245, 224), 194),
            del_bg: tint((252, 226, 226), 224),
            add_word: tint((168, 232, 184), 157),
            del_word: tint((248, 188, 188), 217),
        }
    } else {
        DiffTints {
            add_bg: tint((22, 52, 34), 22),
            del_bg: tint((66, 28, 34), 52),
            add_word: tint((38, 98, 60), 28),
            del_word: tint((122, 46, 54), 88),
        }
    }
}

/// Quantize a 24-bit color to the closest xterm-256 palette index, using the
/// standard 6×6×6 color cube plus the 24-step grayscale ramp and keeping
/// whichever is nearer.
pub(crate) fn rgb_to_xterm256(r: u8, g: u8, b: u8) -> u8 {
    // 6x6x6 cube: component levels are 0,95,135,175,215,255.
    fn level(v: u8) -> (u8, u8) {
        const STEPS: [u8; 6] = [0, 95, 135, 175, 215, 255];
        let mut best = 0usize;
        let mut best_d = u16::MAX;
        for (i, &s) in STEPS.iter().enumerate() {
            let d = (s as i16 - v as i16).unsigned_abs();
            if d < best_d {
                best_d = d;
                best = i;
            }
        }
        (best as u8, STEPS[best])
    }
    let (ri, rv) = level(r);
    let (gi, gv) = level(g);
    let (bi, bv) = level(b);
    let cube_idx = 16 + 36 * ri + 6 * gi + bi;
    let cube_dist = dist2(r, g, b, rv, gv, bv);

    // Grayscale ramp: indices 232..=255 are gray levels 8,18,...,238.
    let gray = ((r as u16 + g as u16 + b as u16) / 3) as u8;
    let gi = if gray < 8 {
        0
    } else {
        (((gray as i16 - 8) + 5) / 10).clamp(0, 23) as u8
    };
    let gv = 8 + gi * 10;
    let gray_idx = 232 + gi;
    let gray_dist = dist2(r, g, b, gv, gv, gv);

    if gray_dist < cube_dist {
        gray_idx
    } else {
        cube_idx
    }
}

fn dist2(r: u8, g: u8, b: u8, r2: u8, g2: u8, b2: u8) -> u32 {
    let d = |a: u8, b: u8| {
        let x = a as i32 - b as i32;
        (x * x) as u32
    };
    d(r, r2) + d(g, g2) + d(b, b2)
}

/// Roadster's two looks, built once: they're what most TUIs paint, and what
/// a test's [`with_appearance`] forces.
static ROADSTER_DARK: LazyLock<&'static Installed> = LazyLock::new(|| Installed::leak(Paint::Roadster(Appearance::Dark), true));
static ROADSTER_LIGHT: LazyLock<&'static Installed> =
    LazyLock::new(|| Installed::leak(Paint::Roadster(Appearance::Light), true));

/// Every look built so far, by what it paints and at which depth. A look is
/// built once and lives for the process, so [`palette`] can hand out a
/// `'static` borrow; there are at most a few dozen (the catalog at two
/// depths, plus each Omarchy palette seen).
static BUILT: Mutex<Vec<&'static Installed>> = Mutex::new(Vec::new());

/// The look in effect process-wide; `None` (tests, or before startup) is
/// Roadster Dark.
static INSTALLED: RwLock<Option<&'static Installed>> = RwLock::new(None);

/// The TUI's theme setting as last installed (Settings shows it, and Follow
/// Omarchy re-resolves it when Omarchy switches).
static SETTING: Mutex<Option<ClientTheme>> = Mutex::new(None);

/// The terminal the TUI runs in, as far as it has been asked for its colors.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Host {
    /// Not asked yet: the first frame doesn't wait for a reply.
    Unasked,
    /// Its default foreground and background, `None` when it didn't say.
    Asked(Option<ClientColors>),
}

#[cfg_attr(test, allow(dead_code))]
static HOST: Mutex<Host> = Mutex::new(Host::Unasked);

/// Whether the terminal advertises truecolor (`COLORTERM`), read once. A
/// palette theme is quantized to xterm-256 when it doesn't.
#[cfg_attr(test, allow(dead_code))]
static TRUECOLOR: LazyLock<bool> =
    LazyLock::new(|| crate::shell::caps::truecolor_from_env(std::env::var("COLORTERM").ok().as_deref()));

thread_local! {
    /// A per-thread override, so a test can render one surface in light
    /// without touching the process-wide choice other tests read.
    static OVERRIDE: Cell<Option<Appearance>> = const { Cell::new(None) };
    /// What [`install`] chose, in a test: per thread, so one test's theme
    /// change doesn't repaint another's.
    #[cfg(test)]
    static TEST_INSTALLED: Cell<Option<&'static Installed>> = const { Cell::new(None) };
    #[cfg(test)]
    static TEST_SETTING: Cell<Option<ClientTheme>> = const { Cell::new(None) };
    #[cfg(test)]
    static TEST_HOST: Cell<Host> = const { Cell::new(Host::Unasked) };
    /// The color depth a test paints at (truecolor unless it says).
    #[cfg(test)]
    static TEST_TRUECOLOR: Cell<bool> = const { Cell::new(true) };
}

/// What the TUI paints with: one resolved theme at one color depth.
#[derive(Debug, Clone, PartialEq)]
pub struct Installed {
    /// What was resolved: Roadster in an appearance, Omarchy's palette, or a
    /// catalog palette.
    paint: Paint,
    /// The depth it was built for (Roadster ignores it).
    truecolor: bool,
    /// The exact colors painted: the shared engine's tokens, quantized to
    /// xterm-256 and run through the contrast pass again on a terminal
    /// without truecolor.
    tokens: Theme,
    /// [`Installed::tokens`] as ratatui colors.
    palette: Palette,
    /// The theme's own frame and terminal colors; `None` for Roadster, which
    /// leaves both to the terminal.
    frame: Option<FramePaint>,
}

/// A palette theme's ground: what the TUI paints under everything it draws,
/// and the colors a session pane it draws itself takes in place of the
/// terminal's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct FramePaint {
    /// The frame's fill: every cell the TUI leaves on the terminal's default
    /// background.
    pub canvas: Color,
    /// Text the TUI leaves on the terminal's default foreground.
    pub foreground: Color,
    /// The session panes' colors: the theme's 16, its background,
    /// foreground, cursor and selection.
    pub terminal: TerminalPaint,
}

/// A palette's terminal colors as ratatui colors.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct TerminalPaint {
    pub foreground: Color,
    pub background: Color,
    pub cursor: Color,
    pub cursor_text: Color,
    pub selection_background: Color,
    pub selection_foreground: Color,
    pub ansi: [Color; 16],
    /// The cursor's exact color (for the terminal's cursor-color escape).
    pub cursor_rgb: Rgb,
}

impl Installed {
    fn build(paint: Paint, truecolor: bool) -> Installed {
        let exact = paint.theme();
        let (tokens, frame) = match paint {
            // Roadster paints as it always has: its dark tokens through the
            // terminal's palette slots, its light ones as exact RGB, and the
            // ground left to the terminal.
            Paint::Roadster(_) => (exact, None),
            _ => {
                let tokens = if truecolor { exact } else { quantize(exact) };
                let term = paint.colors().map(|c| TerminalColors::from_colors(&c));
                (tokens, term.map(|t| FramePaint::new(&tokens, &t, truecolor)))
            }
        };
        // A palette's exact colors go out as xterm-256 indexes on a terminal
        // without truecolor (they're already xterm-256 colors, so exactly).
        let depth = |c: Color| if frame.is_some() { fit_color(c, truecolor) } else { c };
        Installed {
            paint,
            truecolor,
            tokens,
            palette: tokens.map(|s| depth(to_color(s))),
            frame,
        }
    }

    /// The look for `paint` at `truecolor`, built on first use.
    fn leak(paint: Paint, truecolor: bool) -> &'static Installed {
        let truecolor = truecolor || matches!(paint, Paint::Roadster(_));
        let mut built = BUILT.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(found) = built.iter().find(|i| i.paint == paint && i.truecolor == truecolor) {
            return found;
        }
        let made: &'static Installed = Box::leak(Box::new(Installed::build(paint, truecolor)));
        built.push(made);
        made
    }

    /// The theme's frame and terminal colors (`None`: Roadster's, the
    /// terminal's own).
    pub(crate) fn frame(&self) -> Option<&FramePaint> {
        self.frame.as_ref()
    }
}

impl FramePaint {
    fn new(tokens: &Theme, term: &TerminalColors, truecolor: bool) -> FramePaint {
        let fit = |rgb: Rgb| fit_color(Color::Rgb(rgb.r, rgb.g, rgb.b), truecolor);
        FramePaint {
            canvas: fit_color(to_color(tokens.canvas), truecolor),
            foreground: fit_color(to_color(tokens.foreground), truecolor),
            terminal: TerminalPaint {
                foreground: fit(term.foreground),
                background: fit(term.background),
                cursor: fit(term.cursor),
                cursor_text: fit(term.cursor_text),
                selection_background: fit(term.selection_background),
                selection_foreground: fit(term.selection_foreground),
                ansi: term.ansi.map(fit),
                cursor_rgb: term.cursor,
            },
        }
    }

    /// The color a cell left to the terminal's palette paints in this theme:
    /// the default foreground or background becomes the theme's, and one of
    /// the 16 named colors the theme's own.
    fn color(&self, color: Color, background: bool) -> Color {
        let ansi = |i: usize| self.terminal.ansi[i];
        match color {
            Color::Reset if background => self.canvas,
            Color::Reset => self.foreground,
            Color::Black => ansi(0),
            Color::Red => ansi(1),
            Color::Green => ansi(2),
            Color::Yellow => ansi(3),
            Color::Blue => ansi(4),
            Color::Magenta => ansi(5),
            Color::Cyan => ansi(6),
            Color::Gray => ansi(7),
            Color::DarkGray => ansi(8),
            Color::LightRed => ansi(9),
            Color::LightGreen => ansi(10),
            Color::LightYellow => ansi(11),
            Color::LightBlue => ansi(12),
            Color::LightMagenta => ansi(13),
            Color::LightCyan => ansi(14),
            Color::White => ansi(15),
            Color::Indexed(i) if i < 16 => ansi(usize::from(i)),
            other => other,
        }
    }
}

/// Paint the theme's ground under the frame in `buf`: every cell the TUI
/// left on the terminal's default colors, or on one of its 16 named ones,
/// takes the theme's, so the page looks like the theme whatever the
/// terminal's own colors are. Roadster leaves the frame alone. Cells outside
/// `buf` (the terminal around the TUI) are never touched.
pub(crate) fn paint_frame(buf: &mut ratatui::buffer::Buffer) {
    let Some(frame) = installed().frame() else {
        return;
    };
    for cell in buf.content.iter_mut() {
        cell.fg = frame.color(cell.fg, false);
        cell.bg = frame.color(cell.bg, true);
        // An underline color is never drawn (no underline is set), but the
        // image marker lives there: keep it.
    }
}

/// A theme's tokens as a 256-color terminal shows them: every color moved to
/// its nearest xterm-256 color, then the shared contrast pass run again on
/// what quantizing left, each color it moves landing on an xterm-256 color
/// too, so the pairings still meet their minimums.
///
/// The pass moves the color in front. Where that can't help (white text on
/// a fill that rounded lighter is already as light as it goes), the fill
/// moves away from the text instead, and the pass runs again.
pub(crate) fn quantize(theme: Theme) -> Theme {
    let mut t = theme.map(|s: Swatch| Swatch::from_rgb(nearest_xterm(s.rgb)));
    for _ in 0..8 {
        t = shelbi_app::theme::meet_contrast(Quantized(t)).0;
        let short: Vec<Pairing> = t.pairings().into_iter().filter(|x| x.ratio() < x.min).collect();
        if short.is_empty() {
            break;
        }
        for x in short {
            let Some((_, under)) = x.what.split_once(" on ") else {
                continue;
            };
            t = Quantized(t)
                .map_role(under, |c| shelbi_app::theme::contrast::raise(c, x.fg.rgb, x.min))
                .0;
        }
    }
    t
}

/// The nearest xterm-256 color (16..=255, never the terminal's own 16).
fn nearest_xterm(rgb: Rgb) -> Rgb {
    xterm256_rgb(rgb_to_xterm256(rgb.r, rgb.g, rgb.b))
}

/// A theme whose colors are all xterm-256 colors, for the contrast pass: a
/// color the pass moves lands on the xterm-256 color nearest where it moved,
/// at least as far from where it started, so it still passes.
struct Quantized(Theme);

impl Contrast for Quantized {
    fn pairings(&self) -> Vec<Pairing> {
        self.0.pairings()
    }

    fn map_role(self, role: &str, f: impl Fn(Rgba) -> Rgba) -> Self {
        Quantized(self.0.map_role(role, |c| {
            let moved = f(c);
            if moved == c {
                return c;
            }
            Rgba::opaque(snap_beyond(c.rgb, moved.rgb))
        }))
    }
}

/// The xterm-256 color nearest `moved` whose luminance is at least as far
/// from `from`'s as `moved`'s is. Contrast depends only on luminance, so it
/// passes wherever `moved` did.
fn snap_beyond(from: Rgb, moved: Rgb) -> Rgb {
    let (start, target) = (from.relative_luminance(), moved.relative_luminance());
    let lighter = target >= start;
    (16..=255u8)
        .map(xterm256_rgb)
        .filter(|c| {
            let l = c.relative_luminance();
            if lighter {
                l >= target
            } else {
                l <= target
            }
        })
        .min_by_key(|c| dist2(c.r, c.g, c.b, moved.r, moved.g, moved.b))
        .unwrap_or_else(|| nearest_xterm(moved))
}

/// The RGB an xterm-256 index shows (16..=231 the 6×6×6 cube, 232..=255 the
/// gray ramp). The 16 named colors are the terminal's own; xterm's defaults
/// stand in for them.
pub(crate) fn xterm256_rgb(index: u8) -> Rgb {
    const ANSI: [u32; 16] = [
        0x000000, 0xcd0000, 0x00cd00, 0xcdcd00, 0x0000ee, 0xcd00cd, 0x00cdcd, 0xe5e5e5, 0x7f7f7f, 0xff0000,
        0x00ff00, 0xffff00, 0x5c5cff, 0xff00ff, 0x00ffff, 0xffffff,
    ];
    match index {
        0..=15 => Rgb::hex(ANSI[usize::from(index)]),
        232..=255 => {
            let v = 8 + (index - 232) * 10;
            Rgb::new(v, v, v)
        }
        _ => {
            let i = index - 16;
            let level = |n: u8| if n == 0 { 0 } else { 55 + n * 40 };
            Rgb::new(level(i / 36), level((i / 6) % 6), level(i % 6))
        }
    }
}

/// The machine the TUI resolves its theme against: Omarchy's active theme,
/// and for the system appearance the terminal's own (the two can differ, and
/// it's the terminal's background the TUI sits on). A terminal that hasn't
/// said is `None`, which resolves `auto` to dark. Tests never read the
/// machine's Omarchy theme.
pub(crate) fn environment() -> Environment {
    if cfg!(test) {
        Environment { system_is_dark: host_is_dark(), ..Environment::default() }
    } else {
        Environment::current(host_is_dark())
    }
}

fn host() -> Host {
    #[cfg(test)]
    {
        TEST_HOST.with(Cell::get)
    }
    #[cfg(not(test))]
    {
        *HOST.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// Whether the terminal's background is dark, `None` until it has said.
fn host_is_dark() -> Option<bool> {
    match host() {
        Host::Asked(Some(colors)) => Some(colors.is_dark()),
        _ => None,
    }
}

/// The terminal was asked for its colors: resolve the theme again against
/// them, and tell the open sessions. Whether the look changed.
pub(crate) fn set_host(colors: Option<ClientColors>) -> bool {
    let asked = Host::Asked(colors);
    #[cfg(test)]
    TEST_HOST.with(|h| h.set(asked));
    #[cfg(not(test))]
    {
        *HOST.lock().unwrap_or_else(|e| e.into_inner()) = asked;
    }
    let before = installed();
    install(setting());
    !std::ptr::eq(before, installed())
}

/// The colors a session pane's default foreground and background are drawn
/// in: a palette theme's own, else (Roadster leaves them to the terminal) the
/// terminal's. `None` until the terminal has been asked, so a session isn't
/// told one thing at startup and another a moment later. A terminal that
/// won't say is taken to match the theme it's painted with.
fn session_colors() -> Option<ClientColors> {
    let look = installed();
    match host() {
        _ if look.frame.is_some() => Some(session::painted(look.paint)),
        Host::Unasked => None,
        Host::Asked(colors) => Some(colors.unwrap_or_else(|| session::painted(look.paint))),
    }
}

/// Omarchy's active theme (its name and palette), where Omarchy runs; never
/// in a test.
pub(crate) fn omarchy_active() -> Option<omarchy::ActiveTheme> {
    if cfg!(test) {
        return None;
    }
    omarchy::state_dir().and_then(|dir| omarchy::load(&dir))
}

/// Whether this terminal shows truecolor (a test's own depth in a test).
pub fn truecolor() -> bool {
    #[cfg(test)]
    {
        TEST_TRUECOLOR.with(Cell::get)
    }
    #[cfg(not(test))]
    {
        *TRUECOLOR
    }
}

/// Paint at `truecolor` on this thread (a test of the 256-color path).
#[cfg(test)]
pub(crate) fn set_truecolor_for_test(truecolor: bool) {
    TEST_TRUECOLOR.with(|t| t.set(truecolor));
}

/// Choose the theme from the TUI's theme setting, for every surface from
/// the next frame on (at startup, when Settings previews or saves one, and
/// when Omarchy switches under the Omarchy mode). Returns the appearance it
/// resolved to.
pub fn install(theme: ClientTheme) -> Appearance {
    install_in(theme, &environment())
}

/// [`install`] against a given machine (the Omarchy mode hands in the palette
/// it just read).
pub fn install_in(theme: ClientTheme, env: &Environment) -> Appearance {
    let resolved = resolve::resolve(theme, env);
    let look = Installed::leak(resolved.paint, truecolor());
    #[cfg(test)]
    {
        TEST_INSTALLED.with(|t| t.set(Some(look)));
        TEST_SETTING.with(|t| t.set(Some(theme)));
    }
    #[cfg(not(test))]
    {
        *INSTALLED.write().unwrap_or_else(|e| e.into_inner()) = Some(look);
        *SETTING.lock().unwrap_or_else(|e| e.into_inner()) = Some(theme);
    }
    // Not from a test, whose theme isn't the process's.
    if let Some(colors) = session_colors().filter(|_| !cfg!(test)) {
        shelbi_client::colors::report(colors);
    }
    look.tokens.appearance
}

/// [`install`] from the TUI's keys in `~/.shelbi/config.yaml` (or the
/// legacy shared `theme:` the config upgrade hasn't moved yet). A missing
/// config is a new install's (Roadster dark off Omarchy, the Omarchy mode on
/// it); an unreadable one takes the default theme.
pub fn install_from_config() -> Appearance {
    let theme = shelbi_state::load_user_config()
        .map(|c| ClientTheme::from_config(&c, ThemeClient::Tui).0)
        .unwrap_or_default();
    install(theme)
}

/// The theme setting last installed (the default before startup).
pub fn setting() -> ClientTheme {
    #[cfg(test)]
    if let Some(t) = TEST_SETTING.with(Cell::get) {
        return t;
    }
    SETTING.lock().unwrap_or_else(|e| e.into_inner()).unwrap_or_default()
}

/// The look every surface paints in now.
pub(crate) fn installed() -> &'static Installed {
    if let Some(a) = OVERRIDE.with(Cell::get) {
        return roadster(a);
    }
    #[cfg(test)]
    if let Some(look) = TEST_INSTALLED.with(Cell::get) {
        return look;
    }
    INSTALLED
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .unwrap_or_else(|| roadster(Appearance::Dark))
}

fn roadster(appearance: Appearance) -> &'static Installed {
    match appearance {
        Appearance::Dark => &ROADSTER_DARK,
        Appearance::Light => &ROADSTER_LIGHT,
    }
}

/// The appearance every surface draws in now.
pub fn appearance() -> Appearance {
    installed().tokens.appearance
}

/// Forget this thread's [`install`] (a test that installed a theme puts the
/// default back).
#[cfg(test)]
pub(crate) fn uninstall_for_test() {
    TEST_INSTALLED.with(|t| t.set(None));
    TEST_SETTING.with(|t| t.set(None));
    TEST_TRUECOLOR.with(|t| t.set(true));
    TEST_HOST.with(|h| h.set(Host::Unasked));
}

/// The resolved theme's colors.
pub fn palette() -> &'static Palette {
    &installed().palette
}

/// The resolved theme's tokens (exact values), for the colors the TUI
/// computes rather than reads (the project pulse).
pub fn tokens() -> &'static Theme {
    &installed().tokens
}

/// The Omarchy mode: watches Omarchy's active theme (a stat a few times a
/// second, from the shell's loop) and installs it again when it switches,
/// while the TUI's mode is Omarchy (or the default, which is Omarchy on an
/// Omarchy machine).
pub(crate) struct OmarchyFollow {
    watch: Option<omarchy::Watch>,
    last: Option<Instant>,
}

impl OmarchyFollow {
    /// Watch this machine's Omarchy state (nothing off Omarchy's platforms,
    /// or in a test, which never sees the machine's Omarchy theme).
    pub(crate) fn new() -> OmarchyFollow {
        OmarchyFollow::watching(if cfg!(test) { None } else { omarchy::state_dir() })
    }

    /// Watch `dir` (`~/.local/state/omarchy/current`), or nothing.
    pub(crate) fn watching(dir: Option<std::path::PathBuf>) -> OmarchyFollow {
        let mut watch = dir.map(omarchy::Watch::new);
        // The first poll only records what's there: startup already
        // installed it.
        if let Some(w) = watch.as_mut() {
            let _ = w.poll();
        }
        OmarchyFollow { watch, last: None }
    }

    /// Look again if [`omarchy::POLL`] has passed; when Omarchy switched (or
    /// came or went) and the TUI follows it, install the theme again.
    /// Whether the look changed.
    pub(crate) fn poll(&mut self, now: Instant) -> bool {
        let Some(watch) = self.watch.as_mut() else {
            return false;
        };
        if self.last.is_some_and(|t| now.duration_since(t) < omarchy::POLL) {
            return false;
        }
        self.last = Some(now);
        let Some(active) = watch.poll() else {
            return false;
        };
        let theme = setting();
        if !matches!(theme.mode, None | Some(ThemePreference::Omarchy)) {
            return false;
        }
        let before = installed();
        let env = Environment {
            omarchy: active.map(|a| a.colors),
            system_is_dark: host_is_dark(),
        };
        install_in(theme, &env);
        !std::ptr::eq(before, installed())
    }
}

/// Notices when the terminal around the TUI changes its colors, which it
/// doesn't announce (it can, by mode 2031, but its report would reach crossterm,
/// which holds back every key after one). So the shell asks again when it may
/// have: on focus coming back, and when the system switches between light and
/// dark, which most terminals follow. Only a terminal that gave its colors at
/// startup is asked, and only while no one is typing, since the read takes
/// whatever arrives ([`crate::shell::caps::probe_colors`]).
pub(crate) struct HostFollow {
    asks: bool,
    system_is_dark: Option<bool>,
    looked: Instant,
    /// When to ask next, soonest first.
    due: Vec<Instant>,
    input: Option<Instant>,
}

impl HostFollow {
    /// How often to look at the system appearance.
    const LOOK: Duration = Duration::from_secs(1);
    /// How long input must have paused before asking.
    const QUIET: Duration = Duration::from_millis(300);
    /// Ask once more this long after a system switch: a terminal can take a
    /// moment to follow it.
    const AGAIN: Duration = Duration::from_secs(2);

    /// Follow the terminal, if it `answered` with its colors at startup.
    pub(crate) fn new(answered: bool, now: Instant) -> HostFollow {
        HostFollow {
            asks: answered,
            system_is_dark: if answered { system_is_dark() } else { None },
            looked: now,
            due: Vec::new(),
            input: None,
        }
    }

    /// An event came from the terminal.
    pub(crate) fn saw(&mut self, event: &ratatui::crossterm::event::Event, now: Instant) {
        self.input = Some(now);
        if self.asks && matches!(event, ratatui::crossterm::event::Event::FocusGained) {
            self.due = vec![now];
        }
    }

    /// Ask the terminal again if it's time. Whether the look changed.
    pub(crate) fn poll(&mut self, now: Instant) -> bool {
        self.poll_with(now, system_is_dark, crate::shell::caps::probe_colors)
    }

    fn poll_with(
        &mut self,
        now: Instant,
        system_is_dark: impl FnOnce() -> Option<bool>,
        ask: impl FnOnce() -> Option<ClientColors>,
    ) -> bool {
        if !self.asks {
            return false;
        }
        if now.duration_since(self.looked) >= Self::LOOK {
            self.looked = now;
            let dark = system_is_dark();
            if dark != self.system_is_dark {
                self.system_is_dark = dark;
                self.due = vec![now, now + Self::AGAIN];
            }
        }
        let quiet = self.input.is_none_or(|at| now.duration_since(at) >= Self::QUIET);
        if !quiet || self.due.first().is_none_or(|at| now < *at) {
            return false;
        }
        self.due.remove(0);
        let Some(colors) = ask() else {
            // It stopped answering (or too slowly to trust): a late reply
            // reads as typing, so don't invite another.
            self.asks = false;
            return false;
        };
        host() != Host::Asked(Some(colors)) && set_host(Some(colors))
    }
}

/// The system appearance, where reading it is a cheap call (macOS). Elsewhere
/// the TUI asks its terminal on focus alone.
fn system_is_dark() -> Option<bool> {
    if cfg!(all(target_os = "macos", not(test))) {
        shelbi_core::system_appearance::is_dark()
    } else {
        None
    }
}

/// Run `f` with this thread's theme forced to `appearance` (tests render a
/// surface in light this way).
#[cfg(test)]
pub(crate) fn with_appearance<R>(appearance: Appearance, f: impl FnOnce() -> R) -> R {
    struct Restore(Option<Appearance>);
    impl Drop for Restore {
        fn drop(&mut self) {
            OVERRIDE.with(|o| o.set(self.0));
        }
    }
    let _restore = Restore(OVERRIDE.with(|o| o.replace(Some(appearance))));
    f()
}

/// Light-theme audit for render tests: render a surface inside
/// `with_appearance(Appearance::Light, ..)`, then hand its buffer here.
///
/// Fails when a painted cell leans on the terminal palette (a named or
/// indexed color, which a light terminal remaps unpredictably) or when a
/// text cell's foreground falls under 3:1 against what it sits on (its own
/// background, else the light canvas, standing in for a light terminal's
/// default). 3:1 is the floor for every glyph on screen; the 4.5:1 text bar
/// is checked per token in `shelbi_app::theme`. Block glyphs (`▄▀█▏` and the
/// rest of U+2580..U+259F) are shapes painted in their fill color, and
/// box-drawing rules (`│─┼`, U+2500..U+257F, the tables' quiet lines) are
/// shapes too, so they're exempt from the contrast check.
///
/// With `SHELBI_THEME_DUMP=<dir>` set, also writes `<dir>/<name>.html`, the
/// buffer drawn on the light canvas, for checking a surface by eye.
#[cfg(test)]
pub(crate) fn assert_light_readable(name: &str, buf: &ratatui::buffer::Buffer) {
    use shelbi_app::theme::Rgb;

    let light = &roadster(Appearance::Light).tokens;
    let rgb_of = |c: Color, default: Rgb| -> Result<Rgb, String> {
        match c {
            Color::Rgb(r, g, b) => Ok(Rgb::new(r, g, b)),
            Color::Reset => Ok(default),
            other => Err(format!("{other:?}")),
        }
    };
    let (canvas, ink) = (light.canvas.rgb, light.foreground.rgb);
    let mut problems = Vec::new();
    for y in buf.area.top()..buf.area.bottom() {
        for x in buf.area.left()..buf.area.right() {
            let cell = &buf[(x, y)];
            let (fg, bg) = match (rgb_of(cell.fg, ink), rgb_of(cell.bg, canvas)) {
                (Ok(fg), Ok(bg)) => (fg, bg),
                (fg, bg) => {
                    problems.push(format!(
                        "({x},{y}) {:?}: terminal-palette color fg={fg:?} bg={bg:?}",
                        cell.symbol()
                    ));
                    continue;
                }
            };
            let symbol = cell.symbol();
            let is_text = symbol
                .chars()
                .any(|c| !c.is_whitespace() && !('\u{2500}'..='\u{259f}').contains(&c));
            if is_text && !cell.modifier.contains(ratatui::style::Modifier::DIM) {
                let ratio = fg.contrast_ratio(bg);
                if ratio < 3.0 {
                    problems.push(format!(
                        "({x},{y}) {symbol:?}: fg {fg:?} on bg {bg:?} is {ratio:.2}:1"
                    ));
                }
            }
        }
    }
    if let Ok(dir) = std::env::var("SHELBI_THEME_DUMP") {
        dump_html(std::path::Path::new(&dir), name, buf, canvas, ink);
    }
    assert!(
        problems.is_empty(),
        "{name} is not readable in the light theme:\n{}",
        problems.join("\n")
    );
}

/// Write `buf` as an HTML page (cells as styled spans on the light canvas).
#[cfg(test)]
fn dump_html(
    dir: &std::path::Path,
    name: &str,
    buf: &ratatui::buffer::Buffer,
    canvas: shelbi_app::theme::Rgb,
    ink: shelbi_app::theme::Rgb,
) {
    use ratatui::style::Modifier;
    use std::fmt::Write as _;

    let css = |c: Color, default: shelbi_app::theme::Rgb| match c {
        Color::Rgb(r, g, b) => format!("#{r:02x}{g:02x}{b:02x}"),
        _ => format!("#{:02x}{:02x}{:02x}", default.r, default.g, default.b),
    };
    let mut html = format!(
        "<!doctype html><meta charset=utf-8><title>{name}</title><body style=\"margin:0;\
         padding:16px;background:{bg}\"><pre style=\"font:14px/1.2 Menlo,monospace;\
         margin:0;color:{fg}\">",
        bg = css(Color::Reset, canvas),
        fg = css(Color::Reset, ink),
    );
    for y in buf.area.top()..buf.area.bottom() {
        for x in buf.area.left()..buf.area.right() {
            let cell = &buf[(x, y)];
            let (mut fg, mut bg) = (css(cell.fg, ink), css(cell.bg, canvas));
            if cell.modifier.contains(Modifier::REVERSED) {
                // The terminal swaps the pair (Reset ends up as its default bg
                // under the glyph), so draw it the way it shows on screen.
                std::mem::swap(&mut fg, &mut bg);
            }
            let mut style = format!("color:{fg};background:{bg}");
            if cell.modifier.contains(Modifier::BOLD) {
                style.push_str(";font-weight:bold");
            }
            if cell.modifier.contains(Modifier::DIM) {
                style.push_str(";opacity:.5");
            }
            let symbol = match cell.symbol() {
                "<" => "&lt;",
                ">" => "&gt;",
                "&" => "&amp;",
                s => s,
            };
            let _ = write!(html, "<span style=\"{style}\">{symbol}</span>");
        }
        html.push('\n');
    }
    html.push_str("</pre>");
    let _ = std::fs::create_dir_all(dir);
    let _ = std::fs::write(dir.join(format!("{name}.html")), html);
}

/// The glyph painted down the sidebar's rightmost column as the resize
/// drag handle and right-edge divider — a full-height left one-eighth block
/// (`▏`, the Figma `color/divider` rule) that reads as a thin border. Colored
/// `divider` at rest and `divider_active` (bold) while hovered or dragged.
pub const DIVIDER_GLYPH: &str = "▏";

/// The project pulse's period, shared with the desktop app.
pub use shelbi_app::theme::PROJECT_PULSE_PERIOD;

/// Fill color for the working-project pulse at animation `phase` (wrapped into
/// `[0.0, 1.0)`), breathing between the theme's `pulse_trough` and
/// `pulse_peak` (see [`Theme::project_pulse`]). The glyph is the same filled
/// disc a loaded, idle project shows in solid green; only its color breathes.
pub fn project_pulse_color(phase: f32) -> Color {
    let look = installed();
    let rgb = look.tokens.project_pulse(phase);
    let color = Color::Rgb(rgb.r, rgb.g, rgb.b);
    // A quantized palette stays on xterm-256; Roadster paints its exact
    // breath, as it always has.
    if look.frame.is_some() {
        fit_color(color, look.truecolor)
    } else {
        color
    }
}

/// Write `buf` as an HTML page in the dark theme, the way a dark terminal
/// shows it (its palette slots in xterm's colors, the half blocks as half
/// cells), for checking a surface by eye: `<dir>/<name>.html`.
#[cfg(test)]
pub(crate) fn dump_dark_html(dir: &std::path::Path, name: &str, buf: &ratatui::buffer::Buffer) {
    use ratatui::style::Modifier;
    use std::fmt::Write as _;

    const ANSI: [(u8, u8, u8); 16] = [
        (0x00, 0x00, 0x00), (0xcd, 0x31, 0x31), (0x0d, 0xbc, 0x79), (0xe5, 0xe5, 0x10),
        (0x24, 0x72, 0xc8), (0xbc, 0x3f, 0xbc), (0x11, 0xa8, 0xcd), (0xe5, 0xe5, 0xe5),
        (0x66, 0x66, 0x66), (0xf1, 0x4c, 0x4c), (0x23, 0xd1, 0x8b), (0xf5, 0xf5, 0x43),
        (0x3b, 0x8e, 0xea), (0xd6, 0x70, 0xd6), (0x29, 0xb8, 0xdb), (0xff, 0xff, 0xff),
    ];
    let (canvas, ink) = ((0x1c, 0x1c, 0x1c), (0xcc, 0xcc, 0xcc));
    let rgb = |c: Color, default: (u8, u8, u8)| -> (u8, u8, u8) {
        let named = |i: usize| ANSI[i];
        match c {
            Color::Reset => default,
            Color::Rgb(r, g, b) => (r, g, b),
            Color::Black => named(0),
            Color::Red => named(1),
            Color::Green => named(2),
            Color::Yellow => named(3),
            Color::Blue => named(4),
            Color::Magenta => named(5),
            Color::Cyan => named(6),
            Color::Gray => named(7),
            Color::DarkGray => named(8),
            Color::LightRed => named(9),
            Color::LightGreen => named(10),
            Color::LightYellow => named(11),
            Color::LightBlue => named(12),
            Color::LightMagenta => named(13),
            Color::LightCyan => named(14),
            Color::White => named(15),
            Color::Indexed(i) if i < 16 => named(i as usize),
            Color::Indexed(i) if i >= 232 => {
                let v = 8 + (i - 232) * 10;
                (v, v, v)
            }
            Color::Indexed(i) => {
                let i = i - 16;
                let level = |n: u8| if n == 0 { 0 } else { 55 + n * 40 };
                (level(i / 36), level((i / 6) % 6), level(i % 6))
            }
        }
    };
    let css = |(r, g, b): (u8, u8, u8)| format!("#{r:02x}{g:02x}{b:02x}");
    let mut html = format!(
        "<!doctype html><meta charset=utf-8><title>{name}</title><body style=\"margin:0;\
         padding:16px;background:{bg}\"><pre style=\"font:14px/17px Menlo,monospace;\
         margin:0;color:{fg}\">",
        bg = css(canvas),
        fg = css(ink),
    );
    for y in buf.area.top()..buf.area.bottom() {
        let mut covered = false;
        for x in buf.area.left()..buf.area.right() {
            let cell = &buf[(x, y)];
            // A wide glyph (an emoji) covers the cell after it: drawn two
            // cells wide, that one isn't drawn.
            if std::mem::take(&mut covered) {
                continue;
            }
            let wide = unicode_width::UnicodeWidthStr::width(cell.symbol()) > 1;
            covered = wide;
            let (fg, bg) = (css(rgb(cell.fg, ink)), css(rgb(cell.bg, canvas)));
            let symbol = cell.symbol();
            // Half blocks as half cells, so they don't depend on the font.
            let half = match symbol {
                "▄" => Some(format!("linear-gradient({bg} 50%,{fg} 50%)")),
                "▀" => Some(format!("linear-gradient({fg} 50%,{bg} 50%)")),
                "▐" => Some(format!("linear-gradient(90deg,{bg} 50%,{fg} 50%)")),
                "▌" => Some(format!("linear-gradient(90deg,{fg} 50%,{bg} 50%)")),
                _ => None,
            };
            let mut style = match &half {
                Some(gradient) => format!("background:{gradient}"),
                None => format!("color:{fg};background:{bg}"),
            };
            // Every cell a fixed box, so a row's fills meet the next row's
            // and a glyph the font draws wider can't shift the row.
            style.push_str(&format!(";display:inline-block;height:17px;vertical-align:top;width:{}ch", if wide { 2 } else { 1 }));
            if cell.modifier.contains(Modifier::BOLD) {
                style.push_str(";font-weight:bold");
            }
            if cell.modifier.contains(Modifier::DIM) {
                style.push_str(";opacity:.5");
            }
            let shown = match (half.is_some(), symbol) {
                (true, _) => " ",
                (_, "<") => "&lt;",
                (_, ">") => "&gt;",
                (_, "&") => "&amp;",
                (_, s) => s,
            };
            let _ = write!(html, "<span style=\"{style}\">{shown}</span>");
        }
        html.push('\n');
    }
    html.push_str("</pre>");
    let _ = std::fs::create_dir_all(dir);
    let _ = std::fs::write(dir.join(format!("{name}.html")), html);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dark_converts_to_the_tuis_long_standing_colors() {
        // The dark rendering is byte-identical to the pre-token TUI: every
        // token converts to the exact ratatui color the TUI painted before.
        let p = Theme::dark().map(to_color);
        assert_eq!(p.background, Color::Rgb(0, 0, 0));
        assert_eq!(p.gray, Color::Rgb(186, 186, 186));
        assert_eq!(p.white, Color::Rgb(255, 255, 255));
        assert_eq!(p.muted, Color::Rgb(122, 122, 122));
        assert_eq!(p.cyan, Color::Rgb(0, 166, 178));
        assert_eq!(p.green, Color::Rgb(90, 205, 37));
        assert_eq!(p.selection, Color::Rgb(63, 63, 63));
        assert_eq!(p.search, Color::Rgb(41, 41, 41));
        assert_eq!(p.foreground, Color::Rgb(198, 198, 198));
        assert_eq!(p.red, Color::Rgb(224, 79, 82));
        assert_eq!(p.yellow, Color::Rgb(0xdb, 0xc3, 0x00));
        assert_eq!(p.divider, Color::Rgb(65, 65, 65));
        assert_eq!(p.zen, Color::Rgb(0, 127, 0));
        assert_eq!(p.divider_active, Color::Cyan);
        assert_eq!(p.workflow_badge_bg, Color::Rgb(58, 66, 88));
        assert_eq!(p.workflow_badge_fg, Color::Rgb(220, 223, 232));
        assert_eq!(p.on_color, Color::White);
        assert_eq!(p.error_button, Color::Rgb(110, 70, 70));
        assert_eq!(p.error_marker, Color::Rgb(210, 120, 120));
        assert_eq!(p.notice, Color::Rgb(90, 70, 30));
        assert_eq!(p.status_bar, Color::Rgb(40, 40, 50));
        assert_eq!(p.code_bg, Color::Indexed(236));
        assert_eq!(p.code_fg, Color::Indexed(252));
        assert_eq!(p.ansi_white, Color::White);
        assert_eq!(p.ansi_gray, Color::Gray);
        assert_eq!(p.ansi_dark_gray, Color::DarkGray);
        assert_eq!(p.ansi_red, Color::Red);
        assert_eq!(p.ansi_light_red, Color::LightRed);
        assert_eq!(p.ansi_green, Color::Green);
        assert_eq!(p.ansi_yellow, Color::Yellow);
        assert_eq!(p.ansi_blue, Color::Blue);
        assert_eq!(p.ansi_magenta, Color::Magenta);
        assert_eq!(p.ansi_cyan, Color::Cyan);
    }

    #[test]
    fn light_is_all_exact_rgb() {
        for (name, color) in Theme::light().map(to_color).tokens() {
            assert!(
                matches!(color, Color::Rgb(..)),
                "light {name} must not lean on the terminal palette: {color:?}"
            );
        }
    }

    #[test]
    fn unset_theme_is_dark_and_override_is_per_thread() {
        let (dark, light) = (&roadster(Appearance::Dark).palette, &roadster(Appearance::Light).palette);
        assert_eq!(palette(), dark);
        with_appearance(Appearance::Light, || {
            assert_eq!(palette(), light);
            // Another thread still sees the process-wide (dark) choice.
            let other = std::thread::spawn(|| palette() == &roadster(Appearance::Dark).palette).join().unwrap();
            assert!(other);
        });
        assert_eq!(palette(), dark, "override restored");
    }

    #[test]
    fn install_switches_the_palette_and_auto_is_dark() {
        let roadster = ClientTheme::roadster;
        assert_eq!(install(roadster(ThemePreference::Light)), Appearance::Light);
        assert_eq!(palette(), &super::roadster(Appearance::Light).palette, "the next draw paints light");
        assert_eq!(install(roadster(ThemePreference::Auto)), Appearance::Dark, "the terminal hasn't said");
        assert_eq!(palette(), &super::roadster(Appearance::Dark).palette);
        install(roadster(ThemePreference::Light));
        assert_eq!(install(roadster(ThemePreference::Dark)), Appearance::Dark, "not first-call-wins any more");
        uninstall_for_test();
    }

    fn terminal(foreground: u32, background: u32) -> ClientColors {
        session::report(Rgb::hex(foreground), Rgb::hex(background))
    }

    #[test]
    fn auto_follows_the_terminals_background() {
        uninstall_for_test();
        let (black, paper) = (terminal(0xcccccc, 0x101010), terminal(0x222222, 0xfafafa));
        install(ClientTheme::roadster(ThemePreference::Auto));
        assert_eq!(session_colors(), None, "nothing to tell a session until the terminal is asked");
        assert!(set_host(Some(paper)), "the look changed");
        assert_eq!(appearance(), Appearance::Light);
        // Roadster's ground is the terminal's own, whichever side is painted.
        assert_eq!(session_colors(), Some(paper));
        install(ClientTheme::roadster(ThemePreference::Dark));
        assert_eq!((appearance(), session_colors()), (Appearance::Dark, Some(paper)));

        install(ClientTheme::roadster(ThemePreference::Auto));
        assert!(set_host(Some(black)));
        assert_eq!((appearance(), session_colors()), (Appearance::Dark, Some(black)));
        // A palette paints its own ground, so its colors are the session's.
        install(chosen("tokyo-night"));
        let tokyo = session::painted(Paint::Palette(shelbi_app::theme::catalog::palette("tokyo-night").unwrap()));
        assert_eq!(session_colors(), Some(tokyo));

        // A terminal that won't say: dark, and sessions are told the theme's.
        install(ClientTheme::roadster(ThemePreference::Auto));
        set_host(None);
        assert_eq!(appearance(), Appearance::Dark);
        assert_eq!(session_colors(), Some(session::roadster(Appearance::Dark)));
        uninstall_for_test();
    }

    #[test]
    fn the_terminal_is_asked_again_on_focus_and_when_the_system_switches() {
        use ratatui::crossterm::event::{Event, KeyCode};

        uninstall_for_test();
        let (black, paper) = (terminal(0xcccccc, 0x101010), terminal(0x222222, 0xfafafa));
        install(ClientTheme::roadster(ThemePreference::Auto));
        set_host(Some(black));
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let never = || panic!("asked for no reason");
        let mut follow = HostFollow::new(true, start);

        assert!(!follow.poll_with(at(100), || None, never), "nothing happened");
        // Focus: once typing pauses.
        follow.saw(&Event::FocusGained, at(200));
        assert!(!follow.poll_with(at(300), || None, never), "keys may be coming");
        assert!(follow.poll_with(at(600), || None, || Some(paper)));
        assert_eq!(appearance(), Appearance::Light);
        assert!(!follow.poll_with(at(700), || None, never), "asked once");
        // A key alone doesn't ask.
        follow.saw(&Event::Key(KeyCode::Char('a').into()), at(800));
        assert!(!follow.poll_with(at(1200), || None, never));

        // The system switches: asked at once, and again for a terminal slow
        // to follow.
        assert!(!follow.poll_with(at(2300), || Some(true), || Some(paper)), "not yet");
        assert!(!follow.poll_with(at(3400), || Some(true), never));
        assert!(follow.poll_with(at(4400), || Some(true), || Some(black)));
        assert_eq!(appearance(), Appearance::Dark);

        // No answer: never asked again.
        follow.saw(&Event::FocusGained, at(5000));
        assert!(!follow.poll_with(at(5400), || Some(true), || None));
        follow.saw(&Event::FocusGained, at(6000));
        assert!(!follow.poll_with(at(7000), || Some(false), never));
        // Nor one that never gave its colors.
        let mut silent = HostFollow::new(false, start);
        silent.saw(&Event::FocusGained, at(0));
        assert!(!silent.poll_with(at(9000), || Some(true), never));
        uninstall_for_test();
    }

    /// A theme as the legacy single `theme:` key names it: a palette in its
    /// own mode's slot and that mode, `omarchy` the Omarchy mode.
    fn chosen(id: &str) -> ClientTheme {
        theme(id, None)
    }

    fn theme(id: &str, appearance: Option<ThemePreference>) -> ClientTheme {
        let keys = shelbi_app::theme::ThemeSetting {
            theme: Some(id.to_string()),
            appearance,
            ..Default::default()
        };
        ClientTheme::read(&keys).0
    }

    /// A palette resolves to itself; the Omarchy mode off Omarchy reads as
    /// Auto (dark here), and an unknown id leaves Roadster.
    #[test]
    fn install_resolves_through_the_shared_resolver() {
        assert_eq!(install(theme("catppuccin-latte", Some(ThemePreference::Dark))), Appearance::Light);
        assert_eq!(install(theme("tokyo-night", Some(ThemePreference::Light))), Appearance::Dark);
        assert!(installed().frame().is_some(), "a palette paints its own frame");
        assert_eq!(install(theme("omarchy", Some(ThemePreference::Light))), Appearance::Dark, "no Omarchy here: Auto");
        assert!(installed().frame().is_none(), "Roadster leaves the frame to the terminal");
        assert_eq!(install(theme("ristretto", Some(ThemePreference::Light))), Appearance::Light, "Roadster Light");
        uninstall_for_test();
    }

    /// One theme per mode: switching the mode swaps between them.
    #[test]
    fn the_mode_swaps_between_each_modes_theme() {
        let latte = shelbi_app::theme::catalog::palette("catppuccin-latte").unwrap();
        let tokyo = shelbi_app::theme::catalog::palette("tokyo-night").unwrap();
        let both = ClientTheme::roadster(ThemePreference::Light)
            .with_slot(Appearance::Light, shelbi_app::theme::ThemeChoice::Palette(latte))
            .with_slot(Appearance::Dark, shelbi_app::theme::ThemeChoice::Palette(tokyo));
        install(both);
        assert_eq!(tokens(), &latte.theme());
        install(both.with_mode(ThemePreference::Dark));
        assert_eq!(tokens(), &tokyo.theme());
        install(both.with_mode(ThemePreference::Auto));
        assert_eq!(tokens(), &tokyo.theme(), "a terminal's Auto is dark");
        uninstall_for_test();
    }

    /// On a truecolor terminal every token of every palette is the exact
    /// color the shared engine resolves, never a terminal palette slot.
    #[test]
    fn a_palette_paints_the_engines_exact_colors() {
        for p in shelbi_app::theme::catalog::PALETTES {
            install(chosen(p.id));
            let exact = p.theme();
            assert_eq!(tokens(), &exact, "{}", p.id);
            for (name, color) in palette().tokens() {
                let want = exact.tokens().into_iter().find(|(n, _)| *n == name).unwrap().1.rgb;
                assert_eq!(color, Color::Rgb(want.r, want.g, want.b), "{} {name}", p.id);
            }
        }
        uninstall_for_test();
    }

    /// Roadster Dark still paints through the terminal's palette slots, and
    /// the frame stays the terminal's.
    #[test]
    fn roadster_dark_still_follows_the_terminals_palette() {
        for truecolor in [true, false] {
            set_truecolor_for_test(truecolor);
            install(ClientTheme::roadster(ThemePreference::Dark));
            assert_eq!(palette().ansi_red, Color::Red);
            assert_eq!(palette().divider_active, Color::Cyan);
            assert_eq!(palette().code_bg, Color::Indexed(236));
            assert!(installed().frame().is_none());
            let mut buf = ratatui::buffer::Buffer::empty(ratatui::layout::Rect::new(0, 0, 2, 1));
            buf[(0, 0)].set_fg(Color::Red);
            let before = buf.clone();
            paint_frame(&mut buf);
            assert_eq!(buf, before, "nothing repainted");
        }
        uninstall_for_test();
    }

    /// A palette's ground: cells left on the terminal's default or named
    /// colors take the theme's; exact colors stay.
    #[test]
    fn a_palette_paints_the_whole_frame() {
        install(chosen("tokyo-night"));
        let term = shelbi_app::theme::catalog::palette("tokyo-night").unwrap().terminal();
        let rgb = |c: Rgb| Color::Rgb(c.r, c.g, c.b);
        let mut buf = ratatui::buffer::Buffer::empty(ratatui::layout::Rect::new(0, 0, 3, 1));
        buf[(1, 0)].set_fg(Color::Red).set_bg(Color::Indexed(4));
        buf[(2, 0)].set_fg(Color::Rgb(1, 2, 3)).set_bg(Color::Indexed(200));
        paint_frame(&mut buf);
        assert_eq!((buf[(0, 0)].fg, buf[(0, 0)].bg), (palette().foreground, palette().canvas));
        assert_eq!(palette().canvas, rgb(term.background), "the canvas is the palette's background");
        assert_eq!((buf[(1, 0)].fg, buf[(1, 0)].bg), (rgb(term.ansi[1]), rgb(term.ansi[4])));
        assert_eq!((buf[(2, 0)].fg, buf[(2, 0)].bg), (Color::Rgb(1, 2, 3), Color::Indexed(200)));
        uninstall_for_test();
    }

    /// A pairing code is black on white in every theme, so a camera reads
    /// it: exact RGB on truecolor, xterm-256's own black and white without,
    /// and a palette's frame paint leaves both alone.
    #[test]
    fn the_qr_code_is_black_on_white_in_every_theme() {
        let themes = [
            ClientTheme::roadster(ThemePreference::Dark),
            ClientTheme::roadster(ThemePreference::Light),
            chosen("tokyo-night"),
            chosen("catppuccin-latte"),
        ];
        for (truecolor, ink, paper) in [
            (true, Color::Rgb(0, 0, 0), Color::Rgb(255, 255, 255)),
            (false, Color::Indexed(16), Color::Indexed(231)),
        ] {
            set_truecolor_for_test(truecolor);
            for theme in themes {
                install(theme);
                let style = qr_style();
                assert_eq!((style.fg, style.bg), (Some(ink), Some(paper)), "{theme:?} at truecolor={truecolor}");
                let mut buf = ratatui::buffer::Buffer::empty(ratatui::layout::Rect::new(0, 0, 1, 1));
                buf[(0, 0)].set_style(style);
                paint_frame(&mut buf);
                assert_eq!((buf[(0, 0)].fg, buf[(0, 0)].bg), (ink, paper), "{theme:?} frame paint");
            }
        }
        set_truecolor_for_test(true);
        uninstall_for_test();
    }

    /// The 256-color path for one palette: every token lands on an
    /// xterm-256 color (never one of the terminal's own 16), and every
    /// contrast pairing still meets its minimum after quantizing.
    fn quantized_meets_contrast(id: &str) {
        set_truecolor_for_test(false);
        install(chosen(id));
        let mut failures = Vec::new();
        for (name, color) in palette().tokens() {
            match color {
                Color::Indexed(i) if i >= 16 => {}
                other => failures.push(format!("{name} is {other:?}, not an xterm-256 index")),
            }
        }
        for ((name, s), (_, color)) in tokens().tokens().into_iter().zip(palette().tokens()) {
            let Color::Indexed(i) = color else { continue };
            if xterm256_rgb(i) != s.rgb {
                failures.push(format!("{name} {:?} isn't what index {i} shows", s.rgb));
            }
        }
        for x in tokens().pairings() {
            if x.ratio() < x.min {
                failures.push(format!("{}: {:.2} < {}", x.what, x.ratio(), x.min));
            }
        }
        let frame = installed().frame().expect("a palette paints its frame");
        for c in frame.terminal.ansi.iter().chain([&frame.canvas, &frame.foreground]) {
            assert!(matches!(c, Color::Indexed(i) if *i >= 16), "{id}: {c:?}");
        }
        assert!(!matches!(project_pulse_color(0.5), Color::Rgb(..)), "{id}: the pulse is quantized too");
        uninstall_for_test();
        assert!(failures.is_empty(), "{id} on a 256-color terminal:\n{}", failures.join("\n"));
    }

    macro_rules! quantized_contrast_tests {
        ($($name:ident => $id:literal,)*) => {
            mod on_256_colors {
                $(
                    #[test]
                    fn $name() {
                        super::quantized_meets_contrast($id);
                    }
                )*

                /// One test above per shipped palette.
                #[test]
                fn covers_every_palette() {
                    let tested = [$($id),*];
                    let shipped: Vec<&str> = shelbi_app::theme::catalog::PALETTES.iter().map(|p| p.id).collect();
                    assert_eq!(tested.len(), shipped.len());
                    for id in shipped {
                        assert!(tested.contains(&id), "no 256-color test for {id}");
                    }
                }
            }
        };
    }

    quantized_contrast_tests! {
        catppuccin => "catppuccin",
        catppuccin_latte => "catppuccin-latte",
        ethereal => "ethereal",
        everforest => "everforest",
        flexoki_light => "flexoki-light",
        gruvbox => "gruvbox",
        hackerman => "hackerman",
        jade_horse => "jade-horse",
        kanagawa => "kanagawa",
        last_horizon => "last-horizon",
        lumon => "lumon",
        lupine => "lupine",
        matte_black => "matte-black",
        miasma => "miasma",
        nord => "nord",
        retro_82 => "retro-82",
        rose_pine => "rose-pine",
        solitude => "solitude",
        starship => "starship",
        tokyo_night => "tokyo-night",
        vantablack => "vantablack",
        white => "white",
    }

    #[test]
    fn xterm_indexes_round_trip() {
        for i in 16..=255u8 {
            let c = xterm256_rgb(i);
            assert_eq!(rgb_to_xterm256(c.r, c.g, c.b), i, "index {i}");
        }
    }

    /// The Omarchy mode: an Omarchy switch installs the new palette on the
    /// next poll (a quarter second apart), while the TUI follows Omarchy
    /// (the setting, or the default); a chosen theme stays put.
    #[test]
    fn follow_omarchy_recolors_when_omarchy_switches() {
        let dir = std::env::temp_dir().join(format!("shelbi-tui-omarchy-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let switch = |id: &str| {
            std::fs::create_dir_all(dir.join("theme")).unwrap();
            let src = shelbi_app::theme::catalog::palette(id).unwrap().source;
            // A new file each time (Omarchy swaps the folder), so the stat
            // sees it even within one mtime tick.
            let next = dir.join("colors.next");
            std::fs::write(&next, src).unwrap();
            std::fs::rename(&next, dir.join("theme/colors.toml")).unwrap();
        };
        switch("tokyo-night");
        let start = Instant::now();
        let at = |ms: u64| start + std::time::Duration::from_millis(ms);
        let mut follow = OmarchyFollow::watching(Some(dir.clone()));
        install(ClientTheme::default());
        assert!(!follow.poll(at(0)), "nothing switched yet");

        switch("catppuccin-latte");
        assert!(!follow.poll(at(100)), "not a poll yet");
        assert!(follow.poll(at(300)), "recolored within a second");
        let latte = shelbi_app::theme::catalog::palette("catppuccin-latte").unwrap().theme();
        assert_eq!(tokens(), &latte);
        assert_eq!(appearance(), Appearance::Light);

        install(chosen("nord"));
        switch("everforest");
        assert!(!follow.poll(at(700)), "a chosen theme doesn't follow");
        assert_eq!(tokens(), &shelbi_app::theme::catalog::palette("nord").unwrap().theme());

        install(chosen("omarchy"));
        switch("gruvbox");
        assert!(follow.poll(at(1100)));
        assert_eq!(tokens(), &shelbi_app::theme::catalog::palette("gruvbox").unwrap().theme());
        uninstall_for_test();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn pulse_troughs_dim_and_peaks_full_green() {
        // phase 0 and 1.0 (wrap) sit at the trough; phase 0.5 at the peak.
        let trough = project_pulse_color(0.0);
        let peak = project_pulse_color(0.5);
        let wrap = project_pulse_color(1.0);
        assert_eq!(trough, wrap, "phase wraps cleanly at 1.0");
        match (trough, peak) {
            (Color::Rgb(0, lo, 0), Color::Rgb(0, hi, 0)) => {
                assert!(lo < hi, "peak green channel must exceed the trough");
                assert!(lo > 0, "trough stays a dim green, not fully black");
                assert!(hi >= 200, "peak reads as full green");
            }
            other => panic!("pulse must be a pure-green Rgb, got {other:?}"),
        }
    }

    #[test]
    fn pulse_is_symmetric_around_the_peak() {
        // The raised cosine is symmetric: a quarter before and after the peak
        // land on the same fill, so the breath in and out match.
        assert_eq!(project_pulse_color(0.25), project_pulse_color(0.75));
    }

    #[test]
    fn pulse_matches_the_pre_token_formula() {
        // The pulse used to be computed inline here; the shared lerp must land
        // on the same green channel at every phase.
        for i in 0..=100 {
            let phase = i as f32 / 100.0;
            let alpha = 0.5 - 0.5 * (phase.rem_euclid(1.0) * std::f32::consts::TAU).cos();
            let g = (45.0 + (220.0 - 45.0) * alpha).round().clamp(0.0, 255.0) as u8;
            assert_eq!(project_pulse_color(phase), Color::Rgb(0, g, 0), "phase {phase}");
        }
    }
}
