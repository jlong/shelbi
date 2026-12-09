//! Settings ▸ General ▸ Theme's list (`themes-tui`): what opens over the
//! General page when its Theme field is activated, or from the palette's
//! Change Theme….
//!
//! One row per theme, in the shared gallery's order
//! ([`theme_gallery::cards`]): Roadster first, with its Light / Dark / Auto
//! on its row (←/→), Follow Omarchy second (only on Omarchy, naming the
//! active theme), then the 22 palettes. Each row starts with a five-block
//! swatch strip drawn in the theme's own colors (background, foreground,
//! accent, two hues), then its name and Light/Dark. ↑/↓ preview a theme
//! live (the whole TUI repaints in it), Enter keeps it, Esc puts back the
//! one in effect. What the resolver has to say about the setting (an
//! unknown id, Follow Omarchy off Omarchy) shows above the list.
//!
//! ```text
//!   ┌ Theme ─────────────────────────────────────────┐
//!   │ Shelbi has no theme called "ristretto", so it   │
//!   │ shows Roadster.                                 │
//!   │                                                 │
//!   │ ▐ ▇▇▇▇▇▇▇▇▇▇  Roadster   Light  Dark  Auto  ✓ ▌ │
//!   │   ▇▇▇▇▇▇▇▇▇▇  Catppuccin Mocha            Dark  │
//!   │   ▇▇▇▇▇▇▇▇▇▇  Tokyo Night                 Dark  │
//!   │   …                                             │
//!   │ ↑↓ preview · ←→ Roadster's look · ⏎ keep · Esc  │
//!   └─────────────────────────────────────────────────┘
//! ```

use crossterm::event::{KeyCode, KeyEvent, MouseButton, MouseEvent, MouseEventKind};
use ratatui::{
    layout::Rect,
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::Paragraph,
    Frame,
};
use shelbi_app::settings::general::{Change, GeneralForm};
use shelbi_app::settings::theme_gallery::{self, Arrow, Card, Gallery, OmarchyCard, Preview};
use shelbi_app::theme::omarchy::ActiveTheme;
use shelbi_app::theme::{resolve, ClientTheme, Environment, Notice, Rgb, Theme, ThemeChoice, ThemePreference};

use super::workflows::{Nav, WorkflowsPage};
use crate::panel;
use crate::theme::palette;

/// The list's width.
const LIST_W: u16 = 60;

/// Roadster's looks, in the order its row shows them.
const LOOKS: [ThemePreference; 3] = [ThemePreference::Light, ThemePreference::Dark, ThemePreference::Auto];

/// The key hints while the list shows.
pub(crate) const HINTS: &str = "↑↓ preview · ←→ Roadster's look · ⏎ keep · Esc put back";

/// What a click on the list hits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Hit {
    /// Row `.0` of the cards.
    Row(usize),
    /// One of Roadster's looks, on its row.
    Look(ThemePreference),
    /// Inside the list, on nothing.
    Panel,
}

/// What a key or click asks of the shell: a theme to paint now (a
/// preview, or the one in effect put back), and a change to save.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Outcome {
    pub install: Option<ClientTheme>,
    pub write: Option<Change>,
}

/// The list while it shows.
#[derive(Debug, Clone)]
struct Open {
    cards: Vec<Card>,
    gallery: Gallery,
    /// The setting in effect when the list opened: what Esc puts back.
    original: ClientTheme,
    /// The theme painted when it opened (the setting, resolved).
    applied: ThemeChoice,
    /// Roadster's look, as its row shows it (changed with ←/→).
    look: ThemePreference,
    /// What the resolver says about the setting, above the list.
    notice: Option<String>,
}

impl Open {
    /// What the list paints now: the previewed theme, else the one in
    /// effect, with Roadster's look as its row shows it.
    fn shown(&self) -> ClientTheme {
        ClientTheme {
            choice: Some(self.gallery.shown(self.applied)),
            appearance: self.look,
        }
    }
}

/// Settings ▸ General ▸ Theme's list over the page, while it shows.
#[derive(Debug, Default)]
pub(crate) struct ThemeList {
    open: Option<Open>,
    /// Click targets from the last draw, the list's rect last.
    hits: Vec<(Rect, Hit)>,
}

impl ThemeList {
    /// Whether the list shows (it takes every key).
    pub(crate) fn is_open(&self) -> bool {
        self.open.is_some()
    }

    /// The theme the keys are on (tests read it).
    #[cfg(test)]
    pub(crate) fn cursor(&self) -> Option<ThemeChoice> {
        self.open.as_ref()?.gallery.cursor()
    }

    /// The rows' names, in order (tests read them).
    #[cfg(test)]
    pub(crate) fn names(&self) -> Vec<&'static str> {
        self.open.as_ref().map(|o| o.cards.iter().map(|c| c.name).collect()).unwrap_or_default()
    }

    /// The notice above the list (tests read it).
    #[cfg(test)]
    pub(crate) fn notice(&self) -> Option<&str> {
        self.open.as_ref()?.notice.as_deref()
    }

    /// Open the list on the theme in effect. Not while the settings can't
    /// be saved (unread, or a save in flight). `env` is the machine the
    /// setting resolves against; `omarchy` its active Omarchy theme, which
    /// lists Follow Omarchy.
    pub(crate) fn open(&mut self, form: &GeneralForm, env: &Environment, omarchy: Option<&ActiveTheme>) -> bool {
        if !form.editable() {
            return false;
        }
        let original = form.client_theme();
        let resolved = resolve::resolve(original, env);
        let unknown = form.saved().and_then(|p| p.unknown_theme.clone());
        let notice = match unknown {
            Some(id) => Some(Notice::UnknownTheme { id, fallback: resolved.choice }),
            None => resolved.notice,
        };
        let look = original.appearance;
        let cards = cards(look, omarchy);
        let choices = cards.iter().map(|c| c.choice).collect();
        self.open = Some(Open {
            gallery: Gallery::new(choices, resolved.choice),
            cards,
            original,
            applied: resolved.choice,
            look,
            notice: notice.map(|n| n.message()),
        });
        true
    }

    /// Close without a word (Settings went away under it). What the list
    /// previewed is put back: the setting in effect when it opened.
    pub(crate) fn close(&mut self) -> Option<ClientTheme> {
        self.hits.clear();
        let open = self.open.take()?;
        (open.shown() != open.original).then_some(open.original)
    }

    /// Esc: close, putting back the theme in effect.
    fn cancel(&mut self) -> Outcome {
        let original = self.open.as_ref().map(|o| o.original);
        self.hits.clear();
        self.open = None;
        Outcome { install: original, write: None }
    }

    /// Enter or a click: keep what shows, and close.
    fn keep(&mut self, form: &mut GeneralForm) -> Outcome {
        let Some(mut open) = self.open.take() else {
            return Outcome::default();
        };
        self.hits.clear();
        let kept = open.gallery.commit().unwrap_or(open.applied);
        let theme = ClientTheme {
            choice: Some(kept),
            appearance: open.look,
        };
        // Kept as it was: nothing to save (a default setting stays unset).
        if kept == open.applied && open.look == open.original.appearance {
            return Outcome { install: Some(open.original), write: None };
        }
        Outcome {
            install: Some(theme),
            write: form.choose_client_theme(theme),
        }
    }

    /// Preview the theme under the cursor (after the keys moved it).
    fn preview(&mut self) -> Outcome {
        Outcome {
            install: self.open.as_ref().map(Open::shown),
            write: None,
        }
    }

    /// Step Roadster's look `step` places, on its row: Roadster shows, in
    /// that look.
    fn step_look(&mut self, step: isize) -> Outcome {
        let Some(open) = self.open.as_mut() else {
            return Outcome::default();
        };
        if open.gallery.cursor() != Some(ThemeChoice::Roadster) {
            return Outcome::default();
        }
        let at = LOOKS.iter().position(|l| *l == open.look).unwrap_or(0) as isize;
        open.look = LOOKS[(at + step).rem_euclid(LOOKS.len() as isize) as usize];
        open.gallery.hover(ThemeChoice::Roadster);
        open.cards[0].preview = roadster_preview(open.look);
        self.preview()
    }

    /// A key while the list shows.
    pub(crate) fn key(&mut self, form: &mut GeneralForm, k: KeyEvent, nav: Nav) -> Outcome {
        let Some(open) = self.open.as_mut() else {
            return Outcome::default();
        };
        let arrow = |open: &mut Open, arrow: Arrow| open.gallery.arrow(arrow, 1).is_some();
        let moved = match k.code {
            KeyCode::Esc => return self.cancel(),
            KeyCode::Left => return self.step_look(-1),
            KeyCode::Right => return self.step_look(1),
            KeyCode::Up => arrow(open, Arrow::Up),
            KeyCode::Down => arrow(open, Arrow::Down),
            KeyCode::Home | KeyCode::PageUp => {
                let first = open.gallery.choices().first().copied();
                first.is_some_and(|c| open.gallery.hover(c).is_some())
            }
            KeyCode::End | KeyCode::PageDown => {
                let last = open.gallery.choices().last().copied();
                last.is_some_and(|c| open.gallery.hover(c).is_some())
            }
            _ if nav.activate || k.code == KeyCode::Char(' ') => return self.keep(form),
            _ if nav.up => arrow(open, Arrow::Up),
            _ if nav.down => arrow(open, Arrow::Down),
            _ => false,
        };
        if moved {
            self.preview()
        } else {
            Outcome::default()
        }
    }

    /// A mouse event while the list shows (it is modal): a click keeps a
    /// row (or picks one of Roadster's looks), the wheel moves the
    /// preview, and a click outside puts back the theme in effect.
    pub(crate) fn mouse(&mut self, form: &mut GeneralForm, m: MouseEvent) -> Outcome {
        let hit = self.hits.iter().find(|(r, _)| panel::in_rect(*r, m.column, m.row)).map(|(_, h)| *h);
        let Some(open) = self.open.as_mut() else {
            return Outcome::default();
        };
        match (m.kind, hit) {
            (MouseEventKind::Down(MouseButton::Left), Some(Hit::Look(look))) => {
                open.look = look;
                open.gallery.commit_choice(ThemeChoice::Roadster);
                self.keep(form)
            }
            (MouseEventKind::Down(MouseButton::Left), Some(Hit::Row(i))) => {
                if let Some(choice) = open.gallery.choices().get(i).copied() {
                    open.gallery.commit_choice(choice);
                }
                self.keep(form)
            }
            (MouseEventKind::Down(MouseButton::Left), None) => self.cancel(),
            (MouseEventKind::ScrollUp, _) if open.gallery.arrow(Arrow::Up, 1).is_some() => self.preview(),
            (MouseEventKind::ScrollDown, _) if open.gallery.arrow(Arrow::Down, 1).is_some() => self.preview(),
            _ => Outcome::default(),
        }
    }

    /// Draw the list over `area` (the main area).
    pub(crate) fn render(&mut self, f: &mut Frame, area: Rect) {
        self.hits.clear();
        let Some(open) = self.open.as_ref() else {
            return;
        };
        let text_w = LIST_W as usize - 4;
        let notice: Vec<String> = open
            .notice
            .as_deref()
            .map(|n| shelbi_app::overlay::error_log::wrap(n, text_w))
            .unwrap_or_default();
        let above = if notice.is_empty() { 0 } else { notice.len() as u16 + 1 };
        let wanted = open.cards.len() as u16 + above + 2 + 2;
        let Some(rect) = WorkflowsPage::popup(area, LIST_W, wanted) else {
            return;
        };
        let inner = WorkflowsPage::frame(f, rect, " Theme ");
        let muted = Style::default().fg(palette().muted);
        for (n, line) in notice.iter().enumerate() {
            let r = Rect { y: inner.y + n as u16, height: 1, ..inner };
            f.render_widget(Paragraph::new(Span::styled(format!(" {line}"), Style::default().fg(palette().yellow))), r);
        }
        // The rows, then a blank and the hints.
        let room = inner.height.saturating_sub(above + 2) as usize;
        let cursor = open.gallery.cursor().and_then(|c| open.cards.iter().position(|k| k.choice == c)).unwrap_or(0);
        let skip = (cursor + 1).saturating_sub(room.max(1));
        let shown = open.gallery.shown(open.applied);
        let w = inner.width as usize;
        let mut targets = Vec::new();
        for (n, (i, card)) in open.cards.iter().enumerate().skip(skip).take(room).enumerate() {
            let r = Rect { y: inner.y + above + n as u16, height: 1, ..inner };
            let current = card.choice == open.applied;
            let (line, looks) = row(card, w, i == cursor, current, card.choice == shown, open.look);
            f.render_widget(Paragraph::new(line), r);
            for (x, width, look) in looks {
                targets.push((Rect { x: r.x + x, width, ..r }, Hit::Look(look)));
            }
            targets.push((r, Hit::Row(i)));
        }
        let hint_y = inner.bottom().saturating_sub(1);
        if hint_y > inner.y + above {
            f.render_widget(
                Paragraph::new(Span::styled(format!(" {}", panel::truncate_right(HINTS, text_w)), muted)),
                Rect { y: hint_y, height: 1, ..inner },
            );
        }
        self.hits = targets;
        self.hits.push((rect, Hit::Panel));
    }
}

/// The rows, in the shared gallery's order: Roadster previewed in `look`
/// (dark for Auto: a terminal doesn't report its appearance), Follow
/// Omarchy where `omarchy` reads, then the palettes.
fn cards(look: ThemePreference, omarchy: Option<&ActiveTheme>) -> Vec<Card> {
    let omarchy = omarchy.map(|a| OmarchyCard {
        colors: &a.colors,
        id: Some(a.name.as_str()),
    });
    theme_gallery::cards(roadster_preview(look), omarchy)
}

/// Roadster's swatches in `look`, from the TUI's own tokens.
fn roadster_preview(look: ThemePreference) -> Preview {
    let theme = Theme::for_preference(look, None);
    Preview {
        background: theme.canvas.rgb,
        title: theme.white.rgb,
        body: theme.foreground.rgb,
        accent: theme.cyan.rgb,
        selection: theme.selection.rgb,
        hues: [
            theme.ansi_red.rgb,
            theme.ansi_yellow.rgb,
            theme.ansi_green.rgb,
            theme.ansi_blue.rgb,
            theme.ansi_magenta.rgb,
        ],
    }
}

/// A theme's five swatches: its background, foreground, accent and two of
/// its hues (green and magenta).
pub(crate) fn swatches(p: &Preview) -> [Rgb; 5] {
    [p.background, p.body, p.accent, p.hues[2], p.hues[4]]
}

/// The swatch strip: five two-cell blocks, each filled with its color.
pub(crate) fn strip(p: &Preview) -> Vec<Span<'static>> {
    let truecolor = crate::theme::truecolor();
    swatches(p)
        .into_iter()
        .map(|c| Span::styled("  ", Style::default().bg(crate::theme::pixel(c.r, c.g, c.b, truecolor))))
        .collect()
}

/// One row: the strip, the name, then Roadster's looks or the theme's
/// Light/Dark (Follow Omarchy's says which theme it follows), and a `✓` on
/// the theme in effect. The row under the cursor is lit. Returns the line
/// and where Roadster's looks were drawn (`x`, width, look).
fn row(
    card: &Card,
    width: usize,
    selected: bool,
    current: bool,
    shown: bool,
    look: ThemePreference,
) -> (Line<'static>, Vec<(u16, u16, ThemePreference)>) {
    let fill = palette().selection;
    let base = if selected {
        super::selected_style(true).bg(fill)
    } else {
        Style::default().fg(palette().foreground)
    };
    let quiet = if selected { base } else { Style::default().fg(palette().muted) };
    let mut spans = vec![if selected {
        Span::styled("▐", Style::default().fg(fill))
    } else {
        Span::raw(" ")
    }];
    spans.push(Span::styled(" ", base));
    spans.extend(strip(&card.preview));
    spans.push(Span::styled("  ", base));
    // The right side: Roadster's looks, else the mode (and what Follow
    // Omarchy follows).
    let mut right: Vec<(String, Style, Option<ThemePreference>)> = Vec::new();
    if card.choice == ThemeChoice::Roadster {
        for (n, l) in LOOKS.into_iter().enumerate() {
            if n > 0 {
                right.push((" ".into(), base, None));
            }
            let on = l == look;
            let style = if on && (shown || current) {
                Style::default().fg(palette().cyan).add_modifier(Modifier::BOLD).bg(if selected { fill } else { palette().canvas })
            } else {
                quiet
            };
            let label = shelbi_app::settings::general::theme_label(l);
            let text = if on { format!("[{label}]") } else { format!(" {label} ") };
            right.push((text, style, Some(l)));
        }
    } else {
        let mut words = Vec::new();
        if let Some(detail) = &card.detail {
            words.push(detail.clone());
        }
        if let Some(mode) = card.mode {
            words.push(theme_gallery::mode_label(mode).to_string());
        }
        right.push((words.join(" · "), quiet, None));
    }
    right.push((if current { "  ✓ ".into() } else { "    ".into() }, base, None));
    let right_w: usize = right.iter().map(|(t, ..)| panel::display_width(t)).sum();
    // 1 edge + 1 pad + 10 strip + 2 gap, the name, the right, 1 edge.
    let lead = 14;
    let name_w = width.saturating_sub(lead + right_w + 1);
    let name = panel::truncate_right(card.name, name_w);
    let gap = name_w.saturating_sub(panel::display_width(&name));
    spans.push(Span::styled(format!("{name}{}", " ".repeat(gap)), base));
    let mut x = (lead + name_w) as u16;
    let mut looks = Vec::new();
    for (text, style, l) in right {
        let w = panel::display_width(&text) as u16;
        if let Some(l) = l {
            looks.push((x, w, l));
        }
        x += w;
        spans.push(Span::styled(text, style));
    }
    spans.push(if selected {
        Span::styled("▌", Style::default().fg(fill))
    } else {
        Span::raw(" ")
    });
    (Line::from(spans), looks)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::KeyModifiers;
    use shelbi_app::settings::general::Preferences;
    use shelbi_app::theme::catalog;

    fn form(theme: ClientTheme, unknown: Option<&str>) -> GeneralForm {
        let mut f = GeneralForm::default();
        f.load(
            Ok(Preferences {
                theme,
                unknown_theme: unknown.map(str::to_string),
                ..Preferences::default()
            }),
            None,
        );
        f
    }

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn nav(k: &KeyEvent) -> Nav {
        Nav { up: false, down: false, activate: k.code == KeyCode::Enter }
    }

    fn press(list: &mut ThemeList, f: &mut GeneralForm, code: KeyCode) -> Outcome {
        let k = key(code);
        list.key(f, k, nav(&k))
    }

    fn pal(id: &str) -> ThemeChoice {
        ThemeChoice::Palette(catalog::palette(id).unwrap())
    }

    #[test]
    fn rows_run_roadster_then_the_palettes_and_omarchy_only_on_omarchy() {
        let mut f = form(ClientTheme::roadster(ThemePreference::Dark), None);
        let mut list = ThemeList::default();
        assert!(list.open(&f, &Environment::default(), None));
        let names = list.names();
        assert_eq!(names.len(), 23, "Roadster and the 22 palettes");
        assert_eq!(names[0], "Roadster");
        assert!(!names.contains(&"Follow Omarchy"));
        assert_eq!(list.cursor(), Some(ThemeChoice::Roadster), "on the theme in effect");

        let active = ActiveTheme { name: "tokyo-night".into(), colors: catalog::palette("tokyo-night").unwrap().colors() };
        let env = Environment { omarchy: Some(active.colors), system_is_dark: None };
        f = form(ClientTheme::default(), None);
        assert!(list.open(&f, &env, Some(&active)));
        assert_eq!(&list.names()[..2], ["Roadster", "Follow Omarchy"]);
        assert_eq!(list.cursor(), Some(ThemeChoice::Omarchy), "the default on Omarchy");
    }

    /// ↑/↓ preview each theme (the shell paints it at once), Enter keeps
    /// it, Esc puts back the one in effect.
    #[test]
    fn arrows_preview_enter_keeps_esc_restores() {
        let original = ClientTheme::roadster(ThemePreference::Light);
        let mut f = form(original, None);
        let mut list = ThemeList::default();
        list.open(&f, &Environment::default(), None);
        let first = theme_gallery::palette_order()[0];

        let out = press(&mut list, &mut f, KeyCode::Down);
        assert_eq!(out.install, Some(ClientTheme { choice: Some(ThemeChoice::Palette(first)), appearance: ThemePreference::Light }));
        assert_eq!(out.write, None, "a preview saves nothing");
        let out = press(&mut list, &mut f, KeyCode::Esc);
        assert_eq!(out, Outcome { install: Some(original), write: None });
        assert!(!list.is_open());

        list.open(&f, &Environment::default(), None);
        press(&mut list, &mut f, KeyCode::Down);
        let out = press(&mut list, &mut f, KeyCode::Down);
        let second = ClientTheme { choice: Some(ThemeChoice::Palette(theme_gallery::palette_order()[1])), appearance: ThemePreference::Light };
        assert_eq!(out.install, Some(second));
        let out = press(&mut list, &mut f, KeyCode::Enter);
        assert_eq!(out, Outcome { install: Some(second), write: Some(Change::Theme(second)) });
        assert!(!list.is_open());
    }

    /// ←/→ on Roadster's row step its look (Light, Dark, Auto) and preview
    /// Roadster in it; elsewhere they do nothing.
    #[test]
    fn roadsters_looks_step_on_its_row() {
        let mut f = form(ClientTheme { choice: Some(pal("nord")), appearance: ThemePreference::Dark }, None);
        let mut list = ThemeList::default();
        list.open(&f, &Environment::default(), None);
        assert_eq!(press(&mut list, &mut f, KeyCode::Right), Outcome::default(), "not on Roadster's row");
        list.open(&f, &Environment::default(), None);
        press(&mut list, &mut f, KeyCode::Home);
        assert_eq!(list.cursor(), Some(ThemeChoice::Roadster));
        let out = press(&mut list, &mut f, KeyCode::Right);
        assert_eq!(out.install, Some(ClientTheme::roadster(ThemePreference::Auto)));
        let out = press(&mut list, &mut f, KeyCode::Right);
        assert_eq!(out.install, Some(ClientTheme::roadster(ThemePreference::Light)), "wraps");
        let out = press(&mut list, &mut f, KeyCode::Enter);
        assert_eq!(out.write, Some(Change::Theme(ClientTheme::roadster(ThemePreference::Light))));
    }

    #[test]
    fn keeping_the_theme_in_effect_saves_nothing() {
        let mut f = form(ClientTheme::default(), None);
        let mut list = ThemeList::default();
        list.open(&f, &Environment::default(), None);
        let out = press(&mut list, &mut f, KeyCode::Enter);
        assert_eq!(out.write, None, "the default stays unset");
    }

    #[test]
    fn the_resolver_notice_shows_above_the_list() {
        let f = form(ClientTheme::default(), Some("ristretto"));
        let mut list = ThemeList::default();
        list.open(&f, &Environment::default(), None);
        assert_eq!(list.notice(), Some("Shelbi has no theme called \"ristretto\", so it shows Roadster."));
        let f = form(ClientTheme { choice: Some(ThemeChoice::Omarchy), ..ClientTheme::default() }, None);
        list.open(&f, &Environment::default(), None);
        assert!(list.notice().is_some_and(|n| n.contains("Omarchy isn't running")));
        let f = form(ClientTheme::roadster(ThemePreference::Dark), None);
        list.open(&f, &Environment::default(), None);
        assert_eq!(list.notice(), None);
    }

    #[test]
    fn closing_under_a_preview_puts_the_theme_back() {
        let original = ClientTheme::roadster(ThemePreference::Dark);
        let mut f = form(original, None);
        let mut list = ThemeList::default();
        list.open(&f, &Environment::default(), None);
        assert_eq!(list.close(), None, "nothing previewed");
        list.open(&f, &Environment::default(), None);
        press(&mut list, &mut f, KeyCode::Down);
        assert_eq!(list.close(), Some(original));
    }

    /// The strip draws each theme in its own colors: background,
    /// foreground, accent, green, magenta.
    #[test]
    fn the_strip_is_drawn_in_the_themes_own_colors() {
        let c = catalog::palette("catppuccin-latte").unwrap().colors();
        let strip = strip(&Preview::from_colors(&c));
        let want = [c.background, c.foreground, c.accent, c.green, c.magenta];
        assert_eq!(strip.len(), 5);
        for (span, rgb) in strip.iter().zip(want) {
            assert_eq!(span.style.bg, Some(ratatui::style::Color::Rgb(rgb.r, rgb.g, rgb.b)));
            assert_eq!(span.content, "  ");
        }
    }
}
