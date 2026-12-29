//! The icon a pane's header and a shell's tab lead with: one of Shelbi's
//! Heroicons, or the mark of the program in front of a shell
//! ([`shelbi_app::panes::program`]).
//!
//! A program's mark is a glyph of the bundled Symbols Nerd Font Mono, drawn as
//! text in that face by name, so nothing the user installed or picked for the
//! terminal changes it. Each glyph is one em wide and fills it, where a
//! Heroicon has a margin inside its box, so a mark is drawn smaller than the
//! box it takes: it then weighs the same as the icons beside it, and a name
//! doesn't move when one replaces the other.

use gpui::{div, prelude::*, px, AnyElement, Hsla, Pixels};

use crate::assets::{heroicon, Icon};
use crate::elements::terminal::metrics::SYMBOLS_FAMILY;

/// How much of its box a program's mark fills.
const GLYPH_SHARE: f32 = 0.85;

/// A pane's icon.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PaneIcon {
    Hero(Icon),
    /// A program's glyph in Symbols Nerd Font Mono.
    Program(char),
}

impl From<Icon> for PaneIcon {
    fn from(icon: Icon) -> Self {
        PaneIcon::Hero(icon)
    }
}

impl PaneIcon {
    /// `glyph`'s mark, or `icon` for a program without one.
    pub fn of(glyph: Option<char>, icon: Icon) -> PaneIcon {
        glyph.map_or(PaneIcon::Hero(icon), PaneIcon::Program)
    }

    /// The icon in `color`, in a box `side` wide and high (a Heroicon is at
    /// its own size, which is its surface's).
    pub fn draw(self, side: Pixels, color: Hsla) -> AnyElement {
        let glyph = match self {
            PaneIcon::Hero(icon) => return heroicon(icon).flex_none().text_color(color).into_any_element(),
            PaneIcon::Program(glyph) => glyph,
        };
        let size = px((side.as_f32() * GLYPH_SHARE).round());
        div()
            .debug_selector(move || format!("program-icon-{:x}-{}", glyph as u32, side.as_f32()))
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .size(side)
            .font_family(SYMBOLS_FAMILY)
            .text_size(size)
            .line_height(size)
            .text_color(color)
            .child(glyph.to_string())
            .into_any_element()
    }

    /// The Heroicon's name, or the glyph itself.
    #[cfg(test)]
    pub fn says(self) -> String {
        match self {
            PaneIcon::Hero(icon) => icon.name().to_string(),
            PaneIcon::Program(glyph) => glyph.to_string(),
        }
    }
}

#[cfg(test)]
mod tests {
    use shelbi_app::panes::program::KNOWN;

    /// Every program's glyph is in the bundled font, the one its table's
    /// comment names, and draws something.
    #[test]
    fn the_bundled_font_draws_every_programs_mark() {
        let font = include_bytes!("../../assets/fonts/nerd-symbols/SymbolsNerdFontMono-Regular.ttf");
        let face = ttf_parser::Face::parse(font, 0).unwrap();
        for known in KNOWN {
            let Some(glyph) = known.glyph else { continue };
            let what = format!("{} (U+{:X})", known.executables[0], glyph as u32);
            let id = face.glyph_index(glyph).unwrap_or_else(|| panic!("{what} isn't in the font"));
            let ink = face.glyph_bounding_box(id).unwrap_or_else(|| panic!("{what} draws nothing"));
            assert!(ink.width() > 0 && ink.height() > 0, "{what} draws nothing");
            assert_eq!(face.glyph_hor_advance(id), Some(face.units_per_em()), "{what} is one em wide");
        }
    }

    /// Each is the glyph its table says it is, by the font's own names: a new
    /// release of the font that moves one fails here.
    #[test]
    fn the_marks_are_the_glyphs_the_table_names() {
        let font = include_bytes!("../../assets/fonts/nerd-symbols/SymbolsNerdFontMono-Regular.ttf");
        let face = ttf_parser::Face::parse(font, 0).unwrap();
        let table = include_str!("../../../crates/shelbi-app/src/panes/program.rs");
        let named: Vec<(&str, &str)> = table
            .lines()
            .filter_map(|line| line.split_once("'\\u{")?.1.split_once("}'),"))
            .filter_map(|(code, rest)| Some((code, rest.split_once("// ")?.1.trim())))
            .collect();
        assert_eq!(named.len(), KNOWN.iter().filter(|k| k.glyph.is_some()).count(), "one a line, each with its name");
        for (code, name) in named {
            let glyph = char::from_u32(u32::from_str_radix(code, 16).unwrap()).unwrap();
            let id = face.glyph_index(glyph).unwrap();
            assert_eq!(face.glyph_name(id), Some(name), "U+{code}");
        }
    }
}
