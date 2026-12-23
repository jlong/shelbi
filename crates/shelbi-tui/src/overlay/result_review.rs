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
//! An issue of a project with No Git lists the files it changed in the
//! project's folder (§9), under its result or, with none, in its place:
//!
//! ```text
//! ┌ Update the onboarding checklist ─────────────────────────┐
//! │ Changed files · 3               Already in ~/Work/handbook │
//! │                                                          │
//! │   M  onboarding/checklist.md                             │
//! │   A  onboarding/laptop-setup.md                          │
//! │   D  onboarding/old-checklist.md                         │
//! │                                                          │
//! │ Includes any edits you made while this was in progress.  │
//! │                                                          │
//! │ [ Accept ]   [ Send Back… ]   [ Open Folder ]             │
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
use shelbi_app::diff::FileStatus;
use shelbi_app::review::result::{
    ChangedFiles, ResultControl, ResultEffect, ResultReview, ACCEPT_FAILED_QUESTION,
};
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
        // The header: the result's, or with no result the changed files'.
        let files = self.review.changed_files();
        let shows_result = self.review.shows_result();
        let header = match &files {
            Some(files) if !shows_result => files_heading(files, width),
            _ => self.result_heading(width),
        };
        f.render_widget(Paragraph::new(header), Rect { height: 1, ..inner });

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

        // The scrolled text: the description link, the result, the links, the
        // changed files.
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
        if shows_result {
            for line in crate::markdown::render_note(self.review.text(), width) {
                lines.push((line, None));
            }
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
        if let Some(files) = &files {
            if shows_result {
                lines.push((Line::raw(""), None));
                lines.push((files_heading(files, width), None));
            }
            lines.extend(files_lines(files, width).into_iter().map(|l| (l, None)));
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

    /// The result's header: outcome, who and when, and the round at the right.
    fn result_heading(&self, width: usize) -> Line<'static> {
        let mut left = vec![Span::styled(
            self.review.heading(),
            Style::default().fg(outcome_color(self.review.outcome())).add_modifier(Modifier::BOLD),
        )];
        let byline = self.review.byline(chrono::Utc::now());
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
        Line::from(left)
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
            let inert = held && control.decides();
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

/// `Changed files · 3`, with where they are at the right when it fits.
fn files_heading(files: &ChangedFiles, width: usize) -> Line<'static> {
    const PLACE: &str = "Already in ";
    let heading = Span::styled(
        files.heading.clone(),
        Style::default().fg(palette().white).add_modifier(Modifier::BOLD),
    );
    let used = files.heading.width();
    // Two columns between them, and enough of the folder to tell it by.
    let room = width.saturating_sub(used + 2 + PLACE.len());
    if room < files.folder.width().min(12) {
        return Line::from(heading);
    }
    let place = format!("{PLACE}{}", truncate_start(&files.folder, room));
    let pad = width.saturating_sub(used + place.width());
    Line::from(vec![
        heading,
        Span::raw(" ".repeat(pad)),
        Span::styled(place, Style::default().fg(palette().muted)),
    ])
}

/// The changed files, `M  onboarding/checklist.md` each, and the line under
/// them, wrapped.
fn files_lines(files: &ChangedFiles, width: usize) -> Vec<Line<'static>> {
    const INDENT: usize = 5;
    let mut out: Vec<Line<'static>> = files
        .files
        .iter()
        .map(|file| {
            Line::from(vec![
                Span::raw("  "),
                Span::styled(file.status.letter().to_string(), Style::default().fg(status_color(file.status))),
                Span::raw("  "),
                Span::raw(truncate_start(&file.path, width.saturating_sub(INDENT))),
            ])
        })
        .collect();
    let muted = Style::default().fg(palette().muted);
    if let Some(more) = &files.more {
        out.push(Line::from(Span::styled(format!("{}{more}", " ".repeat(INDENT)), muted)));
    }
    if !files.note.is_empty() {
        if !out.is_empty() {
            out.push(Line::raw(""));
        }
        out.extend(crate::linear_rows::wrap(&files.note, width).into_iter().map(|l| Line::from(Span::styled(l, muted))));
    }
    out
}

/// A change letter's color, the diff's file list's.
fn status_color(status: FileStatus) -> ratatui::style::Color {
    match status {
        FileStatus::Added => palette().ansi_green,
        FileStatus::Deleted => palette().ansi_red,
        FileStatus::Modified | FileStatus::Renamed => palette().ansi_cyan,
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

/// The end of `text` within `max` columns, cut with `…`: a path keeps its
/// file name.
fn truncate_start(text: &str, max: usize) -> String {
    if text.width() <= max {
        return text.to_string();
    }
    let mut from = text.len();
    for (i, _) in text.char_indices().rev() {
        if text[i..].width() + 1 > max {
            break;
        }
        from = i;
    }
    format!("…{}", &text[from..])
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
    use shelbi_app::review::result::{FolderReview, LinkTarget, ResultInfo, ResultRound};
    use shelbi_state::folder_listing::{Change, ChangeKind, FolderChanges};
    use shelbi_core::ResultOutcome;

    fn card(outcome: ResultOutcome) -> ResultCard {
        ResultCard::new(ResultReview::new(ResultInfo {
            task_id: "deploy".into(),
            title: "Deploy v1.8.2".into(),
            rounds: vec![ResultRound {
                round: 1,
                outcome,
                links: vec!["https://status.example.com/deploys/812".into(), "docs:Plans/auth.md".into()],
                body: "Deployed v1.8.2 to production. Health checks pass.\n\n- Previous version: v1.8.1".into(),
                workspace: Some("bravo".into()),
                saved_at: chrono::Utc::now() - chrono::Duration::minutes(4),
            }],
            ..Default::default()
        }))
    }

    /// A No Git issue that changed `files` (`(kind, path)`, of `total`).
    fn folder_card(files: &[(ChangeKind, &str)], total: usize, rounds: Vec<ResultRound>) -> ResultCard {
        let files = files.iter().map(|(kind, path)| Change { path: path.to_string(), kind: *kind }).collect();
        ResultCard::new(ResultReview::new(ResultInfo {
            task_id: "checklist".into(),
            title: "Update the onboarding checklist".into(),
            rounds,
            result_optional: true,
            folder: Some(FolderReview {
                path: "/home/ada/Work/handbook".into(),
                label: "~/Work/handbook".into(),
                changes: Some(FolderChanges { total, files, gave_up: false }),
            }),
            ..Default::default()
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
    fn a_folder_issue_lists_the_files_it_changed() {
        let files = [
            (ChangeKind::Modified, "onboarding/checklist.md"),
            (ChangeKind::Added, "onboarding/laptop-setup.md"),
            (ChangeKind::Deleted, "onboarding/a-folder-with-a-long-name/and-another-one/old-checklist.md"),
        ];
        let mut c = folder_card(&files, 3, Vec::new());
        let screen = draw(&mut c);
        let row = |needle: &str| screen.lines().find(|l| l.contains(needle)).unwrap_or_else(|| panic!("{needle:?}:\n{screen}"));
        assert!(row("Changed files · 3").trim_end_matches(['│', ' ']).ends_with("Already in ~/Work/handbook"), "{screen}");
        assert!(row("onboarding/checklist.md").contains("  M  onboarding/checklist.md"), "{screen}");
        assert!(row("laptop-setup.md").contains("  A  "), "{screen}");
        // A path too long for the card keeps its file name.
        assert!(row("old-checklist.md").contains("  D  …"), "{screen}");
        for needle in ["Includes any edits you made while this was in progress.", "[ Send Back… ]", "[ Open Folder ]"] {
            assert!(screen.contains(needle), "{needle:?} missing:\n{screen}");
        }
        for absent in ["Result", "No result", "Open Workspace", "more"] {
            assert!(!screen.contains(absent), "{absent:?} shown:\n{screen}");
        }
        c.handle_key(key(KeyCode::Right));
        c.handle_key(key(KeyCode::Right));
        assert_eq!(c.handle_key(key(KeyCode::Enter)), ResultEffect::OpenFolder("/home/ada/Work/handbook".into()));

        // With more than the list names, and a result, both show, scrolled.
        let round = card(ResultOutcome::Succeeded).review().round().unwrap().clone();
        let mut c = folder_card(&files, 612, vec![round]);
        let screen = draw(&mut c);
        assert!(screen.contains("✓ Result · succeeded"), "{screen}");
        c.handle_key(key(KeyCode::End));
        let screen = draw(&mut c);
        assert!(screen.contains("Changed files · 612") && screen.contains("and 609 more"), "{screen}");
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
