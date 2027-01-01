//! Settings ▸ Issues (`settings-issues-page`): where the project's issues
//! live, over the shared
//! [`TrackerForm`](shelbi_app::settings::tracker::TrackerForm) the desktop
//! app's Issues page draws too.
//!
//! ```text
//!  Issues
//!  Where this project's issues live.
//!
//!  (•) Local board
//!  ( ) GitHub Issues
//!  ( ) Linear
//!  …the chosen board's fields (the GitHub repo, or `crate::linear_rows`)…
//!  Which issues belong on this board?        (a board being connected)
//!  (•) Everything in acme/app
//!  ( ) Assigned to me
//!  ( ) Labelled…
//!  [ ] Require review before work starts
//!  [ ] Only issues assigned to me
//!  [ Cancel ]  [ Connect ]
//! ```
//!
//! ↑/↓ move between the rows. Enter or ←/→ on a board picks it; Enter on
//! the repo or the API key field types in it (a pasted key shows as dots,
//! Enter verifies and stores it); the Linear team steps with ←/→ (Enter
//! steps too), `r` reads a list that failed again; nothing is written until
//! Connect (or Save). The project's config is read on every visit, and its
//! Linear reads and the connection run off the UI thread
//! ([`IssuesPage::take_tracker_work`]).
//!
//! A board being connected starts with one board rule, picked under its
//! fields ([`shelbi_app::tracker_connect::starter`]).
//!
//! The connected GitHub or Linear board shows its **Board rules** between
//! the connection and the agent rules ([`board_rules`]): which open issues
//! are on the board. Unlike the rest of the page they save as they change.
//! Linear's Project, Label and Assignee pickers aren't offered here: the
//! rules choose the team's issues (`Plans/tracker-matching-rules.md` U8).

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use shelbi_app::github_setup::{GithubAnswer, GithubRequest};
use shelbi_app::linear_setup::{LinearAnswer, LinearRequest};
use shelbi_app::new_project::{self as np, Tracker};
use shelbi_app::settings::general::LineInput;
use shelbi_app::settings::tracker::{self as tr, TrackerForm};
use shelbi_app::settings::{Job, SettingsPage, Ticket};
use shelbi_app::tracker_connect::starter::{self, StarterKind};
use shelbi_app::tracker_connect::{rules_copy, ConnectError, ConnectTracker, Connected};
use shelbi_app::settings::board_rules::{RulesReply, RulesRequest};
use shelbi_state::workflow_config::WorkflowConfig;

pub(crate) mod board_rules;
use board_rules::{After, BoardUi, RulesFrom};

use super::workflows::Nav;
use super::{field_rows, wrapped, Hit, Row};
use crate::linear_rows::{self, Part};
use crate::panel;
use crate::textbox::Textbox;
use crate::theme::palette;

/// A row the page's keys stop on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Item {
    Choice(Tracker),
    Repo,
    Key,
    ChangeKey,
    Team,
    /// The board rule a new connection starts with, and its label.
    Starter(StarterKind),
    StarterLabel,
    /// A board rule's row (the connected GitHub or Linear board's).
    Rule(usize),
    /// Delete's confirm, under the rule it asks about.
    ConfirmDelete,
    CancelDelete,
    AddRule,
    AddExclude,
    /// The agent rules' toggles (an external tracker only).
    RequireReview,
    AssignedOnly,
    Cancel,
    Force,
    Primary,
}

/// Work the page needs run off the UI thread.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum TrackerWork {
    Linear(LinearRequest),
    Connect(ConnectTracker),
    /// A GitHub read (whose account `gh` is, for the assigned-only rule's
    /// title).
    Github(GithubRequest),
    /// A board rules save, count, preview or the pickers' values.
    Rules(RulesFrom, RulesRequest),
}

/// Its outcome, handed back by [`IssuesPage::tracker_done`].
#[derive(Debug, Clone)]
pub(crate) enum TrackerDone {
    Linear(LinearAnswer),
    Connected(Result<Connected, ConnectError>),
    Github(GithubAnswer),
    Rules(RulesFrom, Box<RulesReply>),
}

impl TrackerWork {
    /// Run it with `service` (blocking).
    pub(crate) fn run(self, service: &tr::TrackerService) -> TrackerDone {
        match self {
            TrackerWork::Linear(req) => TrackerDone::Linear((service.linear)(req)),
            TrackerWork::Connect(req) => TrackerDone::Connected((service.connect)(req)),
            TrackerWork::Github(req) => TrackerDone::Github((service.github)(req)),
            TrackerWork::Rules(from, req) => TrackerDone::Rules(from, Box::new((service.rules)(req))),
        }
    }
}

/// The Issues page: the shared form, the project read that seeds it, the
/// row the keys are on and the field being typed.
#[derive(Debug, Default)]
pub(crate) struct IssuesPage {
    load: Job<()>,
    /// Why the project's config didn't read, if it didn't.
    unreadable: Option<String>,
    cursor: usize,
    tracker: TrackerForm,
    /// The field being typed (the repo, the API key).
    typing: Option<(Item, LineInput)>,
    /// Work for the shell to run.
    work: Vec<TrackerWork>,
    /// The Board rules: the list, Delete's confirm, the rule editor.
    board: BoardUi,
}

impl IssuesPage {
    /// The stop the keys are on: the rule editor's while it's open.
    pub(crate) fn cursor(&self) -> usize {
        match self.board.editor() {
            Some(ed) => ed.cursor(),
            None => self.cursor,
        }
    }

    #[cfg(test)]
    pub(crate) fn board(&self) -> &BoardUi {
        &self.board
    }

    /// Whether the Board rules show: the project's GitHub or Linear board,
    /// while the form shows that board.
    pub(crate) fn board_shown(&self) -> bool {
        let t = &self.tracker;
        t.loaded() && self.board.list().shown() && t.current_tracker() == Some(t.tracker())
    }

    #[cfg(test)]
    pub(crate) fn tracker(&self) -> &TrackerForm {
        &self.tracker
    }

    /// The rows the keys stop on, top to bottom.
    pub(crate) fn items(&self) -> Vec<Item> {
        let t = &self.tracker;
        if !t.loaded() {
            return Vec::new();
        }
        let mut items: Vec<Item> = tr::CHOICES.into_iter().map(Item::Choice).collect();
        match t.tracker() {
            Tracker::Github => items.push(Item::Repo),
            Tracker::Linear => {
                let linear = t.linear();
                if linear.needs_key() {
                    items.push(Item::Key);
                } else if matches!(linear.key_state(), shelbi_app::linear_setup::KeyState::Valid { .. }) {
                    items.push(Item::ChangeKey);
                }
                items.push(Item::Team);
            }
            Tracker::FileSystem => {}
        }
        if t.shows_starter() {
            items.extend(StarterKind::ALL.map(Item::Starter));
            if t.starter().kind() == StarterKind::Labelled {
                items.push(Item::StarterLabel);
            }
        }
        if self.board_shown() {
            for i in 0..self.board.list().rules().len() {
                items.push(Item::Rule(i));
                if self.board.confirming() == Some(i) {
                    items.extend([Item::ConfirmDelete, Item::CancelDelete]);
                }
            }
            items.extend([Item::AddRule, Item::AddExclude]);
        }
        if t.shows_rules() {
            items.extend([Item::RequireReview, Item::AssignedOnly]);
        }
        items.push(Item::Cancel);
        if t.offers_force() {
            items.push(Item::Force);
        }
        items.push(Item::Primary);
        items
    }

    // --- the work ----------------------------------------------------------------

    /// Queue the reads the form has due: Linear's, and GitHub's login.
    fn queue_reads(&mut self) {
        while let Some(req) = self.tracker.linear_due() {
            self.work.push(TrackerWork::Linear(req));
        }
        if let Some(req) = self.tracker.github_due() {
            self.work.push(TrackerWork::Github(req));
        }
    }

    /// Whether the page has work for the shell.
    pub(crate) fn work_due(&self) -> bool {
        !self.work.is_empty() || self.board.work_due()
    }

    /// The page's work to run now, for the project shown.
    pub(crate) fn take_tracker_work(&mut self) -> Option<(String, Vec<TrackerWork>)> {
        let project = self.load.project()?.to_string();
        let rules = self.board.take_work().into_iter().map(|(from, req)| TrackerWork::Rules(from, req));
        self.work.extend(rules);
        if self.work.is_empty() {
            return None;
        }
        Some((project, std::mem::take(&mut self.work)))
    }

    /// Edit as YAML was asked for (once).
    pub(crate) fn take_open_yaml(&mut self) -> bool {
        self.board.take_open_yaml()
    }

    pub(crate) fn take_grant_projects(&mut self) -> bool {
        self.board.take_grant_projects()
    }

    /// A piece of work landed for `project`. Returns whether a connection
    /// was written (the page reads the project again).
    pub(crate) fn tracker_done(&mut self, project: &str, done: TrackerDone) -> bool {
        if self.load.project() != Some(project) {
            return false;
        }
        let wrote = match done {
            TrackerDone::Linear(answer) => {
                self.tracker.linear_answer(answer);
                false
            }
            TrackerDone::Connected(result) => {
                let ok = result.is_ok();
                self.tracker.connected(result);
                ok
            }
            TrackerDone::Github(answer) => {
                self.tracker.github_answer(answer);
                false
            }
            TrackerDone::Rules(from, reply) => self.board.done(from, *reply),
        };
        self.queue_reads();
        self.clamp_cursor();
        wrote
    }

    fn clamp_cursor(&mut self) {
        let n = self.items().len();
        self.cursor = self.cursor.min(n.saturating_sub(1));
    }

    // --- loading -----------------------------------------------------------------

    /// Start a read for `project` (every visit, to show a hand edit or a
    /// connection made elsewhere): a ticket the shell's reader carries, or
    /// `None` with no project open.
    pub(crate) fn begin_load(&mut self, project: Option<&str>) -> Option<Ticket> {
        let Some(project) = project else {
            self.project_changed();
            return None;
        };
        if self.load.project() != Some(project) {
            self.project_changed();
        }
        Some(self.load.begin(Some(project)))
    }

    /// The read landed. Returns whether it was taken (a stale one is
    /// dropped).
    pub(crate) fn loaded(&mut self, ticket: &Ticket, read: Result<WorkflowConfig, String>) -> bool {
        if !self.load.complete(ticket, Ok(())) {
            return false;
        }
        match read.and_then(|config| config.issue_tracker().editable().cloned()) {
            Ok(tracker) => {
                self.unreadable = None;
                self.tracker.load(&tracker);
                self.board.load(&tracker);
                self.queue_reads();
                self.clamp_cursor();
            }
            Err(e) => self.unreadable = Some(e),
        }
        true
    }

    /// Another project is shown: everything goes.
    pub(crate) fn project_changed(&mut self) {
        self.load.reset();
        self.unreadable = None;
        self.cursor = 0;
        self.tracker.reset();
        self.typing = None;
        self.work.clear();
        self.board.reset();
    }

    // --- typing ------------------------------------------------------------------

    /// Whether a field is being typed (it holds every key).
    pub(crate) fn typing(&self) -> bool {
        self.typing.is_some()
    }

    /// Whether the page holds every key: a field typed, the rule editor or
    /// Delete's confirm open (Esc closes those, not Settings).
    pub(crate) fn holds_keys(&self) -> bool {
        self.typing() || self.board.modal()
    }

    /// Drop what's typed (Esc, and leaving the page).
    pub(crate) fn cancel_typing(&mut self) {
        if let Some((Item::Key, _)) = self.typing.take() {
            self.tracker.cancel_change_key();
        }
    }

    /// Paste into the field being typed (an API key is usually pasted).
    pub(crate) fn paste(&mut self, text: &str) -> bool {
        if self.board.editor().is_some() {
            return self.board.editor_paste(text);
        }
        match self.typing.as_mut() {
            Some((_, input)) => {
                input.paste(text.trim());
                true
            }
            None => false,
        }
    }

    /// Enter in a field: the repo takes the text; the key is verified and
    /// stored.
    pub(crate) fn commit_typing(&mut self) {
        let Some((item, input)) = self.typing.take() else { return };
        match item {
            Item::Repo => self.tracker.set_repo(&input.text()),
            Item::StarterLabel => self.tracker.set_starter_label(input.text().trim()),
            Item::Key => {
                self.tracker.set_key_input(&input.text());
                self.tracker.submit_key();
            }
            _ => {}
        }
        self.queue_reads();
        self.clamp_cursor();
    }

    /// A key while a field is typed.
    fn typing_key(&mut self, k: KeyEvent) {
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        let Some((_, input)) = self.typing.as_mut() else { return };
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

    /// ←/→ on `item`.
    fn step_item(&mut self, item: Item, forward: bool) {
        match item {
            Item::Choice(_) => self.tracker.step(forward),
            Item::Team => self.tracker.step_team(forward),
            Item::Starter(_) => self.tracker.step_starter(forward),
            _ => return,
        }
        // The cursor follows the board (or the starter rule) it picked.
        let now = match item {
            Item::Choice(_) => Some(Item::Choice(self.tracker.tracker())),
            Item::Starter(_) => Some(Item::Starter(self.tracker.starter().kind())),
            _ => None,
        };
        if let Some(now) = now {
            if let Some(at) = self.items().iter().position(|i| *i == now) {
                self.cursor = at;
            }
        }
        self.queue_reads();
        self.clamp_cursor();
    }

    // --- keys --------------------------------------------------------------------

    /// Move the selection a row down or up.
    pub(crate) fn step(&mut self, down: bool) {
        let n = self.items().len();
        self.cursor = if down { (self.cursor + 1).min(n.saturating_sub(1)) } else { self.cursor.saturating_sub(1) };
    }

    /// A key on the page: whether it took it (`false` leaves it to Settings:
    /// Esc, Tab, a digit, the scroll keys).
    pub(crate) fn key(&mut self, k: KeyEvent, nav: Nav) -> bool {
        if self.board.editor().is_some() {
            self.board.editor_key(k, nav);
            return true;
        }
        if self.board.confirming().is_some() {
            self.confirm_key(k, nav);
            return true;
        }
        if self.typing() {
            self.typing_key(k);
            return true;
        }
        if self.board_shown() {
            let rule = match self.items().get(self.cursor) {
                Some(Item::Rule(i)) => Some(*i),
                _ => None,
            };
            if let Some(after) = self.board.list_key(k, rule) {
                let to = match after {
                    After::Stay => None,
                    After::Rule(i) => Some(Item::Rule(i)),
                    After::Confirm => Some(Item::ConfirmDelete),
                };
                if let Some(at) = to.and_then(|to| self.items().iter().position(|i| *i == to)) {
                    self.cursor = at;
                }
                self.clamp_cursor();
                return true;
            }
        }
        if let (KeyCode::Char('r'), Some(Item::Team)) = (k.code, self.items().get(self.cursor).copied()) {
            if k.modifiers.is_empty() {
                self.tracker.retry_linear();
                self.queue_reads();
                return true;
            }
        }
        if nav.up || nav.down {
            self.step(nav.down);
            return true;
        }
        if nav.activate {
            self.activate(self.cursor);
            return true;
        }
        let forward = match k.code {
            KeyCode::Left => false,
            KeyCode::Right => true,
            _ => return false,
        };
        if let Some(item) = self.items().get(self.cursor).copied() {
            self.step_item(item, forward);
        }
        true
    }

    /// A key while Delete's confirm is open: Enter (or `y`) on Delete rule
    /// deletes, Esc (or `n`) keeps the rule, the arrows move between the
    /// two.
    fn confirm_key(&mut self, k: KeyEvent, nav: Nav) {
        let Some(rule) = self.board.confirming() else { return };
        let on_cancel = self.items().get(self.cursor) == Some(&Item::CancelDelete);
        match k.code {
            KeyCode::Esc | KeyCode::Char('n') => self.board.cancel_delete(),
            KeyCode::Char('y') => self.board.confirm_delete(),
            KeyCode::Enter if on_cancel => self.board.cancel_delete(),
            KeyCode::Enter => self.board.confirm_delete(),
            KeyCode::Left | KeyCode::Right | KeyCode::Up | KeyCode::Down | KeyCode::Tab | KeyCode::BackTab => {
                let to = if on_cancel { Item::ConfirmDelete } else { Item::CancelDelete };
                if let Some(at) = self.items().iter().position(|i| *i == to) {
                    self.cursor = at;
                }
                return;
            }
            _ if nav.activate && on_cancel => self.board.cancel_delete(),
            _ if nav.activate => self.board.confirm_delete(),
            _ => return,
        }
        if let Some(at) = self.items().iter().position(|item| *item == Item::Rule(rule)) {
            self.cursor = at;
        }
        self.clamp_cursor();
    }

    /// Run row `i` (Enter, a click).
    pub(crate) fn activate(&mut self, i: usize) {
        if self.board.editor().is_some() {
            self.board.editor_activate(i);
            return;
        }
        let Some(item) = self.items().get(i).copied() else { return };
        if self.board.confirming().is_some() && !matches!(item, Item::ConfirmDelete | Item::CancelDelete) {
            // A click elsewhere keeps the rule.
            self.board.cancel_delete();
            let Some(at) = self.items().iter().position(|x| *x == item) else { return };
            return self.activate(at);
        }
        self.cursor = i;
        let t = &mut self.tracker;
        match item {
            Item::Choice(choice) => t.select(choice),
            Item::Repo => {
                if t.editable() {
                    self.typing = Some((item, LineInput::new(t.issues().repo())));
                }
            }
            Item::Key => {
                if t.editable() && !t.linear().logging_in() {
                    self.typing = Some((item, LineInput::new(t.linear().key_input())));
                }
            }
            Item::ChangeKey => {
                t.change_key();
                if let Some(at) = self.items().iter().position(|i| *i == Item::Key) {
                    self.cursor = at;
                    self.typing = Some((Item::Key, LineInput::new("")));
                }
            }
            Item::Team => t.step_team(true),
            Item::Starter(kind) => {
                t.select_starter(kind);
                // The label option goes straight to its label.
                if kind == StarterKind::Labelled && t.editable() && !t.starter().ready() {
                    self.typing = Some((Item::StarterLabel, LineInput::new("")));
                    if let Some(at) = self.items().iter().position(|i| *i == Item::StarterLabel) {
                        self.cursor = at;
                    }
                }
            }
            Item::StarterLabel => {
                if t.editable() {
                    self.typing = Some((item, LineInput::new(t.starter().label())));
                }
            }
            Item::Rule(r) => self.board.open(Some(r), false),
            Item::AddRule => self.board.open(None, false),
            Item::AddExclude => self.board.open(None, true),
            Item::ConfirmDelete => self.board.confirm_delete(),
            Item::CancelDelete => self.board.cancel_delete(),
            Item::RequireReview => t.toggle_require_review(),
            Item::AssignedOnly => t.toggle_assigned_only(),
            Item::Cancel => t.cancel(),
            Item::Force => {
                if let Some(req) = t.submit(true) {
                    self.work.push(TrackerWork::Connect(req));
                }
            }
            Item::Primary => {
                if let Some(req) = t.submit(false) {
                    self.work.push(TrackerWork::Connect(req));
                }
            }
        }
        self.queue_reads();
        self.clamp_cursor();
    }

    // --- drawing -----------------------------------------------------------------

    /// The page's rows at `width`: its title and help, the boards, the
    /// chosen board's fields, the agent rules, what's wrong or what was
    /// written, and the buttons. Each focusable row is tagged with its
    /// item's index.
    pub(crate) fn rows(&self, width: usize, focused: bool, has_project: bool) -> Vec<Row> {
        if let Some(editor) = self.board.editor().filter(|_| has_project) {
            return editor.rows(width);
        }
        let muted = Style::default().fg(palette().muted);
        let mut rows = vec![Row::text(Line::from(Span::styled(
            SettingsPage::Issues.label(),
            Style::default().fg(palette().white).add_modifier(Modifier::BOLD),
        )))];
        if !has_project {
            wrapped(&mut rows, "Open a project to choose where its issues live.", width, muted);
            return rows;
        }
        wrapped(&mut rows, tr::HELP, width, muted);
        rows.push(Row::blank());
        if let Some(e) = &self.unreadable {
            let red = Style::default().fg(palette().red);
            wrapped(&mut rows, &format!("The project's settings don't read: {e}"), width, red);
            wrapped(&mut rows, "Press r to read them again.", width, muted);
            return rows;
        }
        let t = &self.tracker;
        if !t.loaded() {
            rows.push(Row::text(Line::from(Span::styled(
                "Loading…",
                Style::default().fg(palette().muted).add_modifier(Modifier::ITALIC),
            ))));
            return rows;
        }
        let items = self.items();
        let at = |item: Item| items.iter().position(|i| *i == item);
        let on = |item: Item| focused && at(item) == Some(self.cursor);
        for choice in tr::CHOICES {
            let item = Item::Choice(choice);
            let picked = t.tracker() == choice;
            let mut style = Style::default().fg(if picked { palette().white } else { palette().gray });
            if on(item) {
                style = style.add_modifier(Modifier::BOLD | Modifier::UNDERLINED);
            }
            rows.push(Row {
                action: at(item),
                focus: on(item),
                ..Row::text(Line::from(vec![
                    Span::styled(
                        if picked { "(•) " } else { "( ) " },
                        Style::default().fg(if picked { palette().cyan } else { palette().gray }),
                    ),
                    Span::styled(tr::choice_title(choice), style),
                ]))
            });
        }
        rows.push(Row::blank());
        match t.tracker() {
            Tracker::FileSystem => wrapped(&mut rows, np::FILE_SYSTEM_BODY, width, muted),
            Tracker::Github => {
                let typed = match &self.typing {
                    Some((Item::Repo, input)) => Some(input),
                    _ => None,
                };
                let shown = typed.map(LineInput::text).unwrap_or_else(|| t.issues().repo().to_string());
                let mut field = Textbox::new(&shown).placeholder("owner/repo").focused(on(Item::Repo));
                if let Some(input) = typed {
                    field = field.caret(Some(input.caret()));
                }
                field_rows(&mut rows, np::GITHUB_REPO_LABEL, field, on(Item::Repo), !t.editable(), at(Item::Repo), width);
                wrapped(&mut rows, np::GITHUB_NEEDS, width, muted);
            }
            Tracker::Linear => {
                let focus = match items.get(self.cursor) {
                    Some(Item::Key) if focused => Some(Part::Key),
                    Some(Item::ChangeKey) if focused => Some(Part::ChangeKey),
                    Some(Item::Team) if focused => Some(Part::Team),
                    _ => None,
                };
                // The key field shows what's typed (as dots) while it's typed.
                let mut choice = t.linear().clone();
                if let Some((Item::Key, input)) = &self.typing {
                    choice.set_key_input(input.text());
                }
                let drawn = linear_rows::rows(&choice, focus, t.editable(), true, false, width);
                for (line, part) in drawn.lines {
                    let item = part.and_then(|p| match p {
                        Part::Key => Some(Item::Key),
                        Part::ChangeKey => Some(Item::ChangeKey),
                        Part::Team => Some(Item::Team),
                        Part::Filter(_) => None,
                    });
                    let action = item.and_then(at);
                    rows.push(Row { action, focus: item.is_some_and(on), ..Row::text(line) });
                }
                if matches!(self.typing, Some((Item::Key, _))) {
                    wrapped(&mut rows, "Enter verifies and stores the key; Esc puts it back.", width, muted);
                }
            }
        }
        if t.shows_starter() {
            rows.push(Row::blank());
            let title = Style::default().fg(palette().white).add_modifier(Modifier::BOLD);
            wrapped(&mut rows, starter::HEADING, width, title);
            for kind in StarterKind::ALL {
                let item = Item::Starter(kind);
                let picked = t.starter().kind() == kind;
                let mut style = Style::default().fg(if picked { palette().white } else { palette().gray });
                if on(item) {
                    style = style.add_modifier(Modifier::BOLD | Modifier::UNDERLINED);
                }
                let mark = Style::default().fg(if picked { palette().cyan } else { palette().gray });
                rows.push(Row {
                    action: at(item),
                    focus: on(item),
                    ..Row::text(Line::from(vec![
                        Span::styled(if picked { "(•) " } else { "( ) " }, mark),
                        Span::styled(panel::truncate_right(&t.starter_title(kind), width.saturating_sub(4)), style),
                    ]))
                });
            }
            if t.starter().kind() == StarterKind::Labelled {
                let typed = match &self.typing {
                    Some((Item::StarterLabel, input)) => Some(input),
                    _ => None,
                };
                let shown = typed.map(LineInput::text).unwrap_or_else(|| t.starter().label().to_string());
                let mut field =
                    Textbox::new(&shown).placeholder("a label's name").focused(on(Item::StarterLabel));
                if let Some(input) = typed {
                    field = field.caret(Some(input.caret()));
                }
                let (focus, action) = (on(Item::StarterLabel), at(Item::StarterLabel));
                field_rows(&mut rows, starter::LABEL_FIELD, field, focus, !t.editable(), action, width);
            }
            wrapped(&mut rows, starter::SETTINGS_NOTE, width, muted);
        }
        if self.board_shown() {
            rows.push(Row::blank());
            self.board.list_rows(&mut rows, width, &at, &on);
        }
        if t.shows_rules() {
            // The agent rules: a checkbox each, its help under it.
            rows.push(Row::blank());
            let rules = t.rules();
            let assigned = t.assigned_help();
            for (item, checked, title, help) in [
                (Item::RequireReview, rules.require_review, rules_copy::REVIEW_TITLE, rules_copy::REVIEW_HELP),
                (Item::AssignedOnly, rules.assigned_only, rules_copy::ASSIGNED_TITLE, assigned.as_str()),
            ] {
                let mut style = Style::default().fg(if t.editable() { palette().white } else { palette().muted });
                if on(item) {
                    style = style.add_modifier(Modifier::BOLD | Modifier::UNDERLINED);
                }
                rows.push(Row {
                    action: at(item),
                    focus: on(item),
                    ..Row::text(Line::from(vec![
                        Span::styled(if checked { "[x] " } else { "[ ] " }, Style::default().fg(palette().cyan)),
                        Span::styled(title.to_string(), style),
                    ]))
                });
                wrapped(&mut rows, &format!("    {help}"), width, muted);
            }
        }
        if let Some(e) = t.error() {
            rows.push(Row::blank());
            wrapped(&mut rows, &format!("✗ {e}"), width, Style::default().fg(palette().red));
        }
        if let Some(line) = t.status_line() {
            rows.push(Row::blank());
            wrapped(&mut rows, &line, width, Style::default().fg(palette().green));
        }
        rows.push(Row::blank());
        // The buttons on one line, each its own stop.
        let mut spans = Vec::new();
        let mut targets = Vec::new();
        let mut x = 0u16;
        let mut buttons = vec![(Item::Cancel, tr::CANCEL, t.cancel_enabled())];
        if t.offers_force() {
            buttons.push((Item::Force, tr::SWITCH_ANYWAY, t.editable()));
        }
        buttons.push((Item::Primary, t.primary_label(), t.primary_enabled()));
        let mut focus = false;
        for (item, label, enabled) in buttons {
            if !spans.is_empty() {
                spans.push(Span::raw("  "));
                x += 2;
            }
            let text = format!("[ {label} ]");
            let w = panel::display_width(&text) as u16;
            let mut style = Style::default().fg(if enabled { palette().foreground } else { palette().muted });
            if item == Item::Primary && enabled {
                style = style.fg(palette().cyan);
            }
            if item == Item::Force {
                style = style.fg(palette().red);
            }
            if on(item) {
                style = style.add_modifier(Modifier::BOLD | Modifier::REVERSED);
                focus = true;
            }
            if let Some(i) = at(item) {
                targets.push((x, w, Hit::Action(i)));
            }
            spans.push(Span::styled(text, style));
            x += w;
        }
        rows.push(Row { targets, focus, ..Row::text(Line::from(spans)) });
        rows
    }
}
