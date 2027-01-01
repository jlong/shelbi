//! Where the Changelog is stored, in the TUI: the shared
//! [`StorageForm`] (`shelbi_app::changelog_storage`, which the desktop app
//! draws too) as lines, keys and clicks. Two places draw it: the Changelog
//! page's set-up screen (a project with no changelog yet) and Settings ▸
//! Changelog.
//!
//! ```text
//!  (•) A branch of the repository
//!      Kept on its own orphan branch, …
//!      Branch
//!      ┌──────────────────────────────┐
//!      │ docs/changelog               │
//!      └──────────────────────────────┘
//!  ( ) A folder in the repository
//!  ( ) Shelbi's project settings (this machine only)
//!
//!  42 entries will be moved to the new location.
//!  [ Switch without moving ]  [ Move ]
//! ```
//!
//! ↑/↓ (and Tab) move between the rows; Enter or Space on an option picks
//! it, ←/→ step between the options; Enter on the field types in it (Enter
//! keeps it, Esc puts it back); Enter on a button runs it. The hub's work
//! runs off the UI thread: the host takes it ([`StorageEditor::take_work`])
//! and hands each result back ([`StorageEditor::done`]).

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use shelbi_app::changelog_storage::{
    self as model, StorageDone, StorageForm, StorageWork, LOADING, MOVE, NOT_SET_UP, SET_UP, SOURCES, SWITCH,
    SWITCH_ONLY, WORKING,
};
use shelbi_app::settings::general::LineInput;
use shelbi_core::ChangelogSource;

use crate::panel;
use crate::textbox::{self, Textbox};
use crate::theme::palette;

/// A row the keys stop on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Item {
    Source(ChangelogSource),
    /// The picked option's branch or folder.
    Field,
    Button(Press),
}

/// What a button does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Press {
    /// Set up, or Switch: no entries to move.
    Apply,
    /// Switch and leave the entries where they are.
    SwitchOnly,
    /// Switch and move the entries along.
    Move,
}

/// One drawn line: what a click on it (or on a button in it) runs, and
/// whether it holds the focus.
pub(crate) struct EditorLine {
    pub line: Line<'static>,
    pub action: Option<usize>,
    /// Buttons on the line (`x`, `w`, the item they run).
    pub targets: Vec<(u16, u16, usize)>,
    pub focus: bool,
}

impl EditorLine {
    fn text(line: Line<'static>) -> EditorLine {
        EditorLine { line, action: None, targets: Vec::new(), focus: false }
    }
}

/// The form, the row the keys are on and the field being typed.
#[derive(Debug, Clone, Default)]
pub(crate) struct StorageEditor {
    form: StorageForm,
    cursor: usize,
    typing: Option<LineInput>,
    /// Draw it as the set-up screen (its one button says Set up).
    setup: bool,
}

impl StorageEditor {
    /// The editor, its first read queued (`setup`: the set-up screen's).
    pub(crate) fn new(setup: bool) -> StorageEditor {
        StorageEditor { form: StorageForm::new(), cursor: 0, typing: None, setup }
    }

    #[cfg(test)]
    pub(crate) fn form(&self) -> &StorageForm {
        &self.form
    }

    pub(crate) fn cursor(&self) -> usize {
        self.cursor
    }

    /// Ask the hub again.
    pub(crate) fn reload(&mut self) {
        self.form.reload();
    }

    pub(crate) fn work_due(&self) -> bool {
        self.form.work_due()
    }

    pub(crate) fn take_work(&mut self) -> Vec<StorageWork> {
        self.form.take_work()
    }

    /// A piece of work landed. Returns whether it stored the changelog
    /// somewhere new (the host reads it again).
    pub(crate) fn done(&mut self, done: StorageDone) -> bool {
        let applied = matches!(&done, StorageDone::Applied(shelbi_app::changelog_storage::StorageReply::Status(_)));
        self.form.done(done);
        self.clamp_cursor();
        applied
    }

    /// The rows the keys stop on, top to bottom.
    pub(crate) fn items(&self) -> Vec<Item> {
        if !self.form.loaded() {
            return Vec::new();
        }
        let mut items = Vec::new();
        for source in SOURCES {
            items.push(Item::Source(source));
            if source == self.form.source() && model::field_label(source).is_some() {
                items.push(Item::Field);
            }
        }
        items.extend(self.buttons().into_iter().map(|(p, _)| Item::Button(p)));
        items
    }

    /// The buttons and their labels.
    fn buttons(&self) -> Vec<(Press, &'static str)> {
        let f = &self.form;
        if self.setup || !f.is_set_up() {
            vec![(Press::Apply, SET_UP)]
        } else if f.entries_to_move() > 0 {
            vec![(Press::SwitchOnly, SWITCH_ONLY), (Press::Move, MOVE)]
        } else {
            vec![(Press::Apply, SWITCH)]
        }
    }

    fn clamp_cursor(&mut self) {
        let n = self.items().len();
        self.cursor = self.cursor.min(n.saturating_sub(1));
    }

    // --- typing ------------------------------------------------------------------

    pub(crate) fn typing(&self) -> bool {
        self.typing.is_some()
    }

    pub(crate) fn cancel_typing(&mut self) {
        self.typing = None;
    }

    pub(crate) fn paste(&mut self, text: &str) -> bool {
        match self.typing.as_mut() {
            Some(input) => {
                input.paste(text.trim());
                true
            }
            None => false,
        }
    }

    /// Enter in the field (or a click elsewhere): the text is kept.
    pub(crate) fn commit_typing(&mut self) {
        let Some(input) = self.typing.take() else { return };
        self.form.set_field(self.form.source(), input.text());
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

    pub(crate) fn step(&mut self, down: bool) {
        let n = self.items().len();
        self.cursor = if down { (self.cursor + 1).min(n.saturating_sub(1)) } else { self.cursor.saturating_sub(1) };
    }

    /// A key: whether it took it (`false` leaves it to the host: Esc and
    /// the host's own keys).
    pub(crate) fn key(&mut self, k: KeyEvent) -> bool {
        if self.typing() {
            self.typing_key(k);
            return true;
        }
        let shift = k.modifiers.contains(KeyModifiers::SHIFT);
        match k.code {
            KeyCode::Up | KeyCode::BackTab => self.step(false),
            KeyCode::Tab if shift => self.step(false),
            KeyCode::Down | KeyCode::Tab => self.step(true),
            KeyCode::Enter | KeyCode::Char(' ') if k.modifiers.difference(KeyModifiers::SHIFT).is_empty() => {
                self.activate(self.cursor)
            }
            KeyCode::Left | KeyCode::Right
                if matches!(self.items().get(self.cursor), Some(Item::Source(_))) =>
            {
                self.form.step(if k.code == KeyCode::Right { 1 } else { -1 });
                let now = Item::Source(self.form.source());
                if let Some(at) = self.items().iter().position(|i| *i == now) {
                    self.cursor = at;
                }
            }
            _ => return false,
        }
        true
    }

    /// Run row `i` (Enter, a click).
    pub(crate) fn activate(&mut self, i: usize) {
        let Some(item) = self.items().get(i).copied() else { return };
        self.commit_typing();
        self.cursor = i;
        if self.form.busy() {
            return;
        }
        match item {
            Item::Source(source) => {
                self.form.select(source);
                // The picked option's field shows under it: the cursor
                // stays on the option.
                if let Some(at) = self.items().iter().position(|i| *i == item) {
                    self.cursor = at;
                }
            }
            Item::Field => self.typing = Some(LineInput::new(self.form.field(self.form.source()))),
            Item::Button(Press::Apply | Press::SwitchOnly) => self.form.apply(false),
            Item::Button(Press::Move) => self.form.apply(true),
        }
        self.clamp_cursor();
    }

    // --- drawing -----------------------------------------------------------------

    /// The editor's lines at `width`; `focused`: the keys are on it.
    pub(crate) fn lines(&self, width: usize, focused: bool) -> Vec<EditorLine> {
        let muted = Style::default().fg(palette().muted);
        let red = Style::default().fg(palette().red);
        let wrapped = |out: &mut Vec<EditorLine>, text: &str, style: Style| {
            for line in shelbi_app::overlay::error_log::wrap(text, width.max(1)) {
                out.push(EditorLine::text(Line::from(Span::styled(line, style))));
            }
        };
        let mut out = Vec::new();
        let f = &self.form;
        if !f.loaded() {
            let text = f.load_error().map_or(LOADING.to_string(), |e| format!("✗ {e}"));
            wrapped(&mut out, &text, if f.load_error().is_some() { red } else { muted });
            if f.load_error().is_some() {
                wrapped(&mut out, "Press r to try again.", muted);
            }
            return out;
        }
        let items = self.items();
        let at = |item: Item| items.iter().position(|i| *i == item);
        let on = |item: Item| focused && at(item) == Some(self.cursor);
        for source in SOURCES {
            let item = Item::Source(source);
            let picked = f.source() == source;
            let mut label = Style::default().fg(palette().white);
            if on(item) {
                label = label.add_modifier(Modifier::BOLD | Modifier::UNDERLINED);
            }
            out.push(EditorLine {
                action: at(item),
                focus: on(item),
                ..EditorLine::text(Line::from(vec![
                    Span::styled(
                        if picked { "(•) " } else { "( ) " },
                        Style::default().fg(if picked { palette().cyan } else { palette().gray }),
                    ),
                    Span::styled(model::option_title(source), label),
                ]))
            });
            wrapped(&mut out, &format!("    {}", model::option_body(source)), muted);
            let Some(field_label) = model::field_label(source).filter(|_| picked) else {
                continue;
            };
            let shown = self.typing.as_ref().map(LineInput::text).unwrap_or_else(|| f.field(source).to_string());
            let error = f.field_error(source);
            let mut field = Textbox::new(&shown)
                .placeholder(model::placeholder(source))
                .focused(on(Item::Field))
                .invalid(error.is_some());
            if let Some(input) = &self.typing {
                field = field.caret(Some(input.caret()));
            }
            let room = width.saturating_sub(4).max(1);
            let indent = |line: Line<'static>| {
                let mut spans = vec![Span::raw("    ")];
                spans.extend(line.spans);
                Line::from(spans)
            };
            out.push(EditorLine {
                action: at(Item::Field),
                ..EditorLine::text(indent(textbox::label(field_label, on(Item::Field), false, room)))
            });
            for (n, line) in field.lines(room.min(textbox::MAX_W)).into_iter().enumerate() {
                out.push(EditorLine {
                    action: at(Item::Field),
                    focus: on(Item::Field) && n == 1,
                    ..EditorLine::text(indent(line))
                });
            }
            if let Some(e) = error {
                wrapped(&mut out, &format!("    ✗ {e}"), red);
            } else if self.typing.is_some() {
                wrapped(&mut out, "    Enter keeps it; Esc puts it back.", muted);
            }
        }
        out.push(EditorLine::text(Line::default()));

        // What applying does, then the buttons.
        let moving = f.entries_to_move();
        let line = if !f.is_set_up() {
            (!self.setup).then(|| NOT_SET_UP.to_string())
        } else if moving > 0 {
            Some(model::move_line(moving))
        } else {
            f.status().and_then(|s| s.config.as_ref().map(|c| (s.entries, c.describe()))).map(|(n, place)| match n {
                1 => format!("1 entry, on {place}."),
                n => format!("{n} entries, on {place}."),
            })
        };
        if let Some(line) = line {
            wrapped(&mut out, &line, muted);
        }
        let live = f.can_apply();
        let mut spans = Vec::new();
        let mut targets = Vec::new();
        let mut x = 0u16;
        let mut focus = false;
        for (press, label) in self.buttons() {
            let item = Item::Button(press);
            let text = format!("[ {} ]", if f.busy() { WORKING } else { label });
            let mut style = Style::default().fg(if live { palette().cyan } else { palette().muted });
            if on(item) {
                style = style.add_modifier(Modifier::BOLD | Modifier::REVERSED);
                focus = true;
            }
            let w = panel::display_width(&text) as u16;
            if let Some(i) = at(item) {
                targets.push((x, w, i));
            }
            spans.push(Span::styled(text, style));
            spans.push(Span::raw("  "));
            x += w + 2;
        }
        out.push(EditorLine { targets, focus, ..EditorLine::text(Line::from(spans)) });
        if let Some(e) = f.error() {
            out.push(EditorLine::text(Line::default()));
            wrapped(&mut out, &format!("✗ {e}"), red);
        } else if let Some(n) = f.notice() {
            out.push(EditorLine::text(Line::default()));
            wrapped(&mut out, n, Style::default().fg(palette().green));
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use shelbi_app::changelog_storage::{StorageReply, StorageStatus};
    use shelbi_core::ChangelogConfig;

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn loaded(status: StorageStatus, setup: bool) -> StorageEditor {
        let mut e = StorageEditor::new(setup);
        assert_eq!(e.take_work(), vec![StorageWork::Load]);
        e.done(StorageDone::Loaded(StorageReply::Status(status)));
        e
    }

    fn text(e: &StorageEditor) -> String {
        e.lines(80, true)
            .iter()
            .map(|l| l.line.spans.iter().map(|s| s.content.as_ref()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn set_up_defaults_to_the_changelog_branch() {
        let mut e = loaded(StorageStatus::default(), true);
        assert_eq!(e.form().source(), ChangelogSource::Branch);
        let shown = text(&e);
        assert!(shown.contains("docs/changelog") && shown.contains(SET_UP), "{shown}");
        // Down to the button (branch, its field, folder, state, button).
        for _ in 0..4 {
            e.key(key(KeyCode::Down));
        }
        assert_eq!(e.items()[e.cursor()], Item::Button(Press::Apply));
        e.key(key(KeyCode::Enter));
        let work = e.take_work();
        assert!(
            matches!(&work[..], [StorageWork::Apply { config, move_entries: false, .. }] if config.branch_name() == "docs/changelog"),
            "{work:?}"
        );
    }

    #[test]
    fn a_new_place_offers_to_move_the_entries_and_the_field_types() {
        let status = StorageStatus { config: Some(ChangelogConfig::state()), entries: 3, ..StorageStatus::default() };
        let mut e = loaded(status, false);
        assert_eq!(e.form().source(), ChangelogSource::State);
        assert!(text(&e).contains("3 entries, on"), "{}", text(&e));
        // ← steps to the folder, whose field shows.
        e.key(key(KeyCode::Left));
        assert_eq!(e.form().source(), ChangelogSource::Folder);
        assert!(text(&e).contains(&model::move_line(3)));
        assert!(e.items().contains(&Item::Button(Press::Move)));
        // Type a folder: Enter on the field, the text, Enter.
        e.key(key(KeyCode::Down));
        assert_eq!(e.items()[e.cursor()], Item::Field);
        e.key(key(KeyCode::Enter));
        assert!(e.typing());
        for _ in 0.."changelog".len() {
            e.key(key(KeyCode::Backspace));
        }
        for c in "notes".chars() {
            e.key(key(KeyCode::Char(c)));
        }
        e.key(key(KeyCode::Enter));
        assert!(!e.typing());
        assert_eq!(e.form().field(ChangelogSource::Folder), "notes");
        let at = e.items().iter().position(|i| *i == Item::Button(Press::Move)).unwrap();
        e.activate(at);
        let work = e.take_work();
        assert!(
            matches!(&work[..], [StorageWork::Apply { config, move_entries: true, .. }] if config.folder_path() == "notes"),
            "{work:?}"
        );
        assert!(text(&e).contains(WORKING));
    }
}
