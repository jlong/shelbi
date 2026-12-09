//! Settings ▸ General ▸ Theme: a mode switcher over two galleries, one
//! card per theme, each with a small preview drawn from its palette, and the
//! keys and pointer that preview a theme live before it is kept.
//!
//! Each client paints one theme per mode ([`ClientTheme`]): the switcher
//! (Auto / Light / Dark, plus Omarchy where it runs: `crate::theme::resolve::modes`)
//! picks the mode, and the two sections ([`sections`]) pick each mode's
//! theme:
//!
//! 1. **Light mode theme**: Roadster Light, then the five light palettes.
//! 2. **Dark mode theme**: Roadster Dark, then the 17 dark palettes.
//!
//! Within a section the palettes are alphabetical by name. The section the
//! current mode paints is the active one; picking a card in the other only
//! moves its checkmark, since that mode isn't on screen.
//!
//! A card's [`Preview`] is a miniature Shelbi window drawn from colors only
//! (never Omarchy's `preview.png`, nor any image): a sidebar down its left
//! edge in the theme's sidebar color, with a few item lines and one item in
//! the selection color, and to its right the main area: a title line and a
//! body line in the foreground colors, a selection band, an accent chip and
//! five ANSI hues.
//!
//! [`Gallery`] is the toolkit-free state both clients drive: the keyboard's
//! cursor and the card being previewed. Hovering a card or arrowing to it
//! previews it ([`Gallery::hover`], [`Gallery::arrow`]): the client paints
//! its theme with that card in its section's slot ([`Gallery::shown`]), so a
//! card in the inactive section changes nothing on screen. Leaving the
//! gallery or Esc puts back the theme kept ([`Gallery::leave`],
//! [`Gallery::cancel`]); a click or Enter keeps it ([`Gallery::commit`]).
//! The client saves only what is committed.

use crate::theme::catalog::{self, PaletteTheme};
use crate::theme::{Appearance, ClientTheme, Rgb, Theme, ThemeChoice, ThemeColors};

/// What a card draws: a palette's colors, flattened to opaque sRGB.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Preview {
    /// The main area's surface.
    pub background: Rgb,
    /// The sidebar down the left edge: the color the real sidebar paints.
    pub sidebar: Rgb,
    /// The sidebar's item lines: its normal text.
    pub sidebar_item: Rgb,
    /// The title line: the palette's brightest text.
    pub title: Rgb,
    /// The body line: its normal text.
    pub body: Rgb,
    /// The accent chip.
    pub accent: Rgb,
    /// The selection band, and the sidebar's highlighted item.
    pub selection: Rgb,
    /// Five ANSI hues: red, yellow, green, blue, magenta.
    pub hues: [Rgb; 5],
}

impl Preview {
    /// A palette's preview, straight from its `colors.toml` keys (the
    /// sidebar as the role mapping paints it: `dark_background`, with the
    /// sidebar's text halfway between `dark_foreground` and `foreground`).
    pub fn from_colors(c: &ThemeColors) -> Preview {
        Preview {
            background: c.background,
            sidebar: c.dark_background,
            sidebar_item: c.dark_foreground.lerp(c.foreground, 0.5),
            title: c.bright_foreground,
            body: c.foreground,
            accent: c.accent,
            selection: c.selection,
            hues: [c.red, c.yellow, c.green, c.blue, c.magenta],
        }
    }

    /// A preview from the shared tokens a client paints (Roadster's card):
    /// `canvas` the main area, `background` the sidebar, `gray` its text.
    pub fn from_theme(t: &Theme) -> Preview {
        Preview {
            background: t.canvas.rgb,
            sidebar: t.background.rgb,
            sidebar_item: t.gray.rgb,
            title: t.white.rgb,
            body: t.foreground.rgb,
            accent: t.cyan.rgb,
            selection: t.selection.rgb,
            hues: [
                t.ansi_red.rgb,
                t.ansi_yellow.rgb,
                t.ansi_green.rgb,
                t.ansi_blue.rgb,
                t.ansi_magenta.rgb,
            ],
        }
    }
}

/// One card.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Card {
    /// The theme a click on it keeps for its section's mode.
    pub choice: ThemeChoice,
    /// Its name (`Roadster Light`, `Tokyo Night`).
    pub name: &'static str,
    pub preview: Preview,
}

/// One mode's gallery.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Section {
    /// The mode whose theme it picks.
    pub mode: Appearance,
    pub cards: Vec<Card>,
}

impl Section {
    /// Its heading (`Light mode theme`).
    pub fn title(&self) -> &'static str {
        section_title(self.mode)
    }
}

/// The sections, in the order Settings shows them.
pub const SECTION_ORDER: [Appearance; 2] = [Appearance::Light, Appearance::Dark];

/// A section's heading.
pub fn section_title(mode: Appearance) -> &'static str {
    match mode {
        Appearance::Light => "Light mode theme",
        Appearance::Dark => "Dark mode theme",
    }
}

/// A mode's word (`Light`, `Dark`).
pub fn mode_label(mode: Appearance) -> &'static str {
    match mode {
        Appearance::Dark => "Dark",
        Appearance::Light => "Light",
    }
}

/// Roadster's name in `mode`'s section.
pub fn roadster_name(mode: Appearance) -> &'static str {
    match mode {
        Appearance::Light => "Roadster Light",
        Appearance::Dark => "Roadster Dark",
    }
}

/// How a card in `mode`'s section names `choice`.
pub fn card_name(mode: Appearance, choice: ThemeChoice) -> &'static str {
    match choice {
        ThemeChoice::Roadster => roadster_name(mode),
        other => other.name(),
    }
}

/// `mode`'s palettes, alphabetical by name.
pub fn palettes(mode: Appearance) -> Vec<&'static PaletteTheme> {
    let mut palettes: Vec<_> = catalog::PALETTES.iter().filter(|p| p.mode == mode).collect();
    palettes.sort_by_key(|p| p.name.to_lowercase());
    palettes
}

/// How the mode switcher names Omarchy's active theme `id`: the catalog's
/// name for a theme Shelbi ships (`Tokyo Night`, `Rosé Pine Dawn`), else
/// the folder name in title case (`osaka-jade` reads `Osaka Jade`).
/// Ristretto, which Shelbi doesn't ship, still reads by its name.
pub fn omarchy_theme_name(id: &str) -> String {
    if let Some(p) = catalog::palette(id) {
        return p.name.to_string();
    }
    id.split(['-', '_'])
        .filter(|w| !w.is_empty())
        .map(|w| {
            let mut chars = w.chars();
            chars.next().map(|f| f.to_uppercase().chain(chars).collect::<String>()).unwrap_or_default()
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Both sections, light first: Roadster (previewed as `roadster` gives it,
/// the client's own palette in that mode), then that mode's palettes.
pub fn sections(roadster: impl Fn(Appearance) -> Preview) -> Vec<Section> {
    SECTION_ORDER
        .into_iter()
        .map(|mode| {
            let mut cards = vec![Card {
                choice: ThemeChoice::Roadster,
                name: roadster_name(mode),
                preview: roadster(mode),
            }];
            cards.extend(palettes(mode).into_iter().map(|p| Card {
                choice: ThemeChoice::Palette(p),
                name: p.name,
                preview: Preview::from_colors(&p.colors()),
            }));
            Section { mode, cards }
        })
        .collect()
}

/// A card: its section's mode and its theme.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CardId {
    pub mode: Appearance,
    pub choice: ThemeChoice,
}

impl CardId {
    pub fn new(mode: Appearance, choice: ThemeChoice) -> CardId {
        CardId { mode, choice }
    }

    /// `theme` with this card in its section's slot.
    pub fn apply(self, theme: ClientTheme) -> ClientTheme {
        theme.with_slot(self.mode, self.choice)
    }
}

/// Where the cursor starts: on the theme the painted section holds (`None`
/// while Omarchy paints: then light mode's).
pub fn start(theme: ClientTheme, section: Option<Appearance>) -> CardId {
    let mode = section.unwrap_or(SECTION_ORDER[0]);
    CardId::new(mode, theme.slot(mode))
}

/// An arrow key, in the gallery's grids.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Arrow {
    Left,
    Right,
    Up,
    Down,
}

/// How many cards of `card` width fit a row `width` wide with `gap`
/// between them: at least one.
pub fn columns(width: f32, card: f32, gap: f32) -> usize {
    if !(width.is_finite() && card > 0.0) {
        return 1;
    }
    (((width + gap) / (card + gap)).floor() as usize).max(1)
}

/// The galleries' keyboard cursor and live preview.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Gallery {
    /// Each section's mode and its cards' themes, in order.
    sections: Vec<(Appearance, Vec<ThemeChoice>)>,
    /// The card the keys are on: its section, then its place there.
    cursor: (usize, usize),
    /// The card painted in place of the one kept, while one is hovered or
    /// arrowed to.
    preview: Option<CardId>,
}

impl Gallery {
    /// A gallery over `sections` ([`sections`]), its cursor on `at`.
    pub fn new(sections: &[Section], at: CardId) -> Gallery {
        let mut g = Gallery {
            sections: sections
                .iter()
                .map(|s| (s.mode, s.cards.iter().map(|c| c.choice).collect()))
                .collect(),
            cursor: (0, 0),
            preview: None,
        };
        g.cursor = g.index(at).unwrap_or((0, 0));
        g
    }

    fn index(&self, id: CardId) -> Option<(usize, usize)> {
        let s = self.sections.iter().position(|(mode, _)| *mode == id.mode)?;
        let i = self.sections[s].1.iter().position(|c| *c == id.choice)?;
        Some((s, i))
    }

    fn id(&self, (s, i): (usize, usize)) -> Option<CardId> {
        let (mode, cards) = self.sections.get(s)?;
        cards.get(i).map(|choice| CardId::new(*mode, *choice))
    }

    /// Every card, section by section.
    pub fn cards(&self) -> Vec<CardId> {
        self.sections
            .iter()
            .flat_map(|(mode, cards)| cards.iter().map(|c| CardId::new(*mode, *c)))
            .collect()
    }

    /// The card the keys are on.
    pub fn cursor(&self) -> Option<CardId> {
        self.id(self.cursor)
    }

    /// The card being previewed, if any.
    pub fn preview(&self) -> Option<CardId> {
        self.preview
    }

    /// What the client paints: `kept` with the previewed card in its slot.
    pub fn shown(&self, kept: ClientTheme) -> ClientTheme {
        match self.preview {
            Some(id) => id.apply(kept),
            None => kept,
        }
    }

    /// The theme kept changed elsewhere (another window, a save): the
    /// cursor follows it unless a preview holds it.
    pub fn follow(&mut self, at: CardId) {
        if self.preview.is_none() {
            if let Some(i) = self.index(at) {
                self.cursor = i;
            }
        }
    }

    fn preview_at(&mut self, at: (usize, usize)) -> Option<CardId> {
        let id = self.id(at)?;
        self.cursor = at;
        if self.preview == Some(id) {
            return None;
        }
        self.preview = Some(id);
        Some(id)
    }

    /// The pointer moved onto `id`'s card: preview it. `Some` when the
    /// preview changed (the client repaints); `None` when it already shows,
    /// or isn't a card.
    pub fn hover(&mut self, id: CardId) -> Option<CardId> {
        let at = self.index(id)?;
        self.preview_at(at)
    }

    /// The pointer left the gallery (not just a card, so crossing the gap
    /// between two cards doesn't flash the theme kept): end the preview.
    /// Whether one ended (the client repaints).
    pub fn leave(&mut self) -> bool {
        self.preview.take().is_some()
    }

    /// An arrow key on grids `columns` wide: move the cursor and preview
    /// its card. Left and Right step one card, on into the next section at
    /// a section's end (stopping at the very ends); Up and Down a row, and
    /// past a section's top or bottom row into the next section's nearest
    /// row, in the same column where it has one. Down from a row above a
    /// shorter last one lands on the last card. `Some` when the preview
    /// changed.
    pub fn arrow(&mut self, arrow: Arrow, columns: usize) -> Option<CardId> {
        if self.sections.iter().all(|(_, cards)| cards.is_empty()) {
            return None;
        }
        let columns = columns.max(1);
        let (s, i) = self.cursor;
        let len = |s: usize| self.sections.get(s).map_or(0, |(_, c)| c.len());
        let last_row = |s: usize| len(s).saturating_sub(1) / columns;
        let next = match arrow {
            Arrow::Left if i > 0 => (s, i - 1),
            Arrow::Left => match (0..s).rev().find(|t| len(*t) > 0) {
                Some(t) => (t, len(t) - 1),
                None => (s, i),
            },
            Arrow::Right if i + 1 < len(s) => (s, i + 1),
            Arrow::Right => match (s + 1..self.sections.len()).find(|t| len(*t) > 0) {
                Some(t) => (t, 0),
                None => (s, i),
            },
            Arrow::Up if i >= columns => (s, i - columns),
            Arrow::Up => match (0..s).rev().find(|t| len(*t) > 0) {
                Some(t) => (t, (last_row(t) * columns + i % columns).min(len(t) - 1)),
                None => (s, i),
            },
            Arrow::Down if i + columns < len(s) => (s, i + columns),
            Arrow::Down if i / columns < last_row(s) => (s, len(s) - 1),
            Arrow::Down => match (s + 1..self.sections.len()).find(|t| len(*t) > 0) {
                Some(t) => (t, (i % columns).min(len(t) - 1)),
                None => (s, i),
            },
        };
        if next == (s, i) {
            // Against an edge: nothing moves, nothing starts previewing.
            return None;
        }
        self.preview_at(next)
    }

    /// Click or Enter: keep the card under the cursor (or the hovered one).
    /// The preview ends: what it showed is now kept.
    pub fn commit(&mut self) -> Option<CardId> {
        let kept = self.preview.take().or_else(|| self.cursor());
        if let Some(i) = kept.and_then(|c| self.index(c)) {
            self.cursor = i;
        }
        kept
    }

    /// Keep `id`, as a click on its card does.
    pub fn commit_card(&mut self, id: CardId) -> Option<CardId> {
        let at = self.index(id)?;
        self.cursor = at;
        self.preview = None;
        Some(id)
    }

    /// Esc: end the preview, the cursor back on `at` (the painted section's
    /// theme). Whether a preview ended (else Esc is the page's).
    pub fn cancel(&mut self, at: CardId) -> bool {
        let ended = self.leave();
        if let Some(i) = self.index(at) {
            self.cursor = i;
        }
        ended
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::ThemePreference;

    fn roadster(mode: Appearance) -> Preview {
        Preview::from_theme(&catalog::roadster(mode))
    }

    fn pal(id: &str) -> ThemeChoice {
        ThemeChoice::Palette(catalog::palette(id).unwrap())
    }

    fn light(id: &str) -> CardId {
        CardId::new(Appearance::Light, pal(id))
    }

    fn dark(id: &str) -> CardId {
        CardId::new(Appearance::Dark, pal(id))
    }

    #[test]
    fn light_then_dark_each_roadster_first_then_alphabetical() {
        let s = sections(roadster);
        assert_eq!(s.iter().map(Section::title).collect::<Vec<_>>(), ["Light mode theme", "Dark mode theme"]);
        assert_eq!((s[0].cards.len(), s[1].cards.len()), (6, 18), "Roadster and 5 light; Roadster and 17 dark");
        for section in &s {
            assert_eq!(section.cards[0].choice, ThemeChoice::Roadster);
            assert_eq!(section.cards[0].name, roadster_name(section.mode));
            assert_eq!(section.cards[0].preview, roadster(section.mode));
            assert!(section.cards[1..].iter().all(|c| c.choice.fits(section.mode) && c.choice != ThemeChoice::Roadster));
            let names: Vec<_> = section.cards[1..].iter().map(|c| c.name.to_lowercase()).collect();
            let mut sorted = names.clone();
            sorted.sort();
            assert_eq!(names, sorted, "alphabetical within a mode");
        }
        assert_eq!(s[0].cards[0].name, "Roadster Light");
        assert_eq!(s[1].cards[1].name, "Catppuccin Mocha");
        assert_eq!(s[0].cards.last().unwrap().name, "White");
        assert_eq!(card_name(Appearance::Dark, ThemeChoice::Roadster), "Roadster Dark");
    }

    /// A thumbnail is a miniature Shelbi window: a sidebar in the color the
    /// real sidebar paints, distinct from the main area's.
    #[test]
    fn a_preview_is_drawn_from_the_palette_with_its_sidebar() {
        let c = catalog::palette("catppuccin-latte").unwrap().colors();
        let p = Preview::from_colors(&c);
        let roles = crate::theme::derive(&c);
        assert_eq!(p.sidebar, roles.sidebar.rgb, "the real sidebar's color");
        assert_eq!(p.sidebar_item, roles.gray.rgb);
        assert_eq!(p.background, c.background);
        assert_eq!(p.title, c.bright_foreground);
        assert_eq!(p.body, c.foreground);
        assert_eq!(p.accent, c.accent);
        assert_eq!(p.selection, c.selection);
        assert_eq!(p.hues, [c.red, c.yellow, c.green, c.blue, c.magenta]);
        for section in sections(roadster) {
            for card in &section.cards {
                assert_ne!(card.preview.sidebar, card.preview.background, "{} has a sidebar that shows", card.name);
            }
        }
        let t = catalog::roadster(Appearance::Dark);
        let r = Preview::from_theme(&t);
        assert_eq!((r.sidebar, r.background, r.sidebar_item), (t.background.rgb, t.canvas.rgb, t.gray.rgb));
        assert_eq!(mode_label(Appearance::Light), "Light");
    }

    #[test]
    fn omarchy_names_read_as_names() {
        assert_eq!(omarchy_theme_name("rose-pine"), "Rosé Pine Dawn");
        assert_eq!(omarchy_theme_name("osaka-jade"), "Osaka Jade");
        assert_eq!(omarchy_theme_name("ristretto"), "Ristretto");
    }

    #[test]
    fn columns_fit_the_width() {
        assert_eq!(columns(800.0, 185.0, 20.0), 4);
        assert_eq!(columns(600.0, 185.0, 20.0), 3);
        assert_eq!(columns(10.0, 185.0, 20.0), 1);
        assert_eq!(columns(f32::NAN, 185.0, 20.0), 1);
    }

    fn gallery(at: CardId) -> Gallery {
        Gallery::new(&sections(roadster), at)
    }

    fn roadster_dark() -> CardId {
        CardId::new(Appearance::Dark, ThemeChoice::Roadster)
    }

    #[test]
    fn the_cursor_starts_on_the_painted_sections_theme() {
        let t = ClientTheme::roadster(ThemePreference::Light).with_slot(Appearance::Dark, pal("nord"));
        assert_eq!(start(t, Some(Appearance::Dark)), dark("nord"));
        assert_eq!(start(t, Some(Appearance::Light)), CardId::new(Appearance::Light, ThemeChoice::Roadster));
        assert_eq!(start(t, None).mode, Appearance::Light, "Omarchy paints: light mode's first");
        assert_eq!(gallery(dark("nord")).cursor(), Some(dark("nord")));
        assert_eq!(gallery(light("nord")).cursor(), gallery(light("white")).cards().first().copied(), "not a card");
    }

    #[test]
    fn hover_previews_in_its_slot_and_leaving_the_gallery_restores() {
        let kept = ClientTheme::roadster(ThemePreference::Dark);
        let mut g = gallery(roadster_dark());
        assert_eq!(g.hover(dark("nord")), Some(dark("nord")));
        assert_eq!(g.shown(kept), kept.with_slot(Appearance::Dark, pal("nord")));
        assert_eq!(g.hover(dark("nord")), None, "already showing");
        assert_eq!(g.hover(light("nord")), None, "not a card");
        assert_eq!(g.hover(light("white")), Some(light("white")));
        assert_eq!(g.shown(kept).light, pal("white"), "the light slot, not the painted one");
        assert!(g.leave());
        assert_eq!(g.shown(kept), kept);
        assert!(!g.leave(), "nothing to end");
    }

    #[test]
    fn arrows_walk_each_grid_and_cross_between_sections() {
        // Light: 6 cards (rows of 4: 4 + 2). Dark: 18 (4 rows of 4, then 2).
        let first_light = CardId::new(Appearance::Light, ThemeChoice::Roadster);
        let mut g = gallery(first_light);
        let cards = g.cards();
        assert_eq!(g.arrow(Arrow::Left, 4), None, "the very start");
        assert_eq!(g.arrow(Arrow::Up, 4), None, "the top row");
        assert_eq!(g.arrow(Arrow::Right, 4), Some(cards[1]));
        assert_eq!(g.arrow(Arrow::Down, 4), Some(cards[5]), "the light section's second row");
        assert_eq!(g.arrow(Arrow::Down, 4), Some(cards[6 + 1]), "into the dark section, same column");
        assert_eq!(g.arrow(Arrow::Up, 4), Some(cards[5]), "back up into the light section's last row");
        // Right off the light section's end goes on into the dark one.
        assert_eq!(g.arrow(Arrow::Right, 4), Some(cards[6]));
        assert_eq!(g.cursor(), Some(roadster_dark()));
        assert_eq!(g.arrow(Arrow::Left, 4), Some(cards[5]));
        // A column the light section's short last row lacks lands on its
        // last card going up; Down from a row above a shorter last one
        // lands on the last card.
        let mut g = gallery(cards[6 + 2]);
        assert_eq!(g.arrow(Arrow::Up, 4), Some(cards[5]), "column 3 above: the light section's last card");
        let mut g = gallery(CardId::new(Appearance::Light, cards[3].choice));
        assert_eq!(g.arrow(Arrow::Down, 4), Some(cards[5]), "the light section's last card");
        for _ in 0..10 {
            g.arrow(Arrow::Down, 4);
        }
        assert_eq!(g.cursor(), Some(*cards.last().unwrap()), "the very end");
        assert_eq!(g.arrow(Arrow::Down, 4), None);
        assert_eq!(g.arrow(Arrow::Right, 4), None);
        // One column (the TUI's list): Up and Down walk every card in order.
        let mut g = gallery(first_light);
        for want in &cards[1..] {
            assert_eq!(g.arrow(Arrow::Down, 1), Some(*want));
        }
        assert_eq!(g.arrow(Arrow::Down, 1), None);
    }

    #[test]
    fn enter_keeps_and_esc_cancels() {
        let mut g = gallery(roadster_dark());
        g.arrow(Arrow::Right, 4);
        let kept = g.commit().unwrap();
        assert_eq!(kept.mode, Appearance::Dark);
        assert_eq!(g.preview(), None, "kept, not previewed");

        g.arrow(Arrow::Right, 4);
        assert!(g.cancel(kept));
        assert_eq!(g.cursor(), Some(kept), "back on the theme kept");
        assert!(!g.cancel(kept), "nothing to cancel: Esc is the page's");

        assert_eq!(g.commit_card(light("white")), Some(light("white")));
        assert_eq!(g.cursor(), Some(light("white")));
        assert_eq!(g.commit_card(light("nord")), None);
        g.follow(dark("lumon"));
        assert_eq!(g.cursor(), Some(dark("lumon")));
        g.hover(dark("nord"));
        g.follow(dark("lumon"));
        assert_eq!(g.cursor(), Some(dark("nord")), "a preview holds the cursor");
    }
}
