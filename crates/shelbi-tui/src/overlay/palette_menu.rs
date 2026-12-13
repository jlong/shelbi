//! The palette's menus, drawn in the terminal (`Plans/split-panes.md`,
//! section 9.2): the shared [`MenuView`] in the palette's own panel.
//!
//! ```text
//! ┌ New pane · ~/src/shelbi ─────────────────┐
//! │ ❯ _                                      │
//! │                                          │
//! │   Shell                             zsh  │   (the selected row on the
//! │   Editor                         Neovim  │    palette's selection fill)
//! │   Runner                              ›  │
//! │   Agent                               ›  │
//! │                                          │
//! │ enter open · → submenu · esc shell       │
//! └──────────────────────────────────────────┘
//! ```
//!
//! The breadcrumb ("New pane › Runner") and the dimmed directory sit in the
//! top border, where a dialog's title goes; a click on a crumb goes back to
//! that level. Rows use the commands' half-block bleed pitch, so the band's
//! geometry (scroll, hover, clicks) is the commands' own. A dimmed row's
//! label is muted; picking it puts its reason in the footer's place.

use ratatui::{
    buffer::Buffer,
    layout::{Constraint, Direction, Layout, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::Paragraph,
    Frame,
};
use shelbi_app::overlay::palette_menu::{HintKey, MenuHint, MenuRowView, MenuView};
use unicode_width::UnicodeWidthStr;

use crate::sidebar::bleed_block_lines;
use crate::theme::palette;

/// The marker a submenu row ends with.
const SUBMENU: &str = "›";
/// Columns before a row's label (where the commands' icon would sit, less
/// its glyph).
const INDENT: usize = 2;
/// Columns kept clear right of the detail or the `›`.
const RIGHT_PAD: usize = 1;

/// The footer: each hint as the terminal spells its key
/// (`enter open · → submenu · esc shell`).
pub fn hints_line(hints: &[MenuHint]) -> String {
    hints
        .iter()
        .map(|h| {
            let key = match h.key {
                HintKey::Enter => "enter",
                HintKey::Right => "→",
                HintKey::Left => "←",
                HintKey::Esc => "esc",
            };
            format!("{key} {}", h.label)
        })
        .collect::<Vec<_>>()
        .join(" · ")
}

/// The breadcrumb's crumbs as drawn in the top border of `rect`: each
/// crumb's `(x, width)`, outermost first. The title starts two columns in
/// (the corner and a space), crumbs joined by ` › `.
pub fn crumb_hits(rect: Rect, crumbs: &[String]) -> Vec<(u16, u16)> {
    let mut x = rect.x.saturating_add(2);
    let mut out = Vec::new();
    for (i, crumb) in crumbs.iter().enumerate() {
        if i > 0 {
            x = x.saturating_add(3); // " › "
        }
        let w = UnicodeWidthStr::width(crumb.as_str()) as u16;
        out.push((x, w));
        x = x.saturating_add(w);
    }
    out
}

/// Draw the breadcrumb and the context into the panel's top border.
fn title(buf: &mut Buffer, rect: Rect, view: &MenuView) {
    if rect.width < 4 {
        return;
    }
    let loud = Style::default().fg(palette().white).add_modifier(Modifier::BOLD);
    let mut spans = vec![Span::styled(format!(" {} ", view.breadcrumb()), loud)];
    if let Some(context) = &view.context {
        spans.push(Span::styled(format!("· {context} "), Style::default().fg(palette().muted)));
    }
    // Inside the corners.
    buf.set_line(rect.x + 1, rect.y, &Line::from(spans), rect.width - 2);
}

/// One row: the label (muted when dimmed, bold white when selected), the
/// detail at the right, and `›` closing a submenu row; padded to `width`
/// so the selection fill spans the band.
pub fn row_line(row: &MenuRowView, width: usize, selected: bool) -> Line<'static> {
    let label_style = if row.disabled {
        Style::default().fg(palette().muted)
    } else if selected {
        Style::default().fg(palette().ansi_white).add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(palette().foreground)
    };
    let detail = row.detail.clone().unwrap_or_default();
    let marker = if row.submenu { SUBMENU } else { "" };
    // The detail and the marker, right-aligned, a space between them.
    let tail = match (detail.is_empty(), marker.is_empty()) {
        (true, true) => String::new(),
        (false, true) => detail,
        (true, false) => marker.to_string(),
        (false, false) => format!("{detail}  {marker}"),
    };
    let room = width.saturating_sub(INDENT + RIGHT_PAD);
    let tail = truncate(&tail, room / 2);
    let tail_w = UnicodeWidthStr::width(tail.as_str());
    let label = truncate(&row.label, room.saturating_sub(tail_w + usize::from(tail_w > 0)));
    let label_w = UnicodeWidthStr::width(label.as_str());
    let filler = room.saturating_sub(label_w + tail_w);
    let mut line = Line::from(vec![
        Span::raw(" ".repeat(INDENT.min(width))),
        Span::styled(label, label_style),
        Span::raw(" ".repeat(filler)),
        Span::styled(tail, Style::default().fg(palette().muted)),
        Span::raw(" ".repeat(RIGHT_PAD.min(width.saturating_sub(INDENT)))),
    ]);
    if selected {
        for span in &mut line.spans {
            span.style = span.style.bg(palette().selection);
        }
    }
    line
}

fn truncate(s: &str, max: usize) -> String {
    if UnicodeWidthStr::width(s) <= max {
        return s.to_string();
    }
    if max == 0 {
        return String::new();
    }
    let mut out = String::new();
    let mut w = 0;
    for c in s.chars() {
        let cw = unicode_width::UnicodeWidthChar::width(c).unwrap_or(0);
        if w + cw + 1 > max {
            break;
        }
        out.push(c);
        w += cw;
    }
    out.push('…');
    out
}

/// The menu's placeholder on an empty query.
const PLACEHOLDER: &str = "Type to filter";

/// Where the panel's parts sit, and how far the band is scrolled.
pub struct MenuFrame {
    pub panel: Rect,
    pub search: Rect,
    pub band: Rect,
    pub footer: Rect,
    pub scroll: usize,
}

/// The footer's lines `width` columns wide: the hints, or a dimmed row's
/// reason wrapped at word breaks.
pub fn footer_lines(view: &MenuView, width: usize) -> Vec<String> {
    let Some(notice) = &view.notice else {
        return vec![hints_line(&view.hints)];
    };
    let width = width.max(1);
    let mut lines: Vec<String> = Vec::new();
    for word in notice.split_whitespace() {
        match lines.last_mut() {
            Some(line) if UnicodeWidthStr::width(line.as_str()) + 1 + UnicodeWidthStr::width(word) <= width => {
                line.push(' ');
                line.push_str(word);
            }
            _ => lines.push(word.to_string()),
        }
    }
    if lines.is_empty() {
        lines.push(String::new());
    }
    lines
}

/// The panel `rect`'s parts for `view`: the query line, a blank, the rows'
/// band, a blank, and the footer (as many rows as [`footer_lines`] wraps
/// to). The same rows the palette's commands use, so the band's hit-tests
/// are the commands' own.
pub fn menu_frame(rect: Rect, view: &MenuView, scroll: usize) -> Option<MenuFrame> {
    let content = super::dialog_content(rect);
    let footer = footer_lines(view, content.width as usize).len() as u16;
    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Min(1),
            Constraint::Length(1),
            Constraint::Length(footer),
        ])
        .split(content);
    (rows.len() == 5).then(|| MenuFrame { panel: rect, search: rows[0], band: rows[2], footer: rows[4], scroll })
}

/// Paint the open menu: the panel, the breadcrumb in its border, the query
/// line, the rows and the footer (or a dimmed row's reason).
pub fn render(f: &mut Frame, at: &MenuFrame, view: &MenuView) {
    super::dialog_frame(f.buffer_mut(), at.panel, Some(palette().search), None);
    title(f.buffer_mut(), at.panel, view);
    f.render_widget(Paragraph::new(super::palette::search_line_with(&view.query, PLACEHOLDER)), at.search);

    let width = at.band.width as usize;
    if view.rows.is_empty() {
        f.render_widget(
            Paragraph::new(Line::from(Span::styled(view.empty_label(), Style::default().fg(palette().muted)))),
            at.band,
        );
    } else {
        let content: Vec<Line> = view
            .rows
            .iter()
            .enumerate()
            .map(|(i, row)| row_line(row, width, view.selected == Some(i)))
            .collect();
        let lines = bleed_block_lines(content, view.selected, width, palette().selection);
        let visible: Vec<Line> = lines.into_iter().skip(at.scroll).take(at.band.height as usize).collect();
        f.render_widget(Paragraph::new(visible), at.band);
    }

    let color = if view.notice.is_some() { palette().ansi_yellow } else { palette().muted };
    let footer: Vec<Line> = footer_lines(view, at.footer.width as usize)
        .into_iter()
        .map(|line| Line::from(Span::styled(line, Style::default().fg(color))))
        .collect();
    f.render_widget(Paragraph::new(footer), at.footer);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::overlay::palette::{Menu, MenuAction, Palette, PaletteStep};
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
    use shelbi_app::overlay::palette_menu::{MenuCancel, MenuRow};
    use shelbi_app::panes::{LaunchKind, RunnerKey};
    use shelbi_core::RunnerKind;

    fn load(kind: LaunchKind) -> MenuAction {
        MenuAction::LoadPane(kind)
    }

    fn menu() -> Menu {
        let sub = |title: &str, rows| Menu { title: title.into(), context: None, rows, on_cancel: None };
        let runner = |kind| load(LaunchKind::Runner(RunnerKey::Cli(kind)));
        Menu {
            title: "New pane".into(),
            context: Some("~/src/shelbi".into()),
            rows: vec![
                MenuRow::action("Shell", load(LaunchKind::Shell)).with_detail("zsh"),
                MenuRow::action("Editor", load(LaunchKind::Editor)).with_detail("Neovim"),
                MenuRow::submenu(
                    "Runner",
                    sub(
                        "Runner",
                        vec![
                            MenuRow::action("Claude Code", runner(RunnerKind::Claude)),
                            MenuRow::action("Grok", runner(RunnerKind::Grok))
                                .with_detail("not installed")
                                .disabled("`grok` isn't installed. Install Grok, then split again."),
                        ],
                    ),
                ),
                MenuRow::submenu("Agent", sub("Agent", vec![])),
            ],
            on_cancel: Some(MenuCancel { label: "shell".into(), action: load(LaunchKind::Shell) }),
        }
    }

    /// Feed `code` the way the shell does: its palette binding resolved.
    fn press(p: &mut Palette, code: KeyCode) -> PaletteStep {
        let ev = KeyEvent::new(code, KeyModifiers::NONE);
        let keymaps = shelbi_state::keymap::validate_keymaps_yaml("", None).0;
        let action = crate::keymap::chord_from_event(ev).and_then(|c| keymaps.palette.dispatch(c));
        p.handle_key(ev, action)
    }

    fn draw(p: &Palette) -> (Buffer, Rect) {
        use ratatui::{backend::TestBackend, Terminal};
        let mut term = Terminal::new(TestBackend::new(80, 24)).unwrap();
        let rect = p.overlay_rect(Rect::new(0, 0, 80, 24));
        term.draw(|f| p.render(f, rect)).unwrap();
        (term.backend().buffer().clone(), rect)
    }

    fn text(buf: &Buffer) -> Vec<String> {
        (0..buf.area.height)
            .map(|y| (0..buf.area.width).map(|x| buf[(x, y)].symbol().to_string()).collect::<String>())
            .collect()
    }

    /// The (col, row) where `needle` starts.
    fn find(buf: &Buffer, needle: &str) -> (u16, u16) {
        for (y, row) in text(buf).iter().enumerate() {
            if let Some(i) = row.find(needle) {
                return (row[..i].chars().count() as u16, y as u16);
            }
        }
        panic!("{needle:?} isn't drawn:\n{}", text(buf).join("\n"));
    }

    fn click(p: &mut Palette, rect: Rect, (col, row): (u16, u16)) -> PaletteStep {
        let m = MouseEvent { kind: MouseEventKind::Down(MouseButton::Left), column: col, row, modifiers: KeyModifiers::NONE };
        p.handle_mouse(rect, m)
    }

    #[test]
    fn the_load_menu_draws_its_breadcrumb_rows_and_hints() {
        let p = Palette::for_menu(menu());
        let (buf, rect) = draw(&p);
        let rows = text(&buf);
        let top = &rows[rect.y as usize];
        assert!(top.contains(" New pane · ~/src/shelbi "), "{top}");
        let editor = &rows[find(&buf, "Editor").1 as usize];
        assert!(editor.trim_end().ends_with("Neovim  │"), "{editor}");
        let runner = &rows[find(&buf, "Runner").1 as usize];
        assert!(runner.trim_end().ends_with("›  │"), "{runner}");
        let footer = &rows[(rect.y + rect.height - 2) as usize];
        assert!(footer.contains("enter open · → submenu · esc shell"), "{footer}");
        assert!(rows[rect.y as usize + 1].contains("❯ Type to filter"));
        // The first row has the selection fill.
        let (x, y) = find(&buf, "Shell");
        assert_eq!(buf[(x, y)].bg, palette().selection);
        // Four rows at the bleed pitch, and the chrome: the panel fits them.
        assert_eq!(rect.height, crate::sidebar::nav_lines(4) as u16 + 6);
    }

    #[test]
    fn esc_in_the_load_menu_opens_a_shell() {
        let mut p = Palette::for_menu(menu());
        assert_eq!(press(&mut p, KeyCode::Esc), PaletteStep::Pick(load(LaunchKind::Shell)));
        // A click outside the panel does the same.
        let mut p = Palette::for_menu(menu());
        let (_, rect) = draw(&p);
        assert_eq!(click(&mut p, rect, (0, 23)), PaletteStep::Pick(load(LaunchKind::Shell)));
    }

    #[test]
    fn esc_in_a_submenu_goes_back_one_level() {
        let mut p = Palette::for_menu(menu());
        press(&mut p, KeyCode::Down);
        press(&mut p, KeyCode::Down);
        assert_eq!(press(&mut p, KeyCode::Right), PaletteStep::Continue);
        let (buf, rect) = draw(&p);
        let rows = text(&buf);
        assert!(rows[rect.y as usize].contains(" New pane › Runner · ~/src/shelbi "));
        assert!(rows[(rect.y + rect.height - 2) as usize].contains("enter open · ← back · esc back"));
        // Grok is dimmed, with its detail.
        let (x, y) = find(&buf, "Grok");
        assert_eq!(buf[(x, y)].fg, palette().muted);
        assert!(rows[y as usize].contains("not installed"));

        assert_eq!(press(&mut p, KeyCode::Esc), PaletteStep::Continue);
        let (buf, rect) = draw(&p);
        assert!(text(&buf)[rect.y as usize].contains(" New pane · "));
    }

    #[test]
    fn a_dimmed_row_puts_its_reason_in_the_footer() {
        let mut p = Palette::for_menu(menu());
        press(&mut p, KeyCode::Down);
        press(&mut p, KeyCode::Down);
        press(&mut p, KeyCode::Enter);
        press(&mut p, KeyCode::Down);
        assert_eq!(press(&mut p, KeyCode::Enter), PaletteStep::Continue);
        let (buf, rect) = draw(&p);
        let (x, y) = find(&buf, "`grok` isn't installed.");
        assert_eq!(buf[(x, y)].fg, palette().ansi_yellow);
        // All of it shows, wrapped, and the panel grew to hold it.
        let all = text(&buf).join(" ");
        assert!(all.contains("then split") && all.contains("again."), "{all}");
        assert_eq!(rect.y + rect.height - 1, y + 2, "the last footer row sits on the border");
        assert!(rect.height > crate::sidebar::nav_lines(2) as u16 + 6);
    }

    #[test]
    fn the_mouse_walks_the_menu_and_a_crumb_goes_back() {
        let mut p = Palette::for_menu(menu());
        let (buf, rect) = draw(&p);
        // Hovering a row selects it.
        let editor = find(&buf, "Editor");
        let m = MouseEvent { kind: MouseEventKind::Moved, column: editor.0, row: editor.1, modifiers: KeyModifiers::NONE };
        p.handle_mouse(rect, m);
        assert_eq!(p.inner().menu_view().unwrap().selected, Some(1));
        // A click on Runner opens it.
        assert_eq!(click(&mut p, rect, find(&buf, "Runner")), PaletteStep::Continue);
        let (buf, rect) = draw(&p);
        assert_eq!(p.inner().menu_depth(), 2);
        // The first crumb goes back to the top; the `›` between them doesn't.
        let crumb = find(&buf, "New pane");
        assert_eq!(click(&mut p, rect, (crumb.0 + 9, crumb.1)), PaletteStep::Continue);
        assert_eq!(p.inner().menu_depth(), 2);
        assert_eq!(click(&mut p, rect, crumb), PaletteStep::Continue);
        assert_eq!(p.inner().menu_depth(), 1);
        // A click on an action row picks it.
        let (buf, rect) = draw(&p);
        assert_eq!(click(&mut p, rect, find(&buf, "Editor")), PaletteStep::Pick(load(LaunchKind::Editor)));
    }

    #[test]
    fn typing_filters_within_a_submenu() {
        let mut p = Palette::for_menu(menu());
        press(&mut p, KeyCode::Char('r'));
        press(&mut p, KeyCode::Enter);
        press(&mut p, KeyCode::Char('g'));
        let (buf, _) = draw(&p);
        let rows = text(&buf).join("\n");
        assert!(rows.contains("❯ g"), "the level's query is in the query line");
        assert!(!rows.contains("Type to filter"));
        assert!(rows.contains("Grok") && !rows.contains("Claude Code") && !rows.contains("Shell"));
        // An empty level says so.
        press(&mut p, KeyCode::Char('q'));
        let (buf, _) = draw(&p);
        assert!(text(&buf).join("\n").contains("No matches"));
    }

    #[test]
    fn hints_spell_the_terminals_keys() {
        use shelbi_app::overlay::palette_menu::MenuHint;
        let hint = |key, label: &str| MenuHint { key, label: label.into() };
        let line = hints_line(&[hint(HintKey::Enter, "open"), hint(HintKey::Left, "back"), hint(HintKey::Esc, "back")]);
        assert_eq!(line, "enter open · ← back · esc back");
        assert_eq!(crumb_hits(Rect::new(10, 3, 40, 8), &["New pane".into(), "Runner".into()]), [(12, 8), (23, 6)]);
    }
}
