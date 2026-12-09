//! A palette in Omarchy's `colors.toml` shape, parsed.
//!
//! Every Omarchy theme names about two dozen colors: `background` and three
//! shades of it, `foreground` and three shades of it, `accent`, `selection`,
//! `muted`, the six ANSI hues and their bright versions, optionally `orange`
//! and `brown`, and `mode = "dark" | "light"`. The catalog's palettes
//! ([`super::catalog`]) and a user's active Omarchy theme
//! ([`super::omarchy`]) are both read here.

use super::{Appearance, Rgb};

/// The six meaning hues. A palette that leaves one out takes Roadster's
/// ([`Hues::roadster`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Hues {
    pub red: Rgb,
    pub yellow: Rgb,
    pub green: Rgb,
    pub cyan: Rgb,
    pub blue: Rgb,
    pub magenta: Rgb,
}

impl Hues {
    /// Roadster's hues in `mode`: the desktop palette's `ansi/*` colors and
    /// its danger text (`desktop/src/theme/palette.rs`, which a desktop test
    /// holds to these).
    pub const fn roadster(mode: Appearance) -> Self {
        match mode {
            Appearance::Dark => Self {
                red: Rgb::hex(0xff66ab),
                yellow: Rgb::hex(0xdbc300),
                green: Rgb::hex(0x5acd25),
                cyan: Rgb::hex(0x00a6b2),
                blue: Rgb::hex(0x5893d6),
                magenta: Rgb::hex(0xd259d7),
            },
            Appearance::Light => Self {
                red: Rgb::hex(0xb40041),
                yellow: Rgb::hex(0x8a5f04),
                green: Rgb::hex(0x1a7f37),
                cyan: Rgb::hex(0x0f766e),
                blue: Rgb::hex(0x2563c9),
                magenta: Rgb::hex(0xa21caf),
            },
        }
    }
}

/// The colors a `colors.toml` names. A palette that leaves one out gets it
/// derived from the others (see [`ThemeColors::parse`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ThemeColors {
    pub mode: Appearance,
    pub accent: Rgb,
    pub selection: Rgb,
    pub muted: Rgb,
    pub background: Rgb,
    pub dark_background: Rgb,
    pub darker_background: Rgb,
    pub lighter_background: Rgb,
    pub foreground: Rgb,
    pub dark_foreground: Rgb,
    pub light_foreground: Rgb,
    pub bright_foreground: Rgb,
    pub red: Rgb,
    pub yellow: Rgb,
    pub orange: Rgb,
    pub green: Rgb,
    pub cyan: Rgb,
    pub blue: Rgb,
    pub magenta: Rgb,
    pub brown: Rgb,
    pub bright_red: Rgb,
    pub bright_yellow: Rgb,
    pub bright_green: Rgb,
    pub bright_cyan: Rgb,
    pub bright_blue: Rgb,
    pub bright_magenta: Rgb,
}

impl ThemeColors {
    /// Read a `colors.toml`: `key = "#rrggbb"` lines (comments, blank lines
    /// and keys this doesn't use are skipped). `background`, `foreground`
    /// and `accent` are required; without them this isn't a theme. The rest
    /// fall back to what Omarchy's own templates would show: a missing
    /// `mode` is read from the background's luminance, a missing shade is
    /// the nearest one the theme has, a missing hue Roadster's, a missing
    /// bright hue the regular one. `orange` falls back to `yellow`, and
    /// `brown` to `orange` mixed half and half with black, as Omarchy's
    /// `omarchy-theme-color` does.
    pub fn parse(text: &str) -> Option<Self> {
        let mut values = std::collections::HashMap::new();
        let mut mode = None;
        for line in text.lines() {
            let line = line.trim();
            if line.starts_with('#') {
                continue;
            }
            let Some((key, value)) = line.split_once('=') else { continue };
            let Some(value) = quoted(value.trim()) else { continue };
            match key.trim() {
                "mode" => mode = Some(value.to_string()),
                key => {
                    if let Some(rgb) = hex(value) {
                        values.insert(key.to_string(), rgb);
                    }
                }
            }
        }
        let get = |k: &str| values.get(k).copied();
        let background = get("background")?;
        let foreground = get("foreground")?;
        let accent = get("accent")?;
        let mode = match mode.as_deref() {
            Some("light") => Appearance::Light,
            Some("dark") => Appearance::Dark,
            _ if background.relative_luminance() > 0.5 => Appearance::Light,
            _ => Appearance::Dark,
        };
        let roadster = Hues::roadster(mode);
        let dark_background = get("dark_background").unwrap_or(background);
        let darker_background = get("darker_background").unwrap_or(dark_background);
        let dark_foreground = get("dark_foreground").unwrap_or_else(|| background.lerp(foreground, 0.5));
        let red = get("red").unwrap_or(roadster.red);
        let yellow = get("yellow").unwrap_or(roadster.yellow);
        let green = get("green").unwrap_or(roadster.green);
        let cyan = get("cyan").unwrap_or(roadster.cyan);
        let blue = get("blue").unwrap_or(roadster.blue);
        let magenta = get("magenta").unwrap_or(roadster.magenta);
        let orange = get("orange").unwrap_or(yellow);
        Some(Self {
            mode,
            accent,
            selection: get("selection").unwrap_or_else(|| background.lerp(foreground, 0.2)),
            muted: get("muted").unwrap_or(dark_foreground),
            background,
            dark_background,
            darker_background,
            lighter_background: get("lighter_background").unwrap_or_else(|| background.lerp(foreground, 0.08)),
            foreground,
            dark_foreground,
            light_foreground: get("light_foreground").unwrap_or(foreground),
            bright_foreground: get("bright_foreground").unwrap_or(foreground),
            red,
            yellow,
            orange,
            green,
            cyan,
            blue,
            magenta,
            brown: get("brown").unwrap_or_else(|| orange.lerp(Rgb::hex(0x000000), 0.5)),
            bright_red: get("bright_red").unwrap_or(red),
            bright_yellow: get("bright_yellow").unwrap_or(yellow),
            bright_green: get("bright_green").unwrap_or(green),
            bright_cyan: get("bright_cyan").unwrap_or(cyan),
            bright_blue: get("bright_blue").unwrap_or(blue),
            bright_magenta: get("bright_magenta").unwrap_or(magenta),
        })
    }

    /// Every color as `(key, value)`, in `colors.toml`'s order: what a
    /// settings preview draws swatches from and the snapshots list.
    pub fn named(&self) -> [(&'static str, Rgb); 25] {
        let Self {
            mode: _,
            accent,
            selection,
            muted,
            background,
            dark_background,
            darker_background,
            lighter_background,
            foreground,
            dark_foreground,
            light_foreground,
            bright_foreground,
            red,
            yellow,
            orange,
            green,
            cyan,
            blue,
            magenta,
            brown,
            bright_red,
            bright_yellow,
            bright_green,
            bright_cyan,
            bright_blue,
            bright_magenta,
        } = *self;
        [
            ("accent", accent),
            ("selection", selection),
            ("muted", muted),
            ("background", background),
            ("dark_background", dark_background),
            ("darker_background", darker_background),
            ("lighter_background", lighter_background),
            ("foreground", foreground),
            ("dark_foreground", dark_foreground),
            ("light_foreground", light_foreground),
            ("bright_foreground", bright_foreground),
            ("red", red),
            ("yellow", yellow),
            ("orange", orange),
            ("green", green),
            ("cyan", cyan),
            ("blue", blue),
            ("magenta", magenta),
            ("brown", brown),
            ("bright_red", bright_red),
            ("bright_yellow", bright_yellow),
            ("bright_green", bright_green),
            ("bright_cyan", bright_cyan),
            ("bright_blue", bright_blue),
            ("bright_magenta", bright_magenta),
        ]
    }
}

/// A `"quoted"` TOML string's contents (anything after it, a comment, is
/// ignored).
fn quoted(value: &str) -> Option<&str> {
    let value = value.strip_prefix('"')?;
    Some(&value[..value.find('"')?])
}

/// `#rrggbb` (any case) as a color.
fn hex(value: &str) -> Option<Rgb> {
    let digits = value.strip_prefix('#')?;
    if digits.len() != 6 {
        return None;
    }
    u32::from_str_radix(digits, 16).ok().map(Rgb::hex)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::catalog;

    fn colors(id: &str) -> ThemeColors {
        catalog::palette(id).unwrap().colors()
    }

    #[test]
    fn parses_a_colors_toml() {
        let c = colors("tokyo-night");
        assert_eq!(c.mode, Appearance::Dark);
        assert_eq!(c.background, Rgb::hex(0x1a1b26));
        assert_eq!(c.accent, Rgb::hex(0x7aa2f7));
        assert_eq!(c.bright_magenta, Rgb::hex(0xbb9af7));
        assert_eq!(c.orange, Rgb::hex(0xeb927b));
        assert_eq!(c.brown, Rgb::hex(0x75493d));
        assert_eq!(colors("catppuccin-latte").mode, Appearance::Light);
        // Upper-case hex and a leading comment line.
        assert_eq!(colors("flexoki-light").background, Rgb::hex(0xfffcf0));
        assert_eq!(colors("jade-horse").background, Rgb::hex(0x142620));
    }

    #[test]
    fn a_partial_palette_derives_what_it_leaves_out() {
        let c = ThemeColors::parse("background = \"#ffffff\"\nforeground = \"#000000\"\naccent = \"#ff0000\"\n").unwrap();
        assert_eq!(c.mode, Appearance::Light, "a white background with no mode is light");
        assert_eq!(c.dark_background, c.background);
        assert_eq!(c.darker_background, c.background);
        assert_eq!(c.light_foreground, c.foreground);
        assert_eq!(c.bright_foreground, c.foreground);
        assert_eq!(c.dark_foreground, Rgb::hex(0x808080), "halfway from background to foreground");
        assert_eq!(c.muted, c.dark_foreground);
        let roadster = Hues::roadster(Appearance::Light);
        assert_eq!((c.red, c.blue), (roadster.red, roadster.blue), "missing hues are Roadster's");
        assert_eq!(c.bright_red, c.red);
        // Omarchy's fallbacks: orange is yellow, brown is orange half black.
        assert_eq!(c.orange, c.yellow);
        assert_eq!(c.brown, c.yellow.lerp(Rgb::hex(0x000000), 0.5));
        let dark = ThemeColors::parse("background = \"#101010\"\nforeground = \"#eeeeee\"\naccent = \"#ff0000\"\nyellow = \"#ffaa00\"\n").unwrap();
        assert_eq!(dark.mode, Appearance::Dark, "a dark background with no mode is dark");
        assert_eq!(dark.orange, Rgb::hex(0xffaa00));
        assert_eq!(dark.brown, Rgb::hex(0x805500));
        assert!(ThemeColors::parse("foreground = \"#000000\"\n").is_none());
        assert!(ThemeColors::parse("not a theme").is_none());
    }

    #[test]
    fn skips_comments_bad_values_and_trailing_comments() {
        let text = "# a comment\nmode = \"light\" # trailing\nbackground = \"#FFFFFF\"\nforeground = \"#000\"\n\
                    foreground = \"#111111\"\naccent = 'x'\naccent = \"#123456\" # ok\nred = \"#12345g\"\n";
        let c = ThemeColors::parse(text).unwrap();
        assert_eq!(c.mode, Appearance::Light);
        assert_eq!(c.foreground, Rgb::hex(0x111111), "a short hex is skipped");
        assert_eq!(c.accent, Rgb::hex(0x123456));
        assert_eq!(c.red, Hues::roadster(Appearance::Light).red, "a bad hex is skipped");
    }
}
