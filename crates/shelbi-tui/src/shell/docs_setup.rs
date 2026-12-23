//! The Documentation's first run in the TUI (`docs-setup-onboarding`): the
//! two steps of `shelbi_app::docs_onboarding` in the main area, for a
//! project with no docs. The desktop app draws the same steps from the same
//! state (`desktop/src/views/docs_onboarding.rs`); this only renders it and
//! turns keys and clicks into its calls.
//!
//! ```text
//!   1  Your project’s docs · the intro · [ Get started ]
//!   2  Where do you want to store your docs?
//!      (●) A separate branch in this repo · Branch [ docs/planning ]
//!      ( ) A folder in the repo · Folder [ docs/ ]
//!      ──────────────────────────────────────────  [ Set up docs ]
//!   3  Setting up your docs
//!      ✓ Saved the project’s settings
//!      ⠹ Checking GitHub for docs/planning…
//!        Create the docs branch
//! ```
//!
//! The third replaces either while the docs are being set up, by this client
//! or by the hub on its own. A failed one says where and why, over Back and
//! Try Again ([`progress_lines`], which Settings ▸ Documentation draws too).
//!
//! Keys (the tree's or the main area's, whichever has them): on step 1
//! Enter or Space is Get started and Esc leaves the Documentation; on step 2
//! Tab / Shift+Tab and ↑ ↓ move between a choice, its field and Set up docs,
//! Enter or Space on a choice picks it (← → step between them), typing in a
//! field edits it (and picks its choice), Enter in a field or on the button
//! sets the docs up, and Esc goes back to step 1. A click picks a choice,
//! focuses a field, or presses a button. During a setup only Esc does
//! anything (it leaves the Documentation; the setup goes on). On a failed one
//! Tab and the arrows move between Back and Try Again, and Esc is Back.
//!
//! The config's read and the setup run off the input loop as [`Msg::Setup`]
//! answers; nothing asks the hub to set anything up before Set up docs.

use std::time::Instant;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::{
    buffer::Buffer,
    layout::Rect,
    style::{Modifier, Style},
    text::{Line, Span},
};
use shelbi_app::docs_onboarding::{
    self as model, DocsSetupStep, CHOOSE_BODY, CHOOSE_TITLE, GET_STARTED, INTRO_BODY, INTRO_TITLE, LOADING, SET_UP, SOURCES,
};
use shelbi_app::docs_setup::{SetupProgress, BACK, TRY_AGAIN};
use shelbi_app::settings::machine_check::StageState;
use shelbi_core::DocsSource;

use super::super::settings::machine_form::spinner;
use super::{DocsPage, DocsStep, Msg};
use crate::button::{self, Align, Button};
use crate::panel::{self, display_width};
use crate::textbox::{self, Textbox};
use crate::theme::palette;

/// The widest the steps' column grows.
const COLUMN_W: usize = 72;
/// The intro's narrower column.
const INTRO_W: usize = 60;

/// A control step 2's keys stop on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SetupItem {
    GetStarted,
    Choice(DocsSource),
    Field(DocsSource),
    SetUp,
    /// A failed setup's buttons.
    Back,
    TryAgain,
}

/// The spinner's frame as last drawn, so a setup redraws only as it turns.
#[derive(Debug, Default)]
pub(crate) struct SetupFrame(u128);

impl SetupFrame {
    /// Whether `progress` runs and its spinner is on another frame than when
    /// last asked.
    pub(crate) fn advance(&mut self, progress: &SetupProgress, now: Instant) -> bool {
        let frame = progress.elapsed(now).as_millis() / FRAME_MS;
        progress.busy() && std::mem::replace(&mut self.0, frame) != frame
    }
}

/// How long a spinner's frame shows.
const FRAME_MS: u128 = 100;

/// The setup's steps at `w` columns: each with its mark (a failed one's
/// reason under it), then the note that it's slow.
pub(crate) fn progress_lines(progress: &SetupProgress, now: Instant, w: usize) -> Vec<Line<'static>> {
    let p = palette();
    let muted = Style::default().fg(p.muted);
    let red = Style::default().fg(p.red);
    let mut out = Vec::new();
    for step in progress.steps() {
        let (mark, color, text) = match step.state {
            StageState::Waiting | StageState::Skipped => (' ', p.muted, muted),
            StageState::Running => (spinner(Some(progress.elapsed(now))), p.yellow, Style::default().fg(p.foreground)),
            StageState::Passed => ('✓', p.green, Style::default().fg(p.foreground)),
            StageState::Attention => ('!', p.yellow, Style::default().fg(p.foreground)),
            StageState::Failed => ('✗', p.red, red),
        };
        for (i, line) in wrap_text(&step.text, w.saturating_sub(2)).into_iter().enumerate() {
            let mark = if i == 0 { mark } else { ' ' };
            out.push(Line::from(vec![
                Span::styled(format!("{mark} "), Style::default().fg(color)),
                Span::styled(line, text),
            ]));
        }
        for line in step.detail.iter().flat_map(|d| wrap_text(d, w.saturating_sub(2))) {
            out.push(Line::from(vec![Span::raw("  "), Span::styled(line, muted)]));
        }
    }
    if let Some(note) = progress.slow_note(now) {
        out.push(Line::default());
        out.extend(wrap_text(&note, w).into_iter().map(|l| Line::from(Span::styled(l, muted))));
    }
    out
}

impl DocsPage {
    /// Whether the hub says the project has no docs (the first run shows).
    pub(super) fn not_set_up(&self) -> bool {
        self.status.as_ref().is_some_and(|s| !s.set_up)
    }

    /// Run the first run's waiting work (its config read, its setup).
    pub(super) fn run_setup(&mut self) {
        for work in self.setup.take_work() {
            self.in_flight += 1;
            let (store, ask, tx) = (self.store.clone(), self.ask.clone(), self.tx.clone());
            let spawned = std::thread::Builder::new()
                .name("shelbi-docs-setup".into())
                .spawn(move || {
                    let _ = tx.send(Msg::Setup(Box::new(work.run(store.as_ref(), &ask))));
                });
            if let Err(e) = spawned {
                self.in_flight -= 1;
                self.note = Some(format!("Couldn't start the docs' work: {e}"));
            }
        }
    }

    /// The first run's controls on its current step, in Tab order.
    fn setup_items(&self) -> Vec<SetupItem> {
        match self.setup.step() {
            DocsSetupStep::Intro => vec![SetupItem::GetStarted],
            DocsSetupStep::Choose => {
                let mut items = Vec::new();
                for source in SOURCES {
                    items.push(SetupItem::Choice(source));
                    if model::field_label(source).is_some() {
                        items.push(SetupItem::Field(source));
                    }
                }
                items.push(SetupItem::SetUp);
                items
            }
            DocsSetupStep::SettingUp if self.setup.progress().failed() => vec![SetupItem::Back, SetupItem::TryAgain],
            DocsSetupStep::SettingUp => Vec::new(),
        }
    }

    /// Keep focus on a control the step has.
    fn settle_setup_focus(&mut self) {
        let items = self.setup_items();
        if !items.contains(&self.setup_focus) {
            // A step's first control; a failed setup's Try Again.
            let first = if items.contains(&SetupItem::TryAgain) { items.last() } else { items.first() };
            self.setup_focus = first.copied().unwrap_or(self.setup_focus);
        }
    }

    fn step_setup_focus(&mut self, forward: bool) {
        let items = self.setup_items();
        let n = items.len();
        let at = items.iter().position(|i| *i == self.setup_focus).unwrap_or(0);
        self.setup_focus = items[if forward { (at + 1) % n } else { (at + n - 1) % n }];
    }

    #[cfg(test)]
    pub(crate) fn setup_focus(&self) -> SetupItem {
        self.setup_focus
    }

    #[cfg(test)]
    pub(crate) fn setup_state(&self) -> &shelbi_app::docs_onboarding::DocsOnboarding {
        &self.setup
    }

    /// Press `item`.
    fn press_setup(&mut self, item: SetupItem) {
        self.setup_focus = item;
        match item {
            SetupItem::GetStarted => {
                self.setup.get_started();
                // The chosen choice first.
                self.setup_focus = SetupItem::Choice(self.setup.source());
            }
            SetupItem::Choice(source) => self.setup.choose(source),
            SetupItem::Field(source) => self.setup.choose(source),
            SetupItem::SetUp | SetupItem::TryAgain => {
                if self.setup.set_up() {
                    self.run_setup();
                }
            }
            SetupItem::Back => self.setup.back(),
        }
    }

    /// A key while the first run shows.
    pub(super) fn handle_setup_key(&mut self, k: KeyEvent) -> DocsStep {
        self.settle_setup_focus();
        if self.setup.busy() {
            // Nothing to press while the docs are being set up.
            return if k.code == KeyCode::Esc { DocsStep::Back } else { DocsStep::Stay };
        }
        if self.setup.progress().failed() {
            match k.code {
                KeyCode::Tab | KeyCode::Right | KeyCode::Down => self.step_setup_focus(true),
                KeyCode::BackTab | KeyCode::Left | KeyCode::Up => self.step_setup_focus(false),
                KeyCode::Enter | KeyCode::Char(' ') => self.press_setup(self.setup_focus),
                KeyCode::Esc => self.press_setup(SetupItem::Back),
                _ => {}
            }
            self.settle_setup_focus();
            return DocsStep::Stay;
        }
        if self.setup.step() == DocsSetupStep::Intro {
            match k.code {
                KeyCode::Enter | KeyCode::Char(' ') => self.press_setup(SetupItem::GetStarted),
                KeyCode::Esc => return DocsStep::Back,
                _ => {}
            }
            return DocsStep::Stay;
        }
        // A field takes what it's typed.
        if let SetupItem::Field(source) = self.setup_focus {
            let ctrl_alt = k.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
            match k.code {
                KeyCode::Char(c) if !ctrl_alt => {
                    let mut text = self.setup.text(source).to_string();
                    text.push(c);
                    self.setup.set_text(source, &text);
                    self.setup.choose(source);
                    return DocsStep::Stay;
                }
                KeyCode::Backspace => {
                    let mut text = self.setup.text(source).to_string();
                    text.pop();
                    self.setup.set_text(source, &text);
                    self.setup.choose(source);
                    return DocsStep::Stay;
                }
                KeyCode::Enter => {
                    self.press_setup(SetupItem::SetUp);
                    self.setup_focus = SetupItem::Field(source);
                    return DocsStep::Stay;
                }
                _ => {}
            }
        }
        match k.code {
            KeyCode::Tab | KeyCode::Down => self.step_setup_focus(true),
            KeyCode::BackTab | KeyCode::Up => self.step_setup_focus(false),
            KeyCode::Left | KeyCode::Right if matches!(self.setup_focus, SetupItem::Choice(_)) => {
                self.setup.step_source(if k.code == KeyCode::Right { 1 } else { -1 });
                self.setup_focus = SetupItem::Choice(self.setup.source());
            }
            KeyCode::Enter | KeyCode::Char(' ') => self.press_setup(self.setup_focus),
            KeyCode::Esc => {
                self.setup.back();
                self.settle_setup_focus();
            }
            _ => {}
        }
        DocsStep::Stay
    }

    /// A click in the main area while the first run shows.
    pub(crate) fn click_setup(&mut self, x: u16, y: u16) {
        let hit = self.setup_hits.iter().rev().find(|(r, _)| panel::in_rect(*r, x, y)).map(|h| h.1);
        match hit {
            Some(item @ SetupItem::Field(_)) => {
                self.setup_focus = item;
                self.press_setup(item);
            }
            Some(item) => self.press_setup(item),
            None => {}
        }
    }

    // -----------------------------------------------------------------------
    // Drawing

    /// Draw the first run into the main area.
    pub(super) fn render_setup(&mut self, buf: &mut Buffer, area: Rect) {
        self.setup_hits.clear();
        if area.width < 8 || area.height < 4 {
            return;
        }
        self.settle_setup_focus();
        match self.setup.step() {
            DocsSetupStep::Intro => self.render_setup_intro(buf, area),
            DocsSetupStep::Choose => self.render_setup_choose(buf, area),
            DocsSetupStep::SettingUp => self.render_setup_progress(buf, area),
        }
    }

    /// The setup's steps, and a failed one's buttons.
    fn render_setup_progress(&mut self, buf: &mut Buffer, area: Rect) {
        let col = column(area, INTRO_W);
        let w = col.width as usize;
        let progress = self.setup.progress();
        let mut rows: Vec<(Line<'static>, Option<SetupItem>)> = vec![
            (Line::from(Span::styled(progress.title(), title_style())), None),
            (Line::default(), None),
        ];
        rows.extend(progress_lines(progress, Instant::now(), w).into_iter().map(|l| (l, None)));
        if !progress.failed() {
            draw_rows(buf, col, &rows);
            return;
        }
        rows.push((Line::default(), None));
        let buttons = [
            Button::secondary(BACK).focused(self.setup_focus == SetupItem::Back),
            Button::primary(TRY_AGAIN).focused(self.setup_focus == SetupItem::TryAgain).enabled(self.setup.can_set_up()),
        ];
        let (lines, at) = button::row(&buttons, w, Align::Right);
        let buttons_at = rows.len() as u16;
        rows.extend(lines.into_iter().map(|l| (l, None)));
        let top = draw_rows(buf, col, &rows);
        for (&(x, width), item) in at.iter().zip([SetupItem::Back, SetupItem::TryAgain]) {
            let hit = Rect { x: col.x + x, y: top + buttons_at, width, height: 3 };
            self.setup_hits.push((hit.intersection(area), item));
        }
    }

    fn render_setup_intro(&mut self, buf: &mut Buffer, area: Rect) {
        let col = column(area, INTRO_W);
        let w = col.width as usize;
        let mut rows: Vec<(Line<'static>, Option<SetupItem>)> = Vec::new();
        let disc = button::chip(" ≡ ".into(), Style::default().fg(palette().cyan), palette().search, palette().canvas);
        rows.push((centered(disc.to_vec(), w), None));
        rows.push((Line::default(), None));
        rows.push((centered(vec![Span::styled(INTRO_TITLE, title_style())], w), None));
        rows.push((Line::default(), None));
        for line in wrap_text(INTRO_BODY, w) {
            rows.push((centered(vec![Span::styled(line, Style::default().fg(palette().muted))], w), None));
        }
        rows.push((Line::default(), None));
        let get = Button::primary(GET_STARTED).focused(self.setup_focus == SetupItem::GetStarted);
        let bw = get.width() as u16;
        let at = rows.len();
        for spans in get.spans() {
            rows.push((centered(vec![spans], w), None));
        }
        let top = draw_rows(buf, col, &rows);
        let x = col.x + (col.width.saturating_sub(bw)) / 2;
        self.setup_hits.push((
            Rect { x, y: top + at as u16, width: bw, height: 3 }.intersection(area),
            SetupItem::GetStarted,
        ));
    }

    fn render_setup_choose(&mut self, buf: &mut Buffer, area: Rect) {
        let col = column(area, COLUMN_W);
        let w = col.width as usize;
        let p = palette();
        let mut rows: Vec<(Line<'static>, Option<SetupItem>)> = Vec::new();
        rows.push((Line::from(Span::styled(CHOOSE_TITLE, title_style())), None));
        rows.push((Line::default(), None));
        for line in wrap_text(CHOOSE_BODY, w) {
            rows.push((Line::from(Span::styled(line, Style::default().fg(p.muted))), None));
        }
        for source in SOURCES {
            rows.push((Line::default(), None));
            let picked = self.setup.source() == source;
            let focused = self.setup_focus == SetupItem::Choice(source);
            let radio = if picked { "(●) " } else { "( ) " };
            let mut title = Style::default().fg(p.white).add_modifier(Modifier::BOLD);
            if focused {
                title = title.bg(p.selection);
            }
            rows.push((
                Line::from(vec![
                    Span::styled(radio, Style::default().fg(if picked { p.cyan } else { p.muted })),
                    Span::styled(model::option_title(source), title),
                ]),
                Some(SetupItem::Choice(source)),
            ));
            for line in wrap_text(model::option_body(source), w.saturating_sub(4)) {
                rows.push((
                    Line::from(vec![Span::raw("    "), Span::styled(line, Style::default().fg(p.muted))]),
                    Some(SetupItem::Choice(source)),
                ));
            }
            let Some(label) = model::field_label(source) else {
                continue;
            };
            let field_focused = self.setup_focus == SetupItem::Field(source);
            let error = self.setup.field_error(source);
            let fw = w.saturating_sub(4);
            rows.push((
                indent(textbox::label(label, field_focused, false, fw)),
                Some(SetupItem::Field(source)),
            ));
            let text = self.setup.text(source).to_string();
            let boxed = Textbox::new(&text)
                .caret_at_end()
                .placeholder(model::placeholder(source))
                .focused(field_focused)
                .invalid(error.is_some());
            for line in boxed.lines(fw) {
                rows.push((indent(line), Some(SetupItem::Field(source))));
            }
            if let Some(e) = error {
                for line in wrap_text(&e, fw) {
                    rows.push((indent(Line::from(Span::styled(line, Style::default().fg(p.red)))), None));
                }
            }
        }
        rows.push((Line::default(), None));
        rows.push((Line::from(Span::styled("─".repeat(w), Style::default().fg(p.table_rule))), None));
        rows.push((Line::default(), None));
        let label = if self.setup.loaded() { SET_UP } else { LOADING };
        let set_up = Button::primary(label)
            .focused(self.setup_focus == SetupItem::SetUp)
            .enabled(self.setup.can_set_up());
        let (lines, at) = button::row(&[set_up], w, Align::Right);
        let buttons_at = rows.len();
        for line in lines {
            rows.push((line, None));
        }
        if let Some(e) = self.setup.error() {
            for line in wrap_text(e, w) {
                let pad = w.saturating_sub(display_width(&line));
                rows.push((
                    Line::from(vec![Span::raw(" ".repeat(pad)), Span::styled(line, Style::default().fg(p.red))]),
                    None,
                ));
            }
        }
        let top = draw_rows(buf, col, &rows);
        for (i, (_, hit)) in rows.iter().enumerate() {
            if let Some(item) = hit {
                let y = top + i as u16;
                if y < col.bottom() {
                    self.setup_hits.push((Rect { y, height: 1, ..col }, *item));
                }
            }
        }
        if let Some(&(x, bw)) = at.first() {
            self.setup_hits.push((
                Rect { x: col.x + x, y: top + buttons_at as u16, width: bw, height: 3 }.intersection(area),
                SetupItem::SetUp,
            ));
        }
    }
}

// ---------------------------------------------------------------------------
// Row helpers

fn title_style() -> Style {
    Style::default().fg(palette().white).add_modifier(Modifier::BOLD)
}

/// The column the step's rows sit in, `want` wide at most, two columns off
/// each side.
fn column(area: Rect, want: usize) -> Rect {
    let w = (area.width as usize).saturating_sub(4).min(want) as u16;
    Rect { x: area.x + (area.width - w) / 2, width: w, ..area }
}

/// Draw `rows` in `col`, centered top to bottom (from the top when they
/// don't fit). Returns the first row's y.
fn draw_rows(buf: &mut Buffer, col: Rect, rows: &[(Line<'static>, Option<SetupItem>)]) -> u16 {
    let top = col.y + (col.height.saturating_sub(rows.len() as u16)) / 2;
    for (i, (line, _)) in rows.iter().enumerate() {
        let y = top + i as u16;
        if y >= col.bottom() {
            break;
        }
        buf.set_line(col.x, y, line, col.width);
    }
    top
}

/// `line` four columns in, under its choice's title.
fn indent(line: Line<'static>) -> Line<'static> {
    let mut spans = vec![Span::raw("    ")];
    spans.extend(line.spans);
    Line::from(spans)
}

/// `spans` centered in `w` columns.
fn centered(spans: Vec<Span<'static>>, w: usize) -> Line<'static> {
    let used: usize = spans.iter().map(|s| display_width(&s.content)).sum();
    let mut out = vec![Span::raw(" ".repeat(w.saturating_sub(used) / 2))];
    out.extend(spans);
    Line::from(out)
}

/// `text` word-wrapped to `w` columns.
fn wrap_text(text: &str, w: usize) -> Vec<String> {
    let w = w.max(1);
    let mut out = Vec::new();
    let mut line = String::new();
    for word in text.split_whitespace() {
        let need = if line.is_empty() { 0 } else { 1 } + display_width(word);
        if !line.is_empty() && display_width(&line) + need > w {
            out.push(std::mem::take(&mut line));
        }
        if !line.is_empty() {
            line.push(' ');
        }
        line.push_str(word);
    }
    if !line.is_empty() {
        out.push(line);
    }
    out
}
