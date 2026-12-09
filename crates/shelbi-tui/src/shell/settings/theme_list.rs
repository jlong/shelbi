//! Settings ▸ Appearance's theme list (`themes-per-mode`): what opens over
//! the Appearance page when one of its theme fields is activated, or from
//! the palette's Change Theme….
//!
//! The mode on top (Auto / Light / Dark, and Omarchy where it runs; ←/→ step
//! it), then the shared gallery's two sections ([`theme_gallery::sections`]):
//! "Light mode theme" (Roadster Light and the light palettes) and "Dark mode
//! theme" (Roadster Dark and the dark ones). The section the mode paints is
//! tagged `active`. Each row starts with a swatch strip drawn in the theme's
//! own colors: its sidebar (a highlighted item in the selection color, then
//! an item line) and then five blocks (background, foreground, accent, two
//! hues), so it reads as a miniature Shelbi window; then its name, and a `✓`
//! on each mode's theme. ↑/↓ preview a theme in its mode's slot (the whole
//! TUI repaints when that mode is the one painted), Enter keeps it and the
//! mode, Esc puts back the setting in effect. What the resolver has to say
//! about the setting (an unknown id, the Omarchy mode off Omarchy) shows
//! above the list.
//!
//! ```text
//!   ┌ Theme ─────────────────────────────────────────┐
//!   │ Mode  [Auto]  Light   Dark                      │
//!   │                                                 │
//!   │ Light mode theme                                │
//!   │   ━━ ▇▇▇▇▇▇▇▇▇▇  Roadster Light               ✓ │
//!   │   ━━ ▇▇▇▇▇▇▇▇▇▇  Catppuccin Latte                │
//!   │ Dark mode theme                          active │
//!   │ ▐ ━━ ▇▇▇▇▇▇▇▇▇▇  Tokyo Night                 ✓ ▌ │
//!   │   …                                             │
//!   │ ↑↓ preview · ←→ mode · ⏎ keep · Esc put back    │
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
use shelbi_app::settings::theme_gallery::{self, Arrow, CardId, Gallery, Preview, Section};
use shelbi_app::theme::omarchy::ActiveTheme;
use shelbi_app::theme::resolve::{self, mode_label, modes};
use shelbi_app::theme::{Appearance, ClientTheme, Environment, Rgb, ThemePreference};

use super::workflows::{Nav, WorkflowsPage};
use crate::panel;
use crate::theme::palette;

/// The list's width.
const LIST_W: u16 = 60;

/// The swatch strip's width: three sidebar cells, then five two-cell
/// blocks.
pub(crate) const STRIP_W: usize = 13;

/// The key hints while the list shows.
pub(crate) const HINTS: &str = "↑↓ preview · ←→ mode · ⏎ keep · Esc put back";

/// What a click on the list hits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Hit {
    /// A card's row.
    Card(CardId),
    /// One of the modes, on the top line.
    Mode(ThemePreference),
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

/// One line of the scrolling part: a section's heading or a card.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Item {
    Heading(Appearance),
    Card(CardId),
}

/// The list while it shows.
#[derive(Debug, Clone)]
struct Open {
    sections: Vec<Section>,
    gallery: Gallery,
    /// The setting in effect when the list opened: what Esc puts back.
    original: ClientTheme,
    /// The mode as the top line shows it (changed with ←/→); `None` while
    /// it's still the unset default.
    mode: Option<ThemePreference>,
    /// The modes on offer (Omarchy only where it runs).
    modes: &'static [ThemePreference],
    /// The machine the setting resolves against.
    env: Environment,
    /// Omarchy's active theme's name, beside its mode.
    omarchy_name: Option<String>,
    /// What the resolver says about the setting, above the list.
    notice: Option<String>,
}

impl Open {
    /// The setting with the mode the top line shows.
    fn base(&self) -> ClientTheme {
        ClientTheme {
            mode: self.mode,
            ..self.original
        }
    }

    /// What the list paints now: the base, with the previewed card in its
    /// mode's slot.
    fn shown(&self) -> ClientTheme {
        self.gallery.shown(self.base())
    }

    /// The mode the top line shows.
    fn mode(&self) -> ThemePreference {
        self.base().mode_or_default(self.env.omarchy.is_some())
    }

    /// The section the shown setting paints (`None` while Omarchy's theme
    /// does).
    fn active(&self) -> Option<Appearance> {
        resolve::resolve(self.shown(), &self.env).section
    }

    /// The scrolling part's lines: each section's heading, then its cards.
    fn items(&self) -> Vec<Item> {
        self.sections
            .iter()
            .flat_map(|s| {
                std::iter::once(Item::Heading(s.mode))
                    .chain(s.cards.iter().map(|c| Item::Card(CardId::new(s.mode, c.choice))))
            })
            .collect()
    }

    fn card(&self, id: CardId) -> Option<&theme_gallery::Card> {
        self.sections.iter().find(|s| s.mode == id.mode)?.cards.iter().find(|c| c.choice == id.choice)
    }
}

/// Settings ▸ Appearance's theme list over the page, while it shows.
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

    /// The card the keys are on (tests read it).
    #[cfg(test)]
    pub(crate) fn cursor(&self) -> Option<CardId> {
        self.open.as_ref()?.gallery.cursor()
    }

    /// Each section's heading and card names, in order (tests read them).
    #[cfg(test)]
    pub(crate) fn sections(&self) -> Vec<(&'static str, Vec<&'static str>)> {
        self.open
            .as_ref()
            .map(|o| o.sections.iter().map(|s| (s.title(), s.cards.iter().map(|c| c.name).collect())).collect())
            .unwrap_or_default()
    }

    /// The modes the top line offers (tests read them).
    #[cfg(test)]
    pub(crate) fn modes(&self) -> &'static [ThemePreference] {
        self.open.as_ref().map_or(&[], |o| o.modes)
    }

    /// The notice above the list (tests read it).
    #[cfg(test)]
    pub(crate) fn notice(&self) -> Option<&str> {
        self.open.as_ref()?.notice.as_deref()
    }

    /// Open the list on the setting in effect, the cursor on the theme of
    /// `section` (else the painted section's). Not while the settings can't
    /// be saved (unread, or a save in flight). `env` is the machine the
    /// setting resolves against; `omarchy` its active Omarchy theme, named
    /// beside the Omarchy mode.
    pub(crate) fn open(
        &mut self,
        form: &GeneralForm,
        env: &Environment,
        omarchy: Option<&ActiveTheme>,
        section: Option<Appearance>,
    ) -> bool {
        if !form.editable() {
            return false;
        }
        let original = form.client_theme();
        let unknown = form.saved().map(|p| p.unknown_themes.clone()).unwrap_or_default();
        let resolved = resolve::with_unknown(resolve::resolve(original, env), &unknown);
        let sections = theme_gallery::sections(roadster_preview);
        let start = theme_gallery::start(original, section.or(resolved.section));
        self.open = Some(Open {
            gallery: Gallery::new(&sections, start),
            sections,
            original,
            mode: original.mode,
            modes: modes(env.omarchy.is_some()),
            env: *env,
            omarchy_name: omarchy
                .map(|a| theme_gallery::omarchy_theme_name(&a.name))
                .filter(|n| !n.is_empty()),
            notice: resolved.notice.map(|n| n.message()),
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

    /// Esc: close, putting back the setting in effect.
    fn cancel(&mut self) -> Outcome {
        let original = self.open.as_ref().map(|o| o.original);
        self.hits.clear();
        self.open = None;
        Outcome { install: original, write: None }
    }

    /// Close, keeping `theme`: saved unless it's what the file says.
    fn finish(&mut self, form: &mut GeneralForm, theme: ClientTheme) -> Outcome {
        let Some(open) = self.open.take() else {
            return Outcome::default();
        };
        self.hits.clear();
        if theme == open.original {
            return Outcome { install: Some(open.original), write: None };
        }
        Outcome {
            install: Some(theme),
            write: form.choose_client_theme(theme),
        }
    }

    /// Enter: keep the card under the cursor in its slot, and the mode.
    fn keep(&mut self, form: &mut GeneralForm) -> Outcome {
        let Some(open) = self.open.as_mut() else {
            return Outcome::default();
        };
        let base = open.base();
        let theme = open.gallery.commit().map_or(base, |id| id.apply(base));
        self.finish(form, theme)
    }

    /// Paint what the list shows now (after a key moved the cursor or the
    /// mode).
    fn preview(&mut self) -> Outcome {
        Outcome {
            install: self.open.as_ref().map(Open::shown),
            write: None,
        }
    }

    /// Step the mode `step` places, wrapping.
    fn step_mode(&mut self, step: isize) -> Outcome {
        let Some(open) = self.open.as_mut() else {
            return Outcome::default();
        };
        let at = open.modes.iter().position(|m| *m == open.mode()).unwrap_or(0) as isize;
        open.mode = Some(open.modes[(at + step).rem_euclid(open.modes.len() as isize) as usize]);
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
            KeyCode::Left => return self.step_mode(-1),
            KeyCode::Right => return self.step_mode(1),
            KeyCode::Up => arrow(open, Arrow::Up),
            KeyCode::Down => arrow(open, Arrow::Down),
            KeyCode::Home | KeyCode::PageUp => {
                let first = open.gallery.cards().first().copied();
                first.is_some_and(|c| open.gallery.hover(c).is_some())
            }
            KeyCode::End | KeyCode::PageDown => {
                let last = open.gallery.cards().last().copied();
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
    /// card in its slot (or a mode), the wheel moves the preview, and a
    /// click outside puts back the setting in effect.
    pub(crate) fn mouse(&mut self, form: &mut GeneralForm, m: MouseEvent) -> Outcome {
        let hit = self.hits.iter().find(|(r, _)| panel::in_rect(*r, m.column, m.row)).map(|(_, h)| *h);
        let Some(open) = self.open.as_mut() else {
            return Outcome::default();
        };
        match (m.kind, hit) {
            (MouseEventKind::Down(MouseButton::Left), Some(Hit::Mode(mode))) => {
                open.gallery.leave();
                let theme = open.base().with_mode(mode);
                self.finish(form, theme)
            }
            (MouseEventKind::Down(MouseButton::Left), Some(Hit::Card(id))) => {
                open.gallery.commit_card(id);
                let theme = id.apply(open.base());
                self.finish(form, theme)
            }
            (MouseEventKind::Down(MouseButton::Left), Some(Hit::Panel)) => Outcome::default(),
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
        let items = open.items();
        // The notice, the mode line and a blank, the items, a blank and the
        // hints, and the frame.
        let wanted = above + 2 + items.len() as u16 + 2 + 2;
        let Some(rect) = WorkflowsPage::popup(area, LIST_W, wanted) else {
            return;
        };
        let inner = WorkflowsPage::frame(f, rect, " Theme ");
        let muted = Style::default().fg(palette().muted);
        let line_at = |n: u16| Rect { y: inner.y + n, height: 1, ..inner };
        for (n, line) in notice.iter().enumerate() {
            f.render_widget(
                Paragraph::new(Span::styled(format!(" {line}"), Style::default().fg(palette().yellow))),
                line_at(n as u16),
            );
        }
        let mut targets = Vec::new();
        // The mode line.
        let mode_r = line_at(above);
        let (line, chips) = mode_line(open);
        f.render_widget(Paragraph::new(line), mode_r);
        for (x, width, mode) in chips {
            targets.push((Rect { x: mode_r.x + x, width, ..mode_r }, Hit::Mode(mode)));
        }
        // The sections, scrolled to keep the cursor in view.
        let top = above + 2;
        let room = inner.height.saturating_sub(top + 2) as usize;
        let cursor = open.gallery.cursor();
        let at = items.iter().position(|i| Some(*i) == cursor.map(Item::Card)).unwrap_or(0);
        let skip = (at + 1).saturating_sub(room.max(1));
        let shown = open.shown();
        let active = open.active();
        let w = inner.width as usize;
        for (n, item) in items.iter().skip(skip).take(room).enumerate() {
            let r = line_at(top + n as u16);
            match *item {
                Item::Heading(mode) => f.render_widget(Paragraph::new(heading(mode, active == Some(mode), w)), r),
                Item::Card(id) => {
                    let Some(card) = open.card(id) else { continue };
                    let kept = shown.slot(id.mode) == id.choice;
                    f.render_widget(Paragraph::new(row(card, w, cursor == Some(id), kept)), r);
                    targets.push((r, Hit::Card(id)));
                }
            }
        }
        let hint_y = inner.bottom().saturating_sub(1);
        if hint_y > inner.y + top {
            f.render_widget(
                Paragraph::new(Span::styled(format!(" {}", panel::truncate_right(HINTS, text_w)), muted)),
                Rect { y: hint_y, height: 1, ..inner },
            );
        }
        self.hits = targets;
        self.hits.push((rect, Hit::Panel));
    }
}

/// The mode line: `Mode` and each mode on offer, the shown one bracketed
/// and lit, Omarchy naming the theme it follows. Returns the line and where
/// each mode was drawn (`x`, width, mode).
fn mode_line(open: &Open) -> (Line<'static>, Vec<(u16, u16, ThemePreference)>) {
    let quiet = Style::default().fg(palette().muted);
    let on = Style::default().fg(palette().cyan).add_modifier(Modifier::BOLD);
    let mut spans = vec![Span::styled(" Mode ", quiet)];
    let mut x = 6u16;
    let mut chips = Vec::new();
    let shown = open.mode();
    for mode in open.modes {
        let label = match (mode, &open.omarchy_name) {
            (ThemePreference::Omarchy, Some(name)) => format!("{} · {name}", mode_label(*mode)),
            _ => mode_label(*mode).to_string(),
        };
        let text = if *mode == shown { format!(" [{label}]") } else { format!("  {label} ") };
        let w = panel::display_width(&text) as u16;
        chips.push((x, w, *mode));
        x += w;
        spans.push(Span::styled(text, if *mode == shown { on } else { quiet }));
    }
    (Line::from(spans), chips)
}

/// A section's heading, `active` at its right while its mode is painted.
fn heading(mode: Appearance, active: bool, width: usize) -> Line<'static> {
    let title = theme_gallery::section_title(mode);
    let tag = if active { "active " } else { "" };
    let gap = width.saturating_sub(1 + panel::display_width(title) + tag.len());
    Line::from(vec![
        Span::styled(format!(" {title}"), Style::default().fg(palette().white).add_modifier(Modifier::BOLD)),
        Span::raw(" ".repeat(gap)),
        Span::styled(tag, Style::default().fg(palette().green)),
    ])
}

/// Roadster's preview in `mode`, from the TUI's own tokens.
fn roadster_preview(mode: Appearance) -> Preview {
    Preview::from_theme(&shelbi_app::theme::catalog::roadster(mode))
}

/// A theme's five swatches: its background, foreground, accent and two of
/// its hues (green and magenta).
pub(crate) fn swatches(p: &Preview) -> [Rgb; 5] {
    [p.background, p.body, p.accent, p.hues[2], p.hues[4]]
}

/// The swatch strip ([`STRIP_W`] cells): the theme's sidebar first (one
/// item highlighted in the selection color, an item line, a cell of the
/// sidebar's own color), then five two-cell blocks, each filled with its
/// color.
pub(crate) fn strip(p: &Preview) -> Vec<Span<'static>> {
    let truecolor = crate::theme::truecolor();
    let px = |c: Rgb| crate::theme::pixel(c.r, c.g, c.b, truecolor);
    let mut spans = vec![
        Span::styled("━", Style::default().fg(px(p.title)).bg(px(p.selection))),
        Span::styled("━", Style::default().fg(px(p.sidebar_item)).bg(px(p.sidebar))),
        Span::styled(" ", Style::default().bg(px(p.sidebar))),
    ];
    spans.extend(swatches(p).into_iter().map(|c| Span::styled("  ", Style::default().bg(px(c)))));
    spans
}

/// One row: the strip, the name, and a `✓` on the theme its mode keeps.
/// The row under the cursor is lit.
fn row(card: &theme_gallery::Card, width: usize, selected: bool, kept: bool) -> Line<'static> {
    let fill = palette().selection;
    let base = if selected {
        super::selected_style(true).bg(fill)
    } else {
        Style::default().fg(palette().foreground)
    };
    let mut spans = vec![if selected {
        Span::styled("▐", Style::default().fg(fill))
    } else {
        Span::raw(" ")
    }];
    spans.push(Span::styled(" ", base));
    spans.extend(strip(&card.preview));
    spans.push(Span::styled("  ", base));
    let check = if kept { "  ✓ " } else { "    " };
    // 1 edge + 1 pad + the strip + 2 gap, the name, the check, 1 edge.
    let lead = 4 + STRIP_W;
    let name_w = width.saturating_sub(lead + check.len() + 1 - 2);
    let name = panel::truncate_right(card.name, name_w);
    let gap = name_w.saturating_sub(panel::display_width(&name));
    spans.push(Span::styled(format!("{name}{}", " ".repeat(gap)), base));
    spans.push(Span::styled(check, base));
    spans.push(if selected {
        Span::styled("▌", Style::default().fg(fill))
    } else {
        Span::raw(" ")
    });
    Line::from(spans)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::KeyModifiers;
    use shelbi_app::settings::general::Preferences;
    use shelbi_app::theme::{catalog, ThemeChoice};

    fn form(theme: ClientTheme, unknown: &[(&str, Option<Appearance>)]) -> GeneralForm {
        let mut f = GeneralForm::default();
        f.load(
            Ok(Preferences {
                theme,
                unknown_themes: unknown
                    .iter()
                    .map(|(id, slot)| resolve::UnknownTheme { id: id.to_string(), slot: *slot })
                    .collect(),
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

    fn off() -> Environment {
        Environment::default()
    }

    #[test]
    fn the_mode_then_light_and_dark_sections_and_omarchy_only_on_omarchy() {
        let f = form(ClientTheme::roadster(ThemePreference::Dark), &[]);
        let mut list = ThemeList::default();
        assert!(list.open(&f, &off(), None, None));
        let sections = list.sections();
        assert_eq!(sections.iter().map(|s| s.0).collect::<Vec<_>>(), ["Light mode theme", "Dark mode theme"]);
        assert_eq!((sections[0].1.len(), sections[1].1.len()), (6, 18));
        assert_eq!((sections[0].1[0], sections[1].1[0]), ("Roadster Light", "Roadster Dark"));
        assert_eq!(list.modes(), [ThemePreference::Auto, ThemePreference::Light, ThemePreference::Dark]);
        assert_eq!(list.cursor(), Some(CardId::new(Appearance::Dark, ThemeChoice::Roadster)), "on the painted section's theme");

        let active = ActiveTheme { name: "tokyo-night".into(), colors: catalog::palette("tokyo-night").unwrap().colors() };
        let env = Environment { omarchy: Some(active.colors), system_is_dark: None };
        let f = form(ClientTheme::default(), &[]);
        assert!(list.open(&f, &env, Some(&active), None));
        assert_eq!(list.modes().last(), Some(&ThemePreference::Omarchy));
        assert_eq!(list.cursor().map(|c| c.mode), Some(Appearance::Light), "Omarchy paints: light mode's first");
        // A field opens it on its own section.
        assert!(list.open(&f, &env, Some(&active), Some(Appearance::Dark)));
        assert_eq!(list.cursor(), Some(CardId::new(Appearance::Dark, ThemeChoice::Roadster)));
    }

    /// ↑/↓ preview each theme in its slot, Enter keeps it, Esc puts back
    /// the setting in effect.
    #[test]
    fn arrows_preview_enter_keeps_esc_restores() {
        let original = ClientTheme::roadster(ThemePreference::Dark);
        let mut f = form(original, &[]);
        let mut list = ThemeList::default();
        list.open(&f, &off(), None, None);
        let first = theme_gallery::palettes(Appearance::Dark)[0];

        let out = press(&mut list, &mut f, KeyCode::Down);
        assert_eq!(out.install, Some(original.with_slot(Appearance::Dark, ThemeChoice::Palette(first))));
        assert_eq!(out.write, None, "a preview saves nothing");
        let out = press(&mut list, &mut f, KeyCode::Esc);
        assert_eq!(out, Outcome { install: Some(original), write: None });
        assert!(!list.is_open());

        list.open(&f, &off(), None, None);
        press(&mut list, &mut f, KeyCode::Down);
        let out = press(&mut list, &mut f, KeyCode::Down);
        let second = original.with_slot(Appearance::Dark, ThemeChoice::Palette(theme_gallery::palettes(Appearance::Dark)[1]));
        assert_eq!(out.install, Some(second));
        let out = press(&mut list, &mut f, KeyCode::Enter);
        assert_eq!(out, Outcome { install: Some(second), write: Some(Change::Theme(second)) });
        assert!(!list.is_open());
    }

    /// A theme kept for the mode not painted moves only its checkmark:
    /// what paints is unchanged. Switching the mode then swaps to it.
    #[test]
    fn the_other_modes_theme_paints_once_the_mode_switches() {
        let original = ClientTheme::roadster(ThemePreference::Dark).with_slot(Appearance::Dark, pal("tokyo-night"));
        let mut f = form(original, &[]);
        let mut list = ThemeList::default();
        list.open(&f, &off(), None, Some(Appearance::Light));
        let out = press(&mut list, &mut f, KeyCode::Down);
        let latte = original.with_slot(Appearance::Light, pal("catppuccin-latte"));
        assert_eq!(out.install, Some(latte));
        let env = off();
        assert_eq!(resolve::resolve(latte, &env).choice, pal("tokyo-night"), "dark mode still paints");
        let out = press(&mut list, &mut f, KeyCode::Left);
        assert_eq!(out.install, Some(latte.with_mode(ThemePreference::Light)), "←: Dark to Light");
        assert_eq!(resolve::resolve(out.install.unwrap(), &env).choice, pal("catppuccin-latte"));
        let out = press(&mut list, &mut f, KeyCode::Enter);
        assert_eq!(out.write, Some(Change::Theme(latte.with_mode(ThemePreference::Light))));
    }

    #[test]
    fn modes_step_and_wrap() {
        let mut f = form(ClientTheme::roadster(ThemePreference::Auto), &[]);
        let mut list = ThemeList::default();
        list.open(&f, &off(), None, None);
        let out = press(&mut list, &mut f, KeyCode::Left);
        assert_eq!(out.install.and_then(|t| t.mode), Some(ThemePreference::Dark), "Auto wraps back to Dark");
        let out = press(&mut list, &mut f, KeyCode::Right);
        assert_eq!(out.install.and_then(|t| t.mode), Some(ThemePreference::Auto));
        assert_eq!(press(&mut list, &mut f, KeyCode::Enter).write, None, "back where it was");
    }

    #[test]
    fn keeping_the_setting_in_effect_saves_nothing() {
        let mut f = form(ClientTheme::default(), &[]);
        let mut list = ThemeList::default();
        list.open(&f, &off(), None, None);
        let out = press(&mut list, &mut f, KeyCode::Enter);
        assert_eq!(out.write, None, "the default stays unset");
    }

    #[test]
    fn the_resolver_notice_shows_above_the_list() {
        let f = form(ClientTheme::roadster(ThemePreference::Dark), &[("ristretto", Some(Appearance::Dark))]);
        let mut list = ThemeList::default();
        list.open(&f, &off(), None, None);
        assert_eq!(list.notice(), Some("Shelbi has no dark theme called \"ristretto\", so dark mode shows Roadster."));
        let f = form(ClientTheme::roadster(ThemePreference::Omarchy), &[]);
        list.open(&f, &off(), None, None);
        assert!(list.notice().is_some_and(|n| n.contains("Omarchy isn't running")));
        let f = form(ClientTheme::roadster(ThemePreference::Dark), &[]);
        list.open(&f, &off(), None, None);
        assert_eq!(list.notice(), None);
    }

    #[test]
    fn closing_under_a_preview_puts_the_theme_back() {
        let original = ClientTheme::roadster(ThemePreference::Dark);
        let mut f = form(original, &[]);
        let mut list = ThemeList::default();
        list.open(&f, &off(), None, None);
        assert_eq!(list.close(), None, "nothing previewed");
        list.open(&f, &off(), None, None);
        press(&mut list, &mut f, KeyCode::Down);
        assert_eq!(list.close(), Some(original));
    }

    /// The strip draws each theme in its own colors: its sidebar (a
    /// highlighted item, an item line), then background, foreground,
    /// accent, green, magenta.
    #[test]
    fn the_strip_is_drawn_in_the_themes_own_colors_with_its_sidebar() {
        use ratatui::style::Color;
        let rgb = |c: Rgb| Some(Color::Rgb(c.r, c.g, c.b));
        let c = catalog::palette("catppuccin-latte").unwrap().colors();
        let p = Preview::from_colors(&c);
        let strip = strip(&p);
        assert_eq!(strip.iter().map(|s| panel::display_width(&s.content)).sum::<usize>(), STRIP_W);
        assert_eq!((strip[0].style.bg, strip[0].style.fg), (rgb(p.selection), rgb(p.title)), "the highlighted item");
        assert_eq!((strip[1].style.bg, strip[1].style.fg), (rgb(p.sidebar), rgb(p.sidebar_item)));
        assert_eq!(strip[2].style.bg, rgb(c.dark_background), "the sidebar's own color");
        let want = [c.background, c.foreground, c.accent, c.green, c.magenta];
        for (span, color) in strip[3..].iter().zip(want) {
            assert_eq!(span.style.bg, rgb(color));
            assert_eq!(span.content, "  ");
        }
    }

    /// Drawn: the mode line, both headings with the painted one tagged
    /// active, and a click on a mode keeps it.
    #[test]
    fn it_draws_the_mode_and_both_sections_and_a_mode_click_keeps_it() {
        let original = ClientTheme::roadster(ThemePreference::Light);
        let mut f = form(original, &[]);
        let mut list = ThemeList::default();
        list.open(&f, &off(), None, None);
        let backend = ratatui::backend::TestBackend::new(80, 50);
        let mut term = ratatui::Terminal::new(backend).unwrap();
        term.draw(|frame| list.render(frame, frame.area())).unwrap();
        let buf = term.backend().buffer().clone();
        let text: Vec<String> = (0..buf.area.height)
            .map(|y| (0..buf.area.width).map(|x| buf[(x, y)].symbol().to_string()).collect())
            .collect();
        let find = |needle: &str| text.iter().position(|l| l.contains(needle));
        let mode = find("Mode ").expect("the mode line");
        assert!(text[mode].contains("[Light]"), "{}", text[mode]);
        let light = find("Light mode theme").expect("light heading");
        let dark = find("Dark mode theme").expect("dark heading");
        assert!(mode < light && light < dark);
        assert!(text[light].contains("active") && !text[dark].contains("active"));
        assert!(text[light + 1].contains("Roadster Light") && text[light + 1].contains('✓'));
        // Click "Dark" on the mode line.
        let x = text[mode].find(" Dark").map(|b| text[mode][..b].chars().count() as u16 + 2).unwrap();
        let click = MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: x,
            row: mode as u16,
            modifiers: KeyModifiers::NONE,
        };
        let out = list.mouse(&mut f, click);
        assert_eq!(out.write, Some(Change::Theme(original.with_mode(ThemePreference::Dark))));
    }
}
