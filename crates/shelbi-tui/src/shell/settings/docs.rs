//! Settings ▸ Documentation (`docs-settings`): where the project's docs live and
//! where its sync stands, over the shared
//! [`DocsForm`](shelbi_app::settings::docs::DocsForm) the desktop app's Documentation
//! page draws too.
//!
//! ```text
//!  Documentation
//!  Plans, designs and decisions everyone on the project shares.
//!
//!  Source
//!  (•) Orphan branch
//!  ( ) Repo folder
//!  ( ) Shelbi's folder
//!  Branch
//!  ┌──────────────────────────────┐
//!  │ docs/planning                │
//!  └──────────────────────────────┘
//!  [x] Auto-sync
//!  Status  ● Synced · 2m ago   [ Sync now ]
//! ```
//!
//! ↑/↓ move between the rows. Enter or ←/→ on a source picks it; Enter on
//! the Branch / Folder field types in it (Enter saves it, Esc puts it
//! back); Enter or Space toggles Auto-sync; Enter on the button runs Sync
//! now (or Set up docs); `r` reads the page again. While the docs are being
//! set up the steps show in place of the status, as in the Documentation, and
//! a failed setup has Back and Try Again. The page's reads, saves,
//! Sync now and Set up run off the UI thread
//! ([`DocsPage::take_docs_work`]).
//!
//! Docs in Shelbi's folder have no history or sync: once they're set up the
//! page says where the folder is, in place of the field, Auto-sync and the
//! status.

use std::time::Instant;

use chrono::Utc;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use shelbi_app::docs_setup::{BACK, TRY_AGAIN};
use shelbi_app::settings::general::LineInput;
use shelbi_app::settings::orchestrator::SaveStatus;
use shelbi_app::settings::docs::{self as wk, Tone, DocsDone, DocsForm, DocsWork};
use shelbi_app::settings::SettingsPage;
use shelbi_core::DocsSource;

use super::workflows::Nav;
use super::super::docs::{progress_lines, SetupFrame};
use super::{field_rows, wrapped, Hit, Row};
use crate::panel;
use crate::textbox::Textbox;
use crate::theme::palette;

/// A row the page's keys stop on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Item {
    Source(DocsSource),
    Location,
    AutoSync,
    /// A failed setup's Back.
    SetupBack,
    /// Sync now, Set up docs, or a failed setup's Try Again.
    Button,
}

/// The Documentation page: the shared form, the project it's for, the row the keys
/// are on and the field being typed.
#[derive(Debug, Default)]
pub(crate) struct DocsPage {
    project: Option<String>,
    form: DocsForm,
    cursor: usize,
    typing: Option<LineInput>,
    frame: SetupFrame,
}

impl DocsPage {
    pub(crate) fn cursor(&self) -> usize {
        self.cursor
    }

    #[cfg(test)]
    pub(crate) fn form(&self) -> &DocsForm {
        &self.form
    }

    /// The rows the keys stop on, top to bottom.
    pub(crate) fn items(&self) -> Vec<Item> {
        if self.form.config().is_none() {
            return Vec::new();
        }
        let mut items: Vec<Item> = wk::SOURCES.into_iter().map(Item::Source).collect();
        if self.form.in_git() {
            items.extend([Item::Location, Item::AutoSync]);
        }
        if self.form.progress().failed() {
            items.push(Item::SetupBack);
        }
        if self.shows_status() {
            items.push(Item::Button);
        }
        items
    }

    /// Whether the status and its button show ([`DocsForm::shows_status`]).
    /// The status is also where a hub out of reach is said.
    fn shows_status(&self) -> bool {
        self.form.shows_status() || matches!(self.form.hub(), Some(Err(_)))
    }

    fn clamp_cursor(&mut self) {
        let n = self.items().len();
        self.cursor = self.cursor.min(n.saturating_sub(1));
    }

    // --- the work ----------------------------------------------------------------

    /// A visit to the page for `project` (`None`: no project open): its
    /// config and the hub's status are read again.
    pub(crate) fn visit(&mut self, project: Option<&str>) {
        if self.project.as_deref() != project {
            self.project_changed();
            self.project = project.map(str::to_string);
        }
        if self.project.is_some() {
            self.form.visit();
        }
    }

    /// Read the hub's status again (`r`, a hub event).
    pub(crate) fn refresh(&mut self) {
        if self.project.is_some() {
            self.form.visit();
        }
    }

    /// Whether the page has work for the shell.
    pub(crate) fn work_due(&self) -> bool {
        self.project.is_some() && self.form.work_due()
    }

    /// The page's work to run now: its project, the form's generation (to
    /// hand back with each result) and the work, in order.
    pub(crate) fn take_docs_work(&mut self) -> Option<(String, u64, Vec<DocsWork>)> {
        let project = self.project.clone()?;
        if !self.form.work_due() {
            return None;
        }
        Some((project, self.form.generation(), self.form.take_work()))
    }

    /// A piece of work landed for `project`. Returns whether it was taken.
    pub(crate) fn docs_done(&mut self, project: &str, generation: u64, done: DocsDone) -> bool {
        if self.project.as_deref() != Some(project) {
            return false;
        }
        // Back comes and goes above the button: the cursor stays on its row.
        let on = self.items().get(self.cursor).copied();
        let taken = self.form.done(generation, done);
        self.follow(on);
        taken
    }

    /// Put the cursor on `item`, or the button when it's gone.
    fn follow(&mut self, item: Option<Item>) {
        let items = self.items();
        let at = |item: Item| items.iter().position(|i| *i == item);
        if let Some(i) = item.and_then(|i| at(i).or_else(|| at(Item::Button))) {
            self.cursor = i;
        }
        self.clamp_cursor();
    }

    /// While the docs are being set up: ask the hub where it is, when due.
    /// Whether the spinner moved on, and whether there's work to run.
    pub(crate) fn tick(&mut self, now: Instant) -> (bool, bool) {
        let work = self.project.is_some() && self.form.tick(now);
        (self.frame.advance(self.form.progress(), now), work)
    }

    /// Another project is shown: everything goes.
    pub(crate) fn project_changed(&mut self) {
        self.project = None;
        self.form.reset();
        self.cursor = 0;
        self.typing = None;
    }

    // --- typing ------------------------------------------------------------------

    /// Whether the field is being typed (it holds every key).
    pub(crate) fn typing(&self) -> bool {
        self.typing.is_some()
    }

    /// Drop what's typed (Esc, and leaving the page).
    pub(crate) fn cancel_typing(&mut self) {
        self.typing = None;
        self.form.revert_text();
    }

    /// Paste into the field being typed.
    pub(crate) fn paste(&mut self, text: &str) -> bool {
        match self.typing.as_mut() {
            Some(input) => {
                input.paste(text.trim());
                true
            }
            None => false,
        }
    }

    /// Enter in the field (or a click elsewhere): the text is checked and
    /// saved.
    pub(crate) fn commit_typing(&mut self) {
        let Some(input) = self.typing.take() else { return };
        self.form.set_text(&input.text());
        self.form.commit_text();
    }

    fn typing_key(&mut self, k: KeyEvent) {
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        let Some(input) = self.typing.as_mut() else { return };
        match k.code {
            KeyCode::Enter => self.commit_typing(),
            KeyCode::Esc => self.cancel_typing(),
            KeyCode::Backspace => input.backspace(),
            KeyCode::Delete => input.delete(),
            KeyCode::Left => input.left(),
            KeyCode::Right => input.right(),
            KeyCode::Home => input.home(),
            KeyCode::End => input.end(),
            KeyCode::Char('u') if ctrl => input.clear(),
            KeyCode::Char(c) if !ctrl && !k.modifiers.contains(KeyModifiers::ALT) => input.insert(c),
            _ => {}
        }
    }

    // --- keys --------------------------------------------------------------------

    /// Move the selection a row down or up.
    pub(crate) fn step(&mut self, down: bool) {
        let n = self.items().len();
        self.cursor = if down { (self.cursor + 1).min(n.saturating_sub(1)) } else { self.cursor.saturating_sub(1) };
    }

    /// A key on the page: whether it took it (`false` leaves it to Settings:
    /// Esc, Tab, a digit, the scroll keys, `r`).
    pub(crate) fn key(&mut self, k: KeyEvent, nav: Nav) -> bool {
        if self.typing() {
            self.typing_key(k);
            return true;
        }
        if nav.up || nav.down {
            self.step(nav.down);
            return true;
        }
        if nav.activate {
            self.activate(self.cursor);
            return true;
        }
        let item = self.items().get(self.cursor).copied();
        match (k.code, item) {
            (KeyCode::Left | KeyCode::Right, Some(Item::Source(_))) => {
                self.form.step_source(if k.code == KeyCode::Right { 1 } else { -1 });
                // The cursor follows the source it picked.
                let now = Item::Source(self.form.source());
                if let Some(at) = self.items().iter().position(|i| *i == now) {
                    self.cursor = at;
                }
                true
            }
            (KeyCode::Char(' '), Some(Item::AutoSync)) if k.modifiers.is_empty() => {
                self.form.toggle_auto();
                true
            }
            _ => false,
        }
    }

    /// Run row `i` (Enter, a click).
    pub(crate) fn activate(&mut self, i: usize) {
        let Some(item) = self.items().get(i).copied() else { return };
        self.cursor = i;
        match item {
            Item::Source(source) => self.form.choose_source(source),
            Item::Location => {
                if self.form.editable() {
                    self.typing = Some(LineInput::new(&self.form.text()));
                }
            }
            Item::AutoSync => self.form.toggle_auto(),
            Item::SetupBack => self.form.dismiss_setup(),
            Item::Button => self.form.press(),
        }
        self.follow(Some(item));
    }

    // --- drawing -----------------------------------------------------------------

    /// The page's rows at `width`. Each focusable row is tagged with its
    /// item's index.
    pub(crate) fn rows(&self, width: usize, focused: bool, has_project: bool) -> Vec<Row> {
        let muted = Style::default().fg(palette().muted);
        let bold = Style::default().fg(palette().white).add_modifier(Modifier::BOLD);
        let mut rows = vec![Row::text(Line::from(Span::styled(SettingsPage::Docs.label(), bold)))];
        if !has_project {
            wrapped(&mut rows, "Open a project to set up its docs.", width, muted);
            return rows;
        }
        wrapped(&mut rows, wk::HELP, width, muted);
        rows.push(Row::blank());
        let f = &self.form;
        let red = Style::default().fg(palette().red);
        if let Some(e) = f.unreadable() {
            wrapped(&mut rows, &format!("The project's settings don't read: {e}"), width, red);
            wrapped(&mut rows, "Press r to read them again.", width, muted);
            return rows;
        }
        if f.config().is_none() {
            rows.push(Row::text(Line::from(Span::styled(
                "Loading…",
                muted.add_modifier(Modifier::ITALIC),
            ))));
            return rows;
        }
        if let Some(e) = f.block_unreadable() {
            wrapped(&mut rows, &format!("The project's docs: block doesn't read ({e}). A change here replaces it."), width, red);
            rows.push(Row::blank());
        }
        let items = self.items();
        let at = |item: Item| items.iter().position(|i| *i == item);
        let on = |item: Item| focused && at(item) == Some(self.cursor);
        let editable = f.editable();

        // Source.
        rows.push(Row::text(Line::from(Span::styled(wk::SOURCE_LABEL, bold))));
        for source in wk::SOURCES {
            let item = Item::Source(source);
            let picked = f.source() == source;
            rows.push(Row {
                action: at(item),
                focus: on(item),
                ..Row::text(Line::from(vec![
                    Span::styled(
                        if picked { "(•) " } else { "( ) " },
                        Style::default().fg(if picked { palette().cyan } else { palette().gray }),
                    ),
                    Span::styled(wk::source_label(source), label_style(on(item), editable)),
                ]))
            });
            wrapped(&mut rows, &format!("    {}", wk::source_help(source)), width, muted);
        }
        rows.push(Row::blank());

        if f.in_git() {
            self.git_rows(&mut rows, focused, width);
        } else if let Some(folder) = f.state_folder() {
            rows.push(Row::text(Line::from(Span::styled(wk::STATE_FOLDER_LABEL, bold))));
            wrapped(&mut rows, &folder, width, muted);
            rows.push(Row::blank());
        }

        // The setup's steps, while there is one.
        if f.progress().shows() {
            let progress = f.progress();
            rows.push(Row::text(Line::from(Span::styled(progress.title(), bold))));
            rows.extend(progress_lines(progress, Instant::now(), width).into_iter().map(Row::text));
            if progress.failed() {
                let (_, enabled) = f.button();
                let mut x = 0;
                let (mut spans, mut targets) = (Vec::new(), Vec::new());
                for (item, label, enabled) in [(Item::SetupBack, BACK, true), (Item::Button, TRY_AGAIN, enabled)] {
                    let text = format!("[ {label} ]");
                    let w = panel::display_width(&text) as u16;
                    let mut style = Style::default().fg(if enabled { palette().cyan } else { palette().muted });
                    if on(item) {
                        style = style.add_modifier(Modifier::BOLD | Modifier::REVERSED);
                    }
                    targets.extend(at(item).map(|i| (x, w, Hit::Action(i))));
                    spans.extend([Span::styled(text, style), Span::raw("  ")]);
                    x += w + 2;
                }
                rows.push(Row::blank());
                rows.push(Row {
                    targets,
                    focus: on(Item::SetupBack) || on(Item::Button),
                    ..Row::text(Line::from(spans))
                });
            }
            return rows;
        }

        if self.shows_status() {
            self.status_rows(&mut rows, focused, width);
        }
        if let Some(msg) = f.status_message() {
            let style = match f.status() {
                SaveStatus::Failed(_) => red,
                _ => Style::default().fg(palette().green),
            };
            rows.push(Row::blank());
            wrapped(&mut rows, &msg, width, style);
        }
        rows
    }

    /// The branch or folder field and Auto-sync, for docs in git.
    fn git_rows(&self, rows: &mut Vec<Row>, focused: bool, width: usize) {
        let f = &self.form;
        let muted = Style::default().fg(palette().muted);
        let red = Style::default().fg(palette().red);
        let items = self.items();
        let at = |item: Item| items.iter().position(|i| *i == item);
        let on = |item: Item| focused && at(item) == Some(self.cursor);
        let editable = f.editable();
        // The branch or the folder.
        let source = f.source();
        let label = wk::location_label(source).unwrap_or_default();
        let shown = self.typing.as_ref().map(LineInput::text).unwrap_or_else(|| f.text());
        let mut field = Textbox::new(&shown).placeholder(wk::placeholder(source)).focused(on(Item::Location));
        if let Some(input) = &self.typing {
            field = field.caret(Some(input.caret()));
        }
        field_rows(
            rows,
            label,
            field,
            on(Item::Location),
            !editable,
            at(Item::Location),
            width,
        );
        match f.error() {
            Some(e) => wrapped(rows, &format!("✗ {e}"), width, red),
            None => wrapped(rows, wk::location_help(source), width, muted),
        }
        if self.typing.is_some() {
            wrapped(rows, "Enter saves it; Esc puts it back.", width, muted);
        }
        rows.push(Row::blank());

        // Auto-sync.
        rows.push(Row {
            action: at(Item::AutoSync),
            focus: on(Item::AutoSync),
            ..Row::text(Line::from(vec![
                Span::styled(if f.auto() { "[x] " } else { "[ ] " }, Style::default().fg(palette().cyan)),
                Span::styled(wk::AUTO_SYNC_LABEL, label_style(on(Item::AutoSync), editable)),
            ]))
        });
        wrapped(rows, &format!("    {}", wk::AUTO_SYNC_HELP), width, muted);
        rows.push(Row::blank());
    }

    /// The status with its button (Sync now, or Set up docs), and where the
    /// docs are.
    fn status_rows(&self, rows: &mut Vec<Row>, focused: bool, width: usize) {
        let f = &self.form;
        let muted = Style::default().fg(palette().muted);
        let red = Style::default().fg(palette().red);
        let bold = Style::default().fg(palette().white).add_modifier(Modifier::BOLD);
        let button_at = self.items().iter().position(|i| *i == Item::Button);
        let on_button = focused && button_at == Some(self.cursor);
        let line = f.status_line(Utc::now());
        let tone = match line.tone {
            Tone::Good => palette().green,
            Tone::Busy => palette().yellow,
            Tone::Muted => palette().muted,
            Tone::Bad => palette().red,
        };
        let (button, enabled) = f.button();
        let lead = format!("{}  ", wk::STATUS_LABEL);
        let status = format!("● {}   ", line.text);
        let text = format!("[ {} ]", button.label());
        let x = (panel::display_width(&lead) + panel::display_width(&status)) as u16;
        let w = panel::display_width(&text) as u16;
        let mut style = Style::default().fg(if enabled { palette().cyan } else { palette().muted });
        if on_button {
            style = style.add_modifier(Modifier::BOLD | Modifier::REVERSED);
        }
        let targets = button_at.map(|i| vec![(x, w, Hit::Action(i))]).unwrap_or_default();
        rows.push(Row {
            targets,
            focus: on_button,
            ..Row::text(Line::from(vec![
                Span::styled(lead, bold),
                Span::styled(status, Style::default().fg(tone)),
                Span::styled(text, style),
            ]))
        });
        if let Some((location, root)) = f.root_line() {
            wrapped(rows, &format!("{location}, at {root}"), width, muted);
        }
        if let Some(pr) = f.pull_request() {
            wrapped(rows, &format!("{}: {pr}", wk::pull_request_label(pr)), width, muted);
        }
        if let Some(e) = f.sync_error() {
            wrapped(rows, &format!("✗ {e}"), width, red);
        }
    }
}

/// A row's label, underlined while the keys are on it.
fn label_style(on: bool, enabled: bool) -> Style {
    let style = Style::default().fg(if enabled { palette().white } else { palette().muted });
    if on {
        style.add_modifier(Modifier::BOLD | Modifier::UNDERLINED)
    } else {
        style
    }
}

#[cfg(test)]
mod tests {
    use shelbi_app::docs::{DocsReply, DocsSetup, DocsSetupLine, DocsStatus, FailureKind};
    use shelbi_app::docs_setup::{FAILED_TITLE, POLL, TITLE};
    use shelbi_app::settings::machine_check::StageState;

    use super::*;

    fn text(page: &DocsPage) -> String {
        page.rows(80, true, true).iter().map(|r| format!("{}\n", r.line)).collect()
    }

    /// Hand the page's work to `answer`, until there's none.
    fn run(page: &mut DocsPage, mut answer: impl FnMut(&DocsWork) -> Option<DocsDone>) {
        while let Some((project, generation, work)) = page.take_docs_work() {
            for w in &work {
                if let Some(done) = answer(w) {
                    assert!(page.docs_done(&project, generation, done));
                }
            }
        }
    }

    #[test]
    fn a_setup_shows_its_steps_then_why_it_failed_with_back_and_try_again() {
        let lock = crate::test_support::ENV_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _home = shelbi_app::settings::agents::fixture::Home::new("tui-settings-docs", "proj", lock);
        let store = shelbi_app::settings::store::Disk::store("proj");
        let mut page = DocsPage::default();
        page.visit(Some("proj"));
        run(&mut page, |w| match w {
            DocsWork::Load => Some(DocsDone::Loaded(store.workflows())),
            _ => Some(DocsDone::Status(DocsReply::Status(DocsStatus::not_set_up()))),
        });
        page.cursor = page.items().iter().position(|i| *i == Item::Button).unwrap();
        page.activate(page.cursor);
        assert!(text(&page).contains(TITLE), "{}", text(&page));

        let line = |text: &str, state| DocsSetupLine { text: text.into(), state, detail: None, limit_secs: 120 };
        let running = DocsStatus::in_setup().with_setup(Some(DocsSetup {
            steps: vec![line("Checking GitHub for docs/planning…", StageState::Running)],
            running_ms: 15_000,
        }));
        // The hub holds the setup's own answer back while it works.
        run(&mut page, |w| match w {
            DocsWork::Save(config) => Some(DocsDone::Saved(Ok(config.as_ref().clone()))),
            DocsWork::SetUp => None,
            _ => Some(DocsDone::Status(DocsReply::Status(running.clone()))),
        });
        assert!(page.tick(Instant::now() + POLL).1, "the hub is asked where it is");
        run(&mut page, |_| Some(DocsDone::Status(DocsReply::Status(running.clone()))));
        let shown = text(&page);
        assert!(shown.contains("Checking GitHub for docs/planning…"), "{shown}");
        assert!(shown.contains("It stops by itself after 2 minutes."), "{shown}");
        assert!(!page.items().contains(&Item::SetupBack));

        let generation = page.form().generation();
        let failed = DocsReply::failed(FailureKind::Failed, "git fetch took longer than 120s");
        assert!(page.docs_done("proj", generation, DocsDone::SetUp(failed)));
        let shown = text(&page);
        assert!(shown.contains(FAILED_TITLE) && shown.contains("it fetch took longer than 120s"), "{shown}");
        assert!(shown.contains("[ Back ]  [ Try Again ]"), "{shown}");
        assert_eq!(page.items()[page.cursor], Item::Button, "Try Again is under the keys");
        page.step(false);
        page.activate(page.cursor);
        assert!(!text(&page).contains(FAILED_TITLE), "Back puts it away");
        assert_eq!(page.items()[page.cursor], Item::Button);
    }
}
