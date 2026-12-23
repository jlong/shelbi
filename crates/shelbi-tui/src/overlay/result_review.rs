//! A result issue's review in the TUI: the result card, over the main area
//! where the diff would be (`Plans/standalone-project-workflows.md` §3).
//!
//! ```text
//! ┌ Deploy v1.8.2 ──────────────────────────────────────────┐
//! │ ✓ Result · succeeded · bravo · 4m ago        Round 1 of 1 │
//! │                                                          │
//! │ Deployed v1.8.2 to production. Health checks pass.       │
//! │                                                          │
//! │ Links                                                    │
//! │   status.example.com/deploys/812                         │
//! │   docs: Plans/auth.md                                    │
//! │                                                          │
//! │ [ Accept ]   [ Send Back… ]   [ Open Workspace ]          │
//! └──────────────────────────────────────────────────────────┘
//! ```
//!
//! The model is the shared [`ResultReview`]: its controls, keys, rounds and
//! the failed-accept confirm. This file draws it and maps clicks; the wheel
//! and the page keys scroll the text.

use crossterm::event::{KeyCode, KeyEvent, MouseButton, MouseEvent, MouseEventKind};
use ratatui::{
    layout::Rect,
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::Paragraph,
    Frame,
};
use shelbi_app::review::result::{ResultControl, ResultEffect, ResultReview, ACCEPT_FAILED_QUESTION};
use unicode_width::UnicodeWidthStr;

use crate::theme::palette;

/// The columns between two buttons.
const GAP: usize = 3;

/// The result card: the shared model, the text's scroll, and where the last
/// draw put each control.
pub struct ResultCard {
    review: ResultReview,
    scroll: u16,
    hits: Vec<(ResultControl, Rect)>,
    /// The text area's height at the last draw: a page.
    page: u16,
    /// The scrolled lines' count at the last draw.
    lines: u16,
}

impl ResultCard {
    pub fn new(review: ResultReview) -> Self {
        ResultCard {
            review,
            scroll: 0,
            hits: Vec::new(),
            page: 10,
            lines: 0,
        }
    }

    pub fn review(&self) -> &ResultReview {
        &self.review
    }

    pub fn review_mut(&mut self) -> &mut ResultReview {
        &mut self.review
    }

    /// One key. Page Up/Down, Home and End scroll the text; the rest are the
    /// card's ([`ResultReview::handle_key`]).
    pub fn handle_key(&mut self, ev: KeyEvent) -> ResultEffect {
        match ev.code {
            KeyCode::PageDown => self.scroll_by(self.page.max(1) as i32),
            KeyCode::PageUp => self.scroll_by(-(self.page.max(1) as i32)),
            KeyCode::Home => self.scroll = 0,
            KeyCode::End => self.scroll = self.max_scroll(),
            _ => {
                let round = self.review.round_label();
                let effect = match crate::keymap::chord_from_event(ev) {
                    Some(chord) => self.review.handle_key(chord),
                    None => ResultEffect::None,
                };
                if self.review.round_label() != round {
                    self.scroll = 0;
                }
                return effect;
            }
        }
        ResultEffect::None
    }

    /// A mouse event over the card: the wheel scrolls, a click presses the
    /// control under it.
    pub fn handle_mouse(&mut self, m: MouseEvent) -> ResultEffect {
        match m.kind {
            MouseEventKind::ScrollDown => self.scroll_by(1),
            MouseEventKind::ScrollUp => self.scroll_by(-1),
            MouseEventKind::Down(MouseButton::Left) => {
                let hit = self.hits.iter().find(|(_, r)| {
                    m.row == r.y && m.column >= r.x && m.column < r.x + r.width
                });
                if let Some((control, _)) = hit.copied() {
                    return self.review.click(control);
                }
            }
            _ => {}
        }
        ResultEffect::None
    }

    fn max_scroll(&self) -> u16 {
        self.lines.saturating_sub(self.page)
    }

    fn scroll_by(&mut self, delta: i32) {
        let next = (self.scroll as i32 + delta).clamp(0, self.max_scroll() as i32);
        self.scroll = next as u16;
    }

    /// Paint the card into `area`.
    pub fn render(&mut self, f: &mut Frame, area: Rect) {
        self.hits.clear();
        super::dialog_frame(f.buffer_mut(), area, None, Some(self.review.title()));
        let inner = super::dialog_content(area);
        if inner.height < 4 || inner.width < 8 {
            return;
        }
        let width = inner.width as usize;
        let now = chrono::Utc::now();
        let tone = outcome_color(self.review.outcome());

        // The header: outcome, who and when, and the round at the right.
        let mut left = vec![Span::styled(
            self.review.heading(),
            Style::default().fg(tone).add_modifier(Modifier::BOLD),
        )];
        let byline = self.review.byline(now);
        if !byline.is_empty() {
            left.push(Span::styled(format!(" · {byline}"), Style::default().fg(palette().muted)));
        }
        let round = round_text(&self.review);
        let used: usize = left.iter().map(|s| s.content.width()).sum();
        let pad = width.saturating_sub(used + round.width());
        if !round.is_empty() && pad > 0 {
            left.push(Span::raw(" ".repeat(pad)));
            left.push(Span::styled(round, Style::default().fg(palette().muted)));
        }
        f.render_widget(Paragraph::new(Line::from(left)), Rect { height: 1, ..inner });

        // The bottom: the confirm's question or a status line, then the
        // buttons.
        let note = if self.review.is_confirming() {
            Some((ACCEPT_FAILED_QUESTION.to_string(), palette().ansi_red))
        } else {
            self.review.status_line().map(|s| (s.to_string(), palette().ansi_red))
        };
        let buttons_y = inner.y + inner.height - 1;
        let mut text_bottom = buttons_y.saturating_sub(1);
        if let Some((line, color)) = note {
            let y = buttons_y.saturating_sub(1);
            f.render_widget(
                Paragraph::new(Line::from(Span::styled(truncate(&line, width), Style::default().fg(color)))),
                Rect { y, height: 1, ..inner },
            );
            text_bottom = y.saturating_sub(1);
        }
        self.render_buttons(f, Rect { y: buttons_y, height: 1, ..inner });

        // The scrolled text: the description link, the result, the links.
        let top = inner.y + 2;
        let height = text_bottom.saturating_sub(top);
        self.page = height;
        let mut lines: Vec<(Line<'static>, Option<ResultControl>)> = Vec::new();
        let focus = self.review.focus();
        if self.review.has_body() {
            let label = "More: ";
            let desc = truncate(&self.review.description(), width.saturating_sub(label.len()));
            let style = control_style(focus == ResultControl::More);
            lines.push((
                Line::from(vec![Span::styled(label, style), Span::styled(desc, Style::default().fg(palette().muted))]),
                Some(ResultControl::More),
            ));
            lines.push((Line::raw(""), None));
        }
        for line in crate::markdown::render_note(self.review.text(), width) {
            lines.push((line, None));
        }
        let links = self.review.links();
        if !links.is_empty() {
            lines.push((Line::raw(""), None));
            lines.push((
                Line::from(Span::styled("Links", Style::default().fg(palette().white).add_modifier(Modifier::BOLD))),
                None,
            ));
            for (n, link) in links.iter().enumerate() {
                let control = ResultControl::Link(n);
                let label = truncate(&link.label, width.saturating_sub(2));
                lines.push((
                    Line::from(vec![Span::raw("  "), Span::styled(label, control_style(focus == control))]),
                    Some(control),
                ));
            }
        }
        self.lines = lines.len() as u16;
        // Keep a focused control in view.
        if let Some(at) = lines.iter().position(|(_, c)| *c == Some(focus)) {
            let at = at as u16;
            if at < self.scroll {
                self.scroll = at;
            } else if height > 0 && at >= self.scroll + height {
                self.scroll = at + 1 - height;
            }
        }
        self.scroll = self.scroll.min(self.max_scroll());
        for (row, (line, control)) in lines.into_iter().skip(self.scroll as usize).take(height as usize).enumerate() {
            let rect = Rect {
                y: top + row as u16,
                height: 1,
                ..inner
            };
            if let Some(control) = control {
                let w = line.width().min(width) as u16;
                self.hits.push((control, Rect { width: w, ..rect }));
            }
            f.render_widget(Paragraph::new(line), rect);
        }
    }

    fn render_buttons(&mut self, f: &mut Frame, row: Rect) {
        let focus = self.review.focus();
        let held = self.review.is_deciding();
        let mut spans = Vec::new();
        let mut x = row.x;
        for (i, control) in self.review.buttons().into_iter().enumerate() {
            if i > 0 {
                spans.push(Span::raw(" ".repeat(GAP)));
                x += GAP as u16;
            }
            let label = format!("[ {} ]", control.label());
            let w = label.width() as u16;
            let inert = held && control != ResultControl::OpenWorkspace;
            let style = if inert {
                Style::default().fg(palette().muted)
            } else {
                control_style(focus == control)
            };
            self.hits.push((control, Rect::new(x, row.y, w, 1)));
            x += w;
            spans.push(Span::styled(label, style));
        }
        f.render_widget(Paragraph::new(Line::from(spans)), row);
    }
}

/// A result's outcome color: green, yellow for partial, red for failed,
/// muted with none (the card's heading and the sidebar row's line).
pub(crate) fn outcome_color(outcome: Option<shelbi_core::ResultOutcome>) -> ratatui::style::Color {
    use shelbi_app::review::result::OutcomeTone;
    match OutcomeTone::of(outcome) {
        OutcomeTone::Success => palette().ansi_green,
        OutcomeTone::Warning => palette().ansi_yellow,
        OutcomeTone::Error => palette().ansi_red,
        OutcomeTone::Muted => palette().muted,
    }
}

/// `Round 1 of 2`, with `‹` / `›` where an earlier or later round is (`[` /
/// `]` show it).
fn round_text(review: &ResultReview) -> String {
    let label = review.round_label();
    if label.is_empty() {
        return label;
    }
    let before = if review.has_earlier() { "‹ " } else { "" };
    let after = if review.has_later() { " ›" } else { "" };
    format!("{before}{label}{after}")
}

/// A control: cyan, reversed and bold when focused (the review dialog's
/// buttons).
fn control_style(focused: bool) -> Style {
    let style = Style::default().fg(palette().ansi_cyan);
    if focused {
        style.add_modifier(Modifier::REVERSED | Modifier::BOLD)
    } else {
        style
    }
}

/// `text` within `max` columns, cut with `…`.
fn truncate(text: &str, max: usize) -> String {
    if text.width() <= max {
        return text.to_string();
    }
    let mut out = String::new();
    for c in text.chars() {
        if out.width() + 1 >= max {
            break;
        }
        out.push(c);
    }
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::KeyModifiers;
    use shelbi_app::review::result::{LinkTarget, ResultInfo, ResultRound};
    use shelbi_core::ResultOutcome;

    fn card(outcome: ResultOutcome) -> ResultCard {
        ResultCard::new(ResultReview::new(ResultInfo {
            task_id: "deploy".into(),
            title: "Deploy v1.8.2".into(),
            task: None,
            rounds: vec![ResultRound {
                round: 1,
                outcome,
                links: vec!["https://status.example.com/deploys/812".into(), "docs:Plans/auth.md".into()],
                body: "Deployed v1.8.2 to production. Health checks pass.\n\n- Previous version: v1.8.1".into(),
                workspace: Some("bravo".into()),
                saved_at: chrono::Utc::now() - chrono::Duration::minutes(4),
            }],
        }))
    }

    fn draw(card: &mut ResultCard) -> String {
        let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(64, 16)).unwrap();
        term.draw(|f| card.render(f, Rect::new(0, 0, 64, 16))).unwrap();
        let buf = term.backend().buffer().clone();
        (0..buf.area.height)
            .map(|y| (0..buf.area.width).map(|x| buf[(x, y)].symbol().to_string()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    #[test]
    fn it_shows_the_result_its_links_and_buttons_and_no_branch() {
        let mut c = card(ResultOutcome::Succeeded);
        let screen = draw(&mut c);
        for needle in [
            "Deploy v1.8.2",
            "✓ Result · succeeded · bravo · 4m ago",
            "Round 1 of 1",
            "Deployed v1.8.2 to production.",
            "Links",
            "status.example.com/deploys/812",
            "docs: Plans/auth.md",
            "[ Accept ]",
            "[ Send Back… ]",
            "[ Open Workspace ]",
        ] {
            assert!(screen.contains(needle), "{needle:?} missing:\n{screen}");
        }
        for absent in ["View Diff", "⎇", "Pull request"] {
            assert!(!screen.contains(absent), "{absent:?} shown:\n{screen}");
        }
    }

    #[test]
    fn a_failed_result_asks_before_accepting() {
        let mut c = card(ResultOutcome::Failed);
        let screen = draw(&mut c);
        assert!(screen.contains("✗ Result · failed"), "{screen}");
        assert_eq!(c.handle_key(key(KeyCode::Enter)), ResultEffect::None);
        let screen = draw(&mut c);
        assert!(screen.contains(ACCEPT_FAILED_QUESTION), "{screen}");
        assert!(screen.contains("[ Accept Anyway ]") && screen.contains("[ Cancel ]"), "{screen}");
        assert_eq!(c.handle_key(key(KeyCode::Left)), ResultEffect::None);
        assert_eq!(c.handle_key(key(KeyCode::Enter)), ResultEffect::Accept);
    }

    #[test]
    fn clicks_press_the_buttons_and_open_the_links() {
        let mut c = card(ResultOutcome::Succeeded);
        draw(&mut c);
        let at = |c: &ResultCard, control: ResultControl| {
            let r = c.hits.iter().find(|(k, _)| *k == control).unwrap().1;
            MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: r.x,
                row: r.y,
                modifiers: KeyModifiers::NONE,
            }
        };
        let send_back = at(&c, ResultControl::SendBack);
        assert_eq!(c.handle_mouse(send_back), ResultEffect::SendBack);
        let doc = at(&c, ResultControl::Link(1));
        assert_eq!(c.handle_mouse(doc), ResultEffect::OpenLink(LinkTarget::Doc("Plans/auth.md".into())));
        let ws = at(&c, ResultControl::OpenWorkspace);
        assert_eq!(c.handle_mouse(ws), ResultEffect::OpenWorkspace("bravo".into()));
    }
}
