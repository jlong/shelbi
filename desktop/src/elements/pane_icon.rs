//! The icon a pane's header and a shell's tab lead with: one of Shelbi's
//! Heroicons, or the mark of the program in front of a shell
//! ([`shelbi_app::panes::program`]).
//!
//! A program's mark is a glyph of the bundled Symbols Nerd Font Mono, its
//! outline served as an SVG ([`mark_svg`], by `crate::assets`) and drawn as a
//! Heroicon is. Not as text: gpui loads no font without an `m`, which a font of
//! symbols lacks, and naming it as a fallback could find a copy the user
//! installed. Each mark is centered on its own ink and fills as much of its
//! box as the Heroicons do, so they weigh the same and a name doesn't move when
//! one replaces the other.

use gpui::{prelude::*, AnyElement, Hsla, Pixels};

use crate::assets::{heroicon, program_mark, Icon, NERD_SYMBOLS};

/// How much of its box a mark's longer side fills.
const INK_SHARE: f32 = 0.8;

/// Where the marks are among the app's assets: `<codepoint in hex>.svg`.
const MARKS: &str = "icons/programs/";

/// The asset path of `glyph`'s mark.
pub fn mark_path(glyph: char) -> String {
    format!("{MARKS}{:x}.svg", glyph as u32)
}

/// The drawing at asset path `path`, when that is a program's mark.
pub fn mark_svg(path: &str) -> Option<String> {
    let code = path.strip_prefix(MARKS)?.strip_suffix(".svg")?;
    let glyph = char::from_u32(u32::from_str_radix(code, 16).ok()?)?;
    let face = ttf_parser::Face::parse(NERD_SYMBOLS, 0).ok()?;
    let mut pen = Pen(String::new());
    let ink = face.outline_glyph(face.glyph_index(glyph)?, &mut pen)?;
    let [left, right, bottom, top] = [ink.x_min, ink.x_max, ink.y_min, ink.y_max].map(f32::from);
    let side = (right - left).max(top - bottom) / INK_SHARE;
    // A font's y goes up, and `Pen` has turned it over.
    let (x, y) = ((left + right - side) / 2.0, (-top - bottom - side) / 2.0);
    Some(format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="{x} {y} {side} {side}"><path fill="currentColor" d="{}"/></svg>"#,
        pen.0
    ))
}

/// Writes a glyph's outline as SVG path data.
struct Pen(String);

impl Pen {
    fn add(&mut self, command: char, points: &[(f32, f32)]) {
        self.0.push(command);
        for (x, y) in points {
            self.0.push_str(&format!("{x} {} ", -y));
        }
    }
}

impl ttf_parser::OutlineBuilder for Pen {
    fn move_to(&mut self, x: f32, y: f32) {
        self.add('M', &[(x, y)]);
    }

    fn line_to(&mut self, x: f32, y: f32) {
        self.add('L', &[(x, y)]);
    }

    fn quad_to(&mut self, x1: f32, y1: f32, x: f32, y: f32) {
        self.add('Q', &[(x1, y1), (x, y)]);
    }

    fn curve_to(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, x: f32, y: f32) {
        self.add('C', &[(x1, y1), (x2, y2), (x, y)]);
    }

    fn close(&mut self) {
        self.add('Z', &[]);
    }
}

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
        let code = format!("{:x}", glyph as u32);
        program_mark(glyph, side)
            .debug_selector(move || format!("program-icon-{code}-{}", side.as_f32()))
            .text_color(color)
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
    use super::*;
    use gpui::AssetSource;
    use shelbi_app::panes::program::KNOWN;

    /// Every program's mark is drawn by the app's assets: its own ink, centered
    /// in its box and as large as it says.
    #[test]
    fn every_programs_mark_draws_centered_in_its_box() {
        const SIDE: u32 = 100;
        let mut drawn = std::collections::HashMap::new();
        for known in KNOWN {
            let Some(glyph) = known.glyph else { continue };
            let what = known.executables[0];
            let path = mark_path(glyph);
            let svg = crate::assets::Assets.load(&path).unwrap().unwrap_or_else(|| panic!("{what} has no mark"));
            let tree = resvg::usvg::Tree::from_data(&svg, &Default::default()).unwrap();
            let mut image = resvg::tiny_skia::Pixmap::new(SIDE, SIDE).unwrap();
            let scale = SIDE as f32 / tree.size().width();
            resvg::render(&tree, resvg::tiny_skia::Transform::from_scale(scale, scale), &mut image.as_mut());
            let inked: Vec<(u32, u32)> = (0..SIDE * SIDE)
                .map(|i| (i % SIDE, i / SIDE))
                .filter(|(x, y)| image.pixel(*x, *y).unwrap().alpha() > 127)
                .collect();
            let span = |of: fn(&(u32, u32)) -> u32| {
                let (low, high) = (inked.iter().map(of).min().unwrap(), inked.iter().map(of).max().unwrap() + 1);
                assert!((low + high).abs_diff(SIDE) <= 3, "{what} is off center: {low} to {high}");
                high - low
            };
            let longer = span(|p| p.0).max(span(|p| p.1));
            assert!(longer.abs_diff((SIDE as f32 * INK_SHARE) as u32) <= 3, "{what} is {longer} long");
            if let Some(same) = drawn.insert(image.data().to_vec(), glyph) {
                assert_eq!(same, glyph, "{what} looks like another program");
            }
        }
    }

    #[test]
    fn only_a_marks_path_is_a_mark() {
        for other in ["icons/checkbox/check.svg", "icons/programs/zz.svg", "icons/programs/6d.svg", "icons/programs/e62b"] {
            assert_eq!(mark_svg(other), None, "{other}");
        }
    }

    /// Each is the glyph its table says it is, by the font's own names: a new
    /// release of the font that moves one fails here.
    #[test]
    fn the_marks_are_the_glyphs_the_table_names() {
        let face = ttf_parser::Face::parse(NERD_SYMBOLS, 0).unwrap();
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
