//! Settings ▸ Changelog (`changelog-storage`): where the project's Changelog
//! is stored, set up or moved, over the shared
//! [`StorageForm`](shelbi_app::changelog_storage::StorageForm) the desktop
//! app's Changelog page draws too. The form's lines and keys are
//! [`StorageEditor`]'s, which the Changelog page's set-up screen draws as
//! well.
//!
//! ↑/↓ move between the rows; Enter on an option picks it, ←/→ step
//! between them; Enter on the field types in it; Enter on a button runs it;
//! `r` asks the hub again. The hub's work runs off the UI thread
//! ([`ChangelogSettingsPage::take_work`]).

use crossterm::event::{KeyCode, KeyEvent};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use shelbi_app::changelog_storage::{StorageDone, StorageWork, STORAGE_TITLE};
use shelbi_app::settings::SettingsPage;

use super::workflows::Nav;
use super::{wrapped, Hit, Row};
use crate::shell::changelog_storage::StorageEditor;
use crate::theme::palette;

/// The page: the editor and the project it's for.
#[derive(Debug, Clone, Default)]
pub(crate) struct ChangelogSettingsPage {
    project: Option<String>,
    editor: StorageEditor,
}

impl ChangelogSettingsPage {
    pub(crate) fn cursor(&self) -> usize {
        self.editor.cursor()
    }

    #[cfg(test)]
    pub(crate) fn editor(&self) -> &StorageEditor {
        &self.editor
    }

    /// A visit for `project` (`None`: no project open): the hub is asked
    /// again.
    pub(crate) fn visit(&mut self, project: Option<&str>) {
        if self.project.as_deref() != project {
            self.project_changed();
            self.project = project.map(str::to_string);
        }
        if self.project.is_some() {
            self.editor.reload();
        }
    }

    /// Another project is shown: everything goes.
    pub(crate) fn project_changed(&mut self) {
        self.project = None;
        self.editor = StorageEditor::new(false);
        // Nothing to ask until a visit names the project.
        self.editor.take_work();
    }

    pub(crate) fn work_due(&self) -> bool {
        self.project.is_some() && self.editor.work_due()
    }

    /// The work to run now, for its project.
    pub(crate) fn take_work(&mut self) -> Option<(String, Vec<StorageWork>)> {
        let project = self.project.clone()?;
        self.work_due().then(|| (project, self.editor.take_work()))
    }

    /// A piece of work landed for `project`. Returns whether it was taken.
    pub(crate) fn done(&mut self, project: &str, done: StorageDone) -> bool {
        if self.project.as_deref() != Some(project) {
            return false;
        }
        self.editor.done(done);
        true
    }

    pub(crate) fn typing(&self) -> bool {
        self.editor.typing()
    }

    pub(crate) fn cancel_typing(&mut self) {
        self.editor.cancel_typing();
    }

    pub(crate) fn commit_typing(&mut self) {
        self.editor.commit_typing();
    }

    pub(crate) fn paste(&mut self, text: &str) -> bool {
        self.editor.paste(text)
    }

    /// A key: whether it took it (`false` leaves it to Settings).
    pub(crate) fn key(&mut self, k: KeyEvent, nav: Nav) -> bool {
        if self.editor.typing() {
            return self.editor.key(k);
        }
        if nav.up || nav.down {
            self.editor.step(nav.down);
            return true;
        }
        if nav.activate {
            self.editor.activate(self.editor.cursor());
            return true;
        }
        match k.code {
            KeyCode::Left | KeyCode::Right => self.editor.key(k),
            KeyCode::Char('r') if k.modifiers.is_empty() => {
                self.editor.reload();
                true
            }
            _ => false,
        }
    }

    /// Run row `i` (a click).
    pub(crate) fn activate(&mut self, i: usize) {
        self.editor.activate(i);
    }

    /// The page's rows at `width`.
    pub(crate) fn rows(&self, width: usize, focused: bool, has_project: bool) -> Vec<Row> {
        let muted = Style::default().fg(palette().muted);
        let bold = Style::default().fg(palette().white).add_modifier(Modifier::BOLD);
        let mut rows = vec![Row::text(Line::from(Span::styled(SettingsPage::Changelog.label(), bold)))];
        if !has_project {
            wrapped(&mut rows, "Open a project to set up its changelog.", width, muted);
            return rows;
        }
        wrapped(&mut rows, "Where the project's record of what has shipped is kept.", width, muted);
        rows.push(Row::blank());
        rows.push(Row::text(Line::from(Span::styled(STORAGE_TITLE, bold))));
        for line in self.editor.lines(width, focused) {
            rows.push(Row {
                action: line.action,
                focus: line.focus,
                targets: line.targets.into_iter().map(|(x, w, i)| (x, w, Hit::Action(i))).collect(),
                ..Row::text(line.line)
            });
        }
        rows
    }
}
