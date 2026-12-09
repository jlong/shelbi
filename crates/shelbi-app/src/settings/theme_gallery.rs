//! Settings ▸ General ▸ Theme as a gallery: one card per theme, each with a
//! small preview drawn from its palette, and the keys and pointer that
//! preview a theme live before it is kept.
//!
//! The order ([`cards`]):
//!
//! 1. **Roadster**, Shelbi's own, whose card carries its Light / Dark / Auto
//!    control (the client draws that; this module only places the card).
//! 2. **Follow Omarchy**, only where Omarchy's active theme reads as a
//!    palette. Its card names that theme ([`omarchy_theme_name`]) and
//!    previews its colors.
//! 3. The 22 palettes Shelbi ships, **dark ones first, then light**, each
//!    group alphabetical by name ([`palette_order`]), so the long dark run
//!    reads as one scannable list and the five light themes sit together.
//!
//! A card's [`Preview`] is drawn from colors only (never Omarchy's
//! `preview.png`, nor any image): the background, a title line and a body
//! line in the foreground colors, an accent chip, a selection band and five
//! ANSI hues.
//!
//! [`Gallery`] is the toolkit-free state both clients drive: the keyboard's
//! cursor and the theme being previewed. Hovering a card or arrowing to it
//! previews it ([`Gallery::hover`], [`Gallery::arrow`]); leaving the gallery
//! or Esc puts back the theme in effect ([`Gallery::leave`],
//! [`Gallery::cancel`]); a click or Enter keeps it ([`Gallery::commit`]).
//! The client paints [`Gallery::shown`] and saves only what is committed.

use crate::theme::catalog::{self, PaletteTheme};
use crate::theme::{Appearance, Rgb, ThemeChoice, ThemeColors};

/// What a card draws: a palette's colors, flattened to opaque sRGB.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Preview {
    /// The card's surface.
    pub background: Rgb,
    /// The title line: the palette's brightest text.
    pub title: Rgb,
    /// The body line: its normal text.
    pub body: Rgb,
    /// The accent chip.
    pub accent: Rgb,
    /// The selection band.
    pub selection: Rgb,
    /// Five ANSI hues: red, yellow, green, blue, magenta.
    pub hues: [Rgb; 5],
}

impl Preview {
    /// A palette's preview, straight from its `colors.toml` keys.
    pub fn from_colors(c: &ThemeColors) -> Preview {
        Preview {
            background: c.background,
            title: c.bright_foreground,
            body: c.foreground,
            accent: c.accent,
            selection: c.selection,
            hues: [c.red, c.yellow, c.green, c.blue, c.magenta],
        }
    }
}

/// One card.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Card {
    /// The theme a click on it keeps.
    pub choice: ThemeChoice,
    /// Its name (`Roadster`, `Follow Omarchy`, `Tokyo Night`).
    pub name: &'static str,
    /// A second line under the name: Follow Omarchy's active theme.
    pub detail: Option<String>,
    /// Its Light / Dark badge. `None` for Roadster, whose card carries its
    /// own Light / Dark / Auto control instead.
    pub mode: Option<Appearance>,
    pub preview: Preview,
}

/// The badge's word for a mode.
pub fn mode_label(mode: Appearance) -> &'static str {
    match mode {
        Appearance::Dark => "Dark",
        Appearance::Light => "Light",
    }
}

/// Omarchy's active theme, as Follow Omarchy's card shows it.
#[derive(Debug, Clone, Copy)]
pub struct OmarchyCard<'a> {
    pub colors: &'a ThemeColors,
    /// Its folder name (`tokyo-night`), when known.
    pub id: Option<&'a str>,
}

/// The palettes in the gallery's order: dark first, then light, each
/// alphabetical by name.
pub fn palette_order() -> Vec<&'static PaletteTheme> {
    let mut palettes: Vec<_> = catalog::PALETTES.iter().collect();
    palettes.sort_by_key(|p| (p.mode != Appearance::Dark, p.name.to_lowercase()));
    palettes
}

/// How Follow Omarchy's card names Omarchy's active theme `id`: the
/// catalog's name for a theme Shelbi ships (`Tokyo Night`, `Rosé Pine
/// Dawn`), else the folder name in title case (`osaka-jade` reads `Osaka
/// Jade`). Ristretto, which Shelbi doesn't ship, still reads by its name.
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

/// Every card, in order: Roadster (previewed as `roadster`, the client's
/// own palette in the mode it shows now), Follow Omarchy where `omarchy` is
/// present, then the palettes ([`palette_order`]).
pub fn cards(roadster: Preview, omarchy: Option<OmarchyCard>) -> Vec<Card> {
    let mut out = vec![Card {
        choice: ThemeChoice::Roadster,
        name: ThemeChoice::Roadster.name(),
        detail: None,
        mode: None,
        preview: roadster,
    }];
    if let Some(active) = omarchy {
        out.push(Card {
            choice: ThemeChoice::Omarchy,
            name: ThemeChoice::Omarchy.name(),
            detail: active.id.filter(|id| !id.trim().is_empty()).map(omarchy_theme_name),
            mode: Some(active.colors.mode),
            preview: Preview::from_colors(active.colors),
        });
    }
    out.extend(palette_order().into_iter().map(|p| Card {
        choice: ThemeChoice::Palette(p),
        name: p.name,
        detail: None,
        mode: Some(p.mode),
        preview: Preview::from_colors(&p.colors()),
    }));
    out
}

/// An arrow key, in the gallery's grid.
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

/// The gallery's keyboard cursor and live preview.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Gallery {
    /// The cards' themes, in order.
    choices: Vec<ThemeChoice>,
    /// The card the keys are on.
    cursor: usize,
    /// The theme painted in place of the one in effect, while one is
    /// hovered or arrowed to.
    preview: Option<ThemeChoice>,
}

impl Gallery {
    /// A gallery over `choices` (the [`cards`]' order), its cursor on
    /// `applied`, the theme in effect.
    pub fn new(choices: Vec<ThemeChoice>, applied: ThemeChoice) -> Gallery {
        let mut g = Gallery {
            choices,
            cursor: 0,
            preview: None,
        };
        g.cursor = g.index(applied).unwrap_or(0);
        g
    }

    /// The cards changed (Omarchy came or went): keep the cursor on the
    /// same theme where it's still listed, else on `applied`. A preview of
    /// a theme no longer listed ends.
    pub fn set_choices(&mut self, choices: Vec<ThemeChoice>, applied: ThemeChoice) {
        let at = self.choices.get(self.cursor).copied();
        self.choices = choices;
        if self.preview.is_some_and(|p| self.index(p).is_none()) {
            self.preview = None;
        }
        self.cursor = at
            .and_then(|c| self.index(c))
            .or_else(|| self.index(applied))
            .unwrap_or(0);
    }

    fn index(&self, choice: ThemeChoice) -> Option<usize> {
        self.choices.iter().position(|c| *c == choice)
    }

    /// The cards' themes, in order.
    pub fn choices(&self) -> &[ThemeChoice] {
        &self.choices
    }

    /// The card the keys are on.
    pub fn cursor(&self) -> Option<ThemeChoice> {
        self.choices.get(self.cursor).copied()
    }

    /// The theme being previewed, if any.
    pub fn preview(&self) -> Option<ThemeChoice> {
        self.preview
    }

    /// What the client paints: the preview, else `applied`.
    pub fn shown(&self, applied: ThemeChoice) -> ThemeChoice {
        self.preview.unwrap_or(applied)
    }

    /// The theme in effect changed elsewhere (another window, a save): the
    /// cursor follows it unless a preview holds it.
    pub fn follow(&mut self, applied: ThemeChoice) {
        if self.preview.is_none() {
            if let Some(i) = self.index(applied) {
                self.cursor = i;
            }
        }
    }

    fn preview_at(&mut self, at: usize) -> Option<ThemeChoice> {
        let choice = *self.choices.get(at)?;
        self.cursor = at;
        if self.preview == Some(choice) {
            return None;
        }
        self.preview = Some(choice);
        Some(choice)
    }

    /// The pointer moved onto `choice`'s card: preview it. `Some` when the
    /// preview changed (the client repaints); `None` when it already shows,
    /// or isn't a card.
    pub fn hover(&mut self, choice: ThemeChoice) -> Option<ThemeChoice> {
        let at = self.index(choice)?;
        self.preview_at(at)
    }

    /// The pointer left the gallery (not just a card, so crossing the gap
    /// between two cards doesn't flash the theme in effect): end the
    /// preview. Whether one ended (the client repaints).
    pub fn leave(&mut self) -> bool {
        self.preview.take().is_some()
    }

    /// An arrow key on a grid `columns` wide: move the cursor and preview
    /// its card. Left and Right step one card (stopping at the ends), Up and
    /// Down a row; Down from a row above a shorter last one lands on the
    /// last card. `Some` when the preview changed.
    pub fn arrow(&mut self, arrow: Arrow, columns: usize) -> Option<ThemeChoice> {
        let len = self.choices.len();
        if len == 0 {
            return None;
        }
        let columns = columns.max(1);
        let at = self.cursor.min(len - 1);
        let next = match arrow {
            Arrow::Left => at.saturating_sub(1),
            Arrow::Right => (at + 1).min(len - 1),
            Arrow::Up => at.checked_sub(columns).unwrap_or(at),
            Arrow::Down if at + columns < len => at + columns,
            Arrow::Down if at / columns < (len - 1) / columns => len - 1,
            Arrow::Down => at,
        };
        if next == at {
            // Against an edge: nothing moves, nothing starts previewing.
            return None;
        }
        self.preview_at(next)
    }

    /// Click or Enter: keep the card under the cursor (or the hovered one).
    /// The preview ends: what it showed is now the theme in effect.
    pub fn commit(&mut self) -> Option<ThemeChoice> {
        let kept = self.preview.take().or_else(|| self.cursor());
        if let Some(i) = kept.and_then(|c| self.index(c)) {
            self.cursor = i;
        }
        kept
    }

    /// Keep `choice`, as a click on its card does.
    pub fn commit_choice(&mut self, choice: ThemeChoice) -> Option<ThemeChoice> {
        let at = self.index(choice)?;
        self.cursor = at;
        self.preview = None;
        Some(choice)
    }

    /// Esc: end the preview, the cursor back on `applied`. Whether a
    /// preview ended (else Esc is the page's).
    pub fn cancel(&mut self, applied: ThemeChoice) -> bool {
        let ended = self.leave();
        if let Some(i) = self.index(applied) {
            self.cursor = i;
        }
        ended
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn roadster() -> Preview {
        Preview::from_colors(&catalog::palette("tokyo-night").unwrap().colors())
    }

    fn pal(id: &str) -> ThemeChoice {
        ThemeChoice::Palette(catalog::palette(id).unwrap())
    }

    #[test]
    fn roadster_comes_first_then_omarchy_then_dark_and_light_alphabetical() {
        let off = cards(roadster(), None);
        assert_eq!(off.len(), 23, "Roadster and the 22");
        assert_eq!(off[0].choice, ThemeChoice::Roadster);
        assert_eq!(off[0].mode, None, "Roadster has its own control");
        assert!(off.iter().all(|c| c.choice != ThemeChoice::Omarchy), "only on Omarchy");
        let modes: Vec<_> = off[1..].iter().map(|c| c.mode.unwrap()).collect();
        let first_light = modes.iter().position(|m| *m == Appearance::Light).unwrap();
        assert!(modes[..first_light].iter().all(|m| *m == Appearance::Dark));
        assert!(modes[first_light..].iter().all(|m| *m == Appearance::Light), "dark first, then light");
        assert_eq!(modes.len() - first_light, 5, "five light themes");
        for group in [&off[1..=first_light], &off[first_light + 1..]] {
            let names: Vec<_> = group.iter().map(|c| c.name.to_lowercase()).collect();
            let mut sorted = names.clone();
            sorted.sort();
            assert_eq!(names, sorted, "alphabetical within a mode");
        }
        assert_eq!(off[1].name, "Catppuccin Mocha");
        assert_eq!(off.last().unwrap().name, "White");

        let tokyo = catalog::palette("tokyo-night").unwrap().colors();
        let on = cards(
            roadster(),
            Some(OmarchyCard {
                colors: &tokyo,
                id: Some("tokyo-night"),
            }),
        );
        assert_eq!(on.len(), 24);
        assert_eq!(on[1].choice, ThemeChoice::Omarchy);
        assert_eq!(on[1].name, "Follow Omarchy");
        assert_eq!(on[1].detail.as_deref(), Some("Tokyo Night"), "names the active theme");
        assert_eq!(on[1].mode, Some(Appearance::Dark));
        assert_eq!(on[1].preview, Preview::from_colors(&tokyo));
    }

    #[test]
    fn a_preview_is_drawn_from_the_palette() {
        let latte = catalog::palette("catppuccin-latte").unwrap().colors();
        let p = Preview::from_colors(&latte);
        assert_eq!(p.background, latte.background);
        assert_eq!(p.title, latte.bright_foreground);
        assert_eq!(p.body, latte.foreground);
        assert_eq!(p.accent, latte.accent);
        assert_eq!(p.selection, latte.selection);
        assert_eq!(p.hues, [latte.red, latte.yellow, latte.green, latte.blue, latte.magenta]);
        assert_eq!(mode_label(Appearance::Light), "Light");
    }

    #[test]
    fn omarchy_names_read_as_names() {
        assert_eq!(omarchy_theme_name("rose-pine"), "Rosé Pine Dawn");
        assert_eq!(omarchy_theme_name("osaka-jade"), "Osaka Jade");
        assert_eq!(omarchy_theme_name("ristretto"), "Ristretto");
        let tokyo = catalog::palette("tokyo-night").unwrap().colors();
        let blank = cards(roadster(), Some(OmarchyCard { colors: &tokyo, id: Some(" ") }));
        assert_eq!(blank[1].detail, None);
    }

    #[test]
    fn columns_fit_the_width() {
        assert_eq!(columns(800.0, 185.0, 20.0), 4);
        assert_eq!(columns(600.0, 185.0, 20.0), 3);
        assert_eq!(columns(10.0, 185.0, 20.0), 1);
        assert_eq!(columns(f32::NAN, 185.0, 20.0), 1);
    }

    fn gallery() -> Gallery {
        let choices = cards(roadster(), None).into_iter().map(|c| c.choice).collect();
        Gallery::new(choices, ThemeChoice::Roadster)
    }

    #[test]
    fn hover_previews_and_leaving_the_gallery_restores() {
        let mut g = gallery();
        assert_eq!(g.cursor(), Some(ThemeChoice::Roadster));
        assert_eq!(g.hover(pal("nord")), Some(pal("nord")));
        assert_eq!(g.shown(ThemeChoice::Roadster), pal("nord"));
        assert_eq!(g.hover(pal("nord")), None, "already showing");
        assert_eq!(g.hover(ThemeChoice::Omarchy), None, "no card off Omarchy");
        assert_eq!(g.hover(pal("kanagawa")), Some(pal("kanagawa")));
        assert!(g.leave());
        assert_eq!(g.shown(ThemeChoice::Roadster), ThemeChoice::Roadster);
        assert!(!g.leave(), "nothing to end");
    }

    #[test]
    fn arrows_walk_the_grid_and_preview() {
        let mut g = gallery();
        let n = g.choices().len();
        assert_eq!(g.arrow(Arrow::Left, 4), None, "already at the start, Roadster itself");
        let second = g.choices()[1];
        assert_eq!(g.arrow(Arrow::Right, 4), Some(second));
        assert_eq!(g.arrow(Arrow::Down, 4), Some(g.choices()[5]));
        assert_eq!(g.arrow(Arrow::Up, 4), Some(second));
        assert_eq!(g.arrow(Arrow::Up, 4), None, "top row stays");
        for _ in 0..10 {
            g.arrow(Arrow::Down, 4);
        }
        assert_eq!(g.cursor(), Some(g.choices()[21]), "the last row, same column");
        g.arrow(Arrow::Right, 4);
        assert_eq!(g.arrow(Arrow::Right, 4), None, "the end");
        // 23 cards, 4 across: the last row holds 3, so Down from the row above
        // in the fourth column lands on the last card.
        let mut g = gallery();
        for _ in 0..19 {
            g.arrow(Arrow::Right, 4);
        }
        assert_eq!(g.arrow(Arrow::Down, 4), Some(g.choices()[n - 1]));
    }

    #[test]
    fn enter_keeps_and_esc_cancels() {
        let mut g = gallery();
        g.arrow(Arrow::Right, 4);
        let kept = g.commit().unwrap();
        assert_eq!(kept, g.choices()[1]);
        assert_eq!(g.preview(), None, "kept, not previewed");
        assert_eq!(g.shown(kept), kept);

        g.arrow(Arrow::Right, 4);
        assert!(g.cancel(kept));
        assert_eq!(g.cursor(), Some(kept), "back on the theme in effect");
        assert!(!g.cancel(kept), "nothing to cancel: Esc is the page's");

        assert_eq!(g.commit_choice(pal("white")), Some(pal("white")));
        assert_eq!(g.cursor(), Some(pal("white")));
        assert_eq!(g.commit_choice(ThemeChoice::Omarchy), None);
    }

    #[test]
    fn omarchy_coming_and_going_keeps_the_cursor() {
        let tokyo = catalog::palette("tokyo-night").unwrap().colors();
        let on: Vec<_> = cards(roadster(), Some(OmarchyCard { colors: &tokyo, id: None }))
            .into_iter()
            .map(|c| c.choice)
            .collect();
        let off: Vec<_> = gallery().choices().to_vec();
        let mut g = Gallery::new(on.clone(), ThemeChoice::Omarchy);
        assert_eq!(g.cursor(), Some(ThemeChoice::Omarchy));
        g.hover(ThemeChoice::Omarchy);
        g.set_choices(off, ThemeChoice::Roadster);
        assert_eq!((g.cursor(), g.preview()), (Some(ThemeChoice::Roadster), None), "Omarchy gone");
        g.hover(pal("nord"));
        g.set_choices(on, ThemeChoice::Roadster);
        assert_eq!((g.cursor(), g.preview()), (Some(pal("nord")), Some(pal("nord"))));
        g.leave();
        g.follow(pal("lumon"));
        assert_eq!(g.cursor(), Some(pal("lumon")));
    }
}
