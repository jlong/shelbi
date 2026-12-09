//! A palette's terminal colors, as Omarchy lays them out.

use super::{Rgb, ThemeColors};

/// The 16 ANSI colors and the terminal's own defaults for a palette, by
/// Omarchy's mapping (`bin/omarchy-theme-color`, and its Alacritty and
/// Ghostty templates).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TerminalColors {
    /// The default text: `foreground`.
    pub foreground: Rgb,
    /// The default background: `background`.
    pub background: Rgb,
    /// The cursor: `bright_foreground`.
    pub cursor: Rgb,
    /// The text under a block cursor: `background`.
    pub cursor_text: Rgb,
    /// Selected text's background: `selection`.
    pub selection_background: Rgb,
    /// Selected text: `bright_foreground`.
    pub selection_foreground: Rgb,
    /// ANSI 0 to 15: background, red, green, yellow, blue, magenta, cyan,
    /// foreground; then muted and the bright hues, with bright white
    /// `bright_foreground`.
    pub ansi: [Rgb; 16],
}

impl TerminalColors {
    pub fn from_colors(c: &ThemeColors) -> Self {
        Self {
            foreground: c.foreground,
            background: c.background,
            cursor: c.bright_foreground,
            cursor_text: c.background,
            selection_background: c.selection,
            selection_foreground: c.bright_foreground,
            ansi: [
                c.background,
                c.red,
                c.green,
                c.yellow,
                c.blue,
                c.magenta,
                c.cyan,
                c.foreground,
                c.muted,
                c.bright_red,
                c.bright_green,
                c.bright_yellow,
                c.bright_blue,
                c.bright_magenta,
                c.bright_cyan,
                c.bright_foreground,
            ],
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::catalog;

    #[test]
    fn follows_omarchys_mapping() {
        let c = catalog::palette("tokyo-night").unwrap().colors();
        let t = TerminalColors::from_colors(&c);
        assert_eq!(t.background, c.background);
        assert_eq!(t.foreground, c.foreground);
        assert_eq!(t.cursor, c.bright_foreground);
        assert_eq!((t.selection_background, t.selection_foreground), (c.selection, c.bright_foreground));
        let expected = [
            c.background,
            c.red,
            c.green,
            c.yellow,
            c.blue,
            c.magenta,
            c.cyan,
            c.foreground,
            c.muted,
            c.bright_red,
            c.bright_green,
            c.bright_yellow,
            c.bright_blue,
            c.bright_magenta,
            c.bright_cyan,
            c.bright_foreground,
        ];
        assert_eq!(t.ansi, expected);
        assert_eq!(t.ansi[8], Rgb::hex(0x414868), "color8 is muted");
        assert_eq!(t.ansi[14], Rgb::hex(0x0db9d7), "color14 is bright_cyan");
    }

    /// The default text reads on the default background in every palette
    /// Shelbi ships (the ANSI hues are the palette's own, as its other
    /// terminals show them).
    #[test]
    fn every_palette_has_a_readable_terminal() {
        for p in catalog::PALETTES {
            let t = TerminalColors::from_colors(&p.colors());
            let ratio = t.foreground.contrast_ratio(t.background);
            assert!(ratio >= crate::theme::contrast::AA, "{}: {ratio:.2}", p.id);
        }
    }
}
