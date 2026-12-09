//! The TUI's colors: the shared tokens ([`shelbi_app::theme`]) as ratatui
//! colors.
//!
//! The theme is chosen at startup from the TUI's own keys in
//! `~/.shelbi/config.yaml` (`tui.theme` / `tui.appearance`,
//! [`install_from_config`]) and changes live when Settings ▸ General saves a
//! new one ([`install`] again); every surface reads it through [`palette`]
//! (`palette().gray`, `palette().selection`, ...) as it draws, never a color
//! literal or a color kept from an earlier frame, so the next frame paints
//! everything in the new theme. Roadster's `auto` is dark here, because a
//! terminal doesn't report its appearance.
//!
//! The setting is resolved by the shared resolver
//! ([`shelbi_app::theme::resolve`]), as the desktop's is. Until the TUI
//! paints palettes (`themes-tui`), a theme other than Roadster (Omarchy's,
//! or a catalog palette) paints Roadster in that theme's mode.
//!
//! A token with a terminal palette slot ([`Swatch::term`]) converts to that
//! slot (`Color::DarkGray`, `Color::Indexed(236)`), so the dark theme paints
//! exactly what the TUI always has and follows the user's terminal colors.

use std::cell::Cell;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::LazyLock;

use ratatui::style::Color;
use shelbi_app::theme::{resolve, Ansi, Appearance, ClientTheme, Environment, Swatch, TermColor, Theme, ThemeClient};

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
    if appearance() == Appearance::Light {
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

static DARK_TOKENS: LazyLock<Theme> = LazyLock::new(Theme::dark);
static LIGHT_TOKENS: LazyLock<Theme> = LazyLock::new(Theme::light);
static DARK: LazyLock<Palette> = LazyLock::new(|| DARK_TOKENS.map(to_color));
static LIGHT: LazyLock<Palette> = LazyLock::new(|| LIGHT_TOKENS.map(to_color));

/// The appearance in effect: [`DARK_SET`] or [`LIGHT_SET`]; unset (tests, or
/// before startup) is dark.
static INSTALLED: AtomicU8 = AtomicU8::new(UNSET);
const UNSET: u8 = 0;
#[cfg_attr(test, allow(dead_code))]
const DARK_SET: u8 = 1;
const LIGHT_SET: u8 = 2;

thread_local! {
    /// A per-thread override, so a test can render one surface in light
    /// without touching the process-wide choice other tests read.
    static OVERRIDE: Cell<Option<Appearance>> = const { Cell::new(None) };
    /// What [`install`] chose, in a test: per thread, so one test's theme
    /// change doesn't repaint another's.
    #[cfg(test)]
    static TEST_INSTALLED: Cell<Option<Appearance>> = const { Cell::new(None) };
}

/// The machine the TUI resolves its theme against: Omarchy's active theme,
/// and no system appearance (a terminal can't report one, so Roadster's
/// `auto` resolves to dark). Tests never read the machine's Omarchy theme.
fn environment() -> Environment {
    if cfg!(test) {
        Environment::default()
    } else {
        Environment::current(None)
    }
}

/// Choose the theme from the TUI's theme setting, for every surface from
/// the next frame on (at startup, and again when Settings saves a new one).
/// Returns the appearance it resolved to.
pub fn install(theme: ClientTheme) -> Appearance {
    let appearance = resolve::resolve(theme, &environment()).paint.appearance();
    #[cfg(test)]
    TEST_INSTALLED.with(|t| t.set(Some(appearance)));
    #[cfg(not(test))]
    INSTALLED.store(
        match appearance {
            Appearance::Dark => DARK_SET,
            Appearance::Light => LIGHT_SET,
        },
        Ordering::Relaxed,
    );
    appearance
}

/// [`install`] from the TUI's keys in `~/.shelbi/config.yaml` (or the
/// legacy shared `theme:` the config upgrade hasn't moved yet). A missing
/// config is a new install's (Roadster dark off Omarchy); an unreadable one
/// takes the default theme.
pub fn install_from_config() -> Appearance {
    let theme = shelbi_state::load_user_config()
        .map(|c| ClientTheme::from_config(&c, ThemeClient::Tui).0)
        .unwrap_or_default();
    install(theme)
}

/// The appearance every surface draws in now.
pub fn appearance() -> Appearance {
    if let Some(a) = OVERRIDE.with(Cell::get) {
        return a;
    }
    #[cfg(test)]
    if let Some(a) = TEST_INSTALLED.with(Cell::get) {
        return a;
    }
    match INSTALLED.load(Ordering::Relaxed) {
        LIGHT_SET => Appearance::Light,
        _ => Appearance::Dark,
    }
}

/// Forget this thread's [`install`] (a test that installed a theme puts the
/// default back).
#[cfg(test)]
pub(crate) fn uninstall_for_test() {
    TEST_INSTALLED.with(|t| t.set(None));
}

/// The resolved theme's colors.
pub fn palette() -> &'static Palette {
    match appearance() {
        Appearance::Dark => &DARK,
        Appearance::Light => &LIGHT,
    }
}

/// The resolved theme's tokens (exact values), for the colors the TUI
/// computes rather than reads (the project pulse).
pub fn tokens() -> &'static Theme {
    match appearance() {
        Appearance::Dark => &DARK_TOKENS,
        Appearance::Light => &LIGHT_TOKENS,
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

    let light = &*LIGHT_TOKENS;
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
    let rgb = tokens().project_pulse(phase);
    Color::Rgb(rgb.r, rgb.g, rgb.b)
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
        for x in buf.area.left()..buf.area.right() {
            let cell = &buf[(x, y)];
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
        assert_eq!(palette(), &*DARK);
        with_appearance(Appearance::Light, || {
            assert_eq!(palette(), &*LIGHT);
            // Another thread still sees the process-wide (dark) choice.
            let other = std::thread::spawn(|| palette() == &*DARK).join().unwrap();
            assert!(other);
        });
        assert_eq!(palette(), &*DARK, "override restored");
    }

    #[test]
    fn install_switches_the_palette_and_auto_is_dark() {
        use shelbi_app::theme::ThemePreference;
        let roadster = ClientTheme::roadster;
        assert_eq!(install(roadster(ThemePreference::Light)), Appearance::Light);
        assert_eq!(palette(), &*LIGHT, "the next draw paints light");
        assert_eq!(install(roadster(ThemePreference::Auto)), Appearance::Dark, "a terminal can't report its appearance");
        assert_eq!(palette(), &*DARK);
        install(roadster(ThemePreference::Light));
        assert_eq!(install(roadster(ThemePreference::Dark)), Appearance::Dark, "not first-call-wins any more");
        uninstall_for_test();
    }

    /// Until the TUI paints palettes, another theme paints Roadster in its
    /// mode; `omarchy` off Omarchy and an unknown id fall back to Roadster.
    #[test]
    fn install_resolves_through_the_shared_resolver() {
        use shelbi_app::theme::{ThemeChoice, ThemePreference};
        let theme = |id: &str, appearance| ClientTheme {
            choice: ThemeChoice::parse(id),
            appearance,
        };
        assert_eq!(install(theme("catppuccin-latte", ThemePreference::Dark)), Appearance::Light);
        assert_eq!(install(theme("tokyo-night", ThemePreference::Light)), Appearance::Dark);
        assert_eq!(install(theme("omarchy", ThemePreference::Light)), Appearance::Light, "no Omarchy here");
        assert_eq!(install(theme("ristretto", ThemePreference::Light)), Appearance::Light, "the default: Roadster");
        uninstall_for_test();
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
