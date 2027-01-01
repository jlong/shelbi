//! Settings ▸ Phones: the phones paired with this computer for Shelbi
//! Remote, Add Phone's code and Remove, over the shared
//! [`PhonesPage`](shelbi_app::settings::phones::PhonesPage) the desktop
//! app's page draws too.
//!
//! ↑/↓ move between Add Phone and the phones; Enter on Add Phone shows a
//! code, on a phone asks to remove it, and Enter again removes it (Esc keeps
//! it). While a code is shown the page is the code, drawn dark on light
//! whatever the theme so any camera reads it, with Cancel (or Done once a
//! phone used it); Esc closes it too. The page's work runs off the UI thread
//! ([`PhonesSettingsPage::take_work`]).

use chrono::Utc;
use crossterm::event::{KeyCode, KeyEvent};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use shelbi_app::settings::phones::{self as ph, Dialog, List, PhonesDone, PhonesPage, PhonesWork};
use shelbi_app::settings::SettingsPage;

use super::workflows::Nav;
use super::{wrapped, Hit, Row};
use crate::panel;
use crate::theme::{palette, qr_style};

/// The row actions while the list shows: Add Phone is 0, phone `i` is
/// `1 + i`, and its Keep is [`KEEP`].
const KEEP: usize = usize::MAX;
/// The dialog's buttons: its close button (Cancel, Done, Close) and, once a
/// code expired, New Code.
const CLOSE: usize = 0;
const NEW_CODE: usize = 1;

/// The page.
#[derive(Debug, Default)]
pub(crate) struct PhonesSettingsPage {
    page: PhonesPage,
    /// The dialog's selected button.
    button: usize,
}

impl PhonesSettingsPage {
    #[cfg(test)]
    pub(crate) fn page(&self) -> &PhonesPage {
        &self.page
    }

    /// The page is shown: the list is read again.
    pub(crate) fn visit(&mut self) {
        self.page.visit();
    }

    /// The row the keys are on, as the rows' actions count them.
    pub(crate) fn cursor(&self) -> usize {
        if self.page.dialog().is_some() {
            self.button
        } else {
            self.page.cursor()
        }
    }

    pub(crate) fn work_due(&self) -> bool {
        self.page.work_due()
    }

    pub(crate) fn take_work(&mut self) -> Vec<PhonesWork> {
        self.page.take_work()
    }

    pub(crate) fn done(&mut self, done: PhonesDone) {
        self.page.done(done);
        self.button = self.button.min(self.buttons().len().saturating_sub(1));
    }

    /// The clock: a shown code is asked about once a second. Whether there
    /// is work to run, and whether to redraw (the countdown moves).
    pub(crate) fn tick(&mut self, now: std::time::Instant) -> (bool, bool) {
        let waiting = self.page.waiting();
        (self.page.tick(now), waiting)
    }

    /// Whether Esc is the page's (a question or the dialog), not Settings'.
    pub(crate) fn holds_esc(&self) -> bool {
        self.page.dialog().is_some() || self.page.confirming().is_some()
    }

    /// The dialog's buttons, left to right.
    fn buttons(&self) -> Vec<(&'static str, usize)> {
        match self.page.dialog() {
            None => Vec::new(),
            Some(Dialog::Starting | Dialog::Showing(_)) => vec![(ph::CANCEL, CLOSE)],
            Some(Dialog::Paired { .. }) => vec![(ph::DONE, CLOSE)],
            Some(Dialog::Failed { .. }) => vec![("Close", CLOSE)],
            Some(Dialog::Expired) => vec![("Close", CLOSE), ("New Code", NEW_CODE)],
        }
    }

    /// A key: whether it took it (`false` leaves it to Settings).
    pub(crate) fn key(&mut self, k: KeyEvent, nav: Nav) -> bool {
        if k.code == KeyCode::Esc {
            return self.page.back();
        }
        if self.page.dialog().is_some() {
            let count = self.buttons().len();
            match k.code {
                KeyCode::Left | KeyCode::Up => self.button = self.button.saturating_sub(1),
                KeyCode::Right | KeyCode::Down => self.button = (self.button + 1).min(count.saturating_sub(1)),
                _ if nav.activate => self.activate(self.button),
                _ => return false,
            }
            return true;
        }
        if nav.up || nav.down {
            self.page.step(nav.down);
            return true;
        }
        if nav.activate {
            self.page.activate();
            return true;
        }
        match k.code {
            KeyCode::Char('r') if k.modifiers.is_empty() => {
                self.page.visit();
                true
            }
            _ => false,
        }
    }

    /// Run action `i` (a click, or Enter on it).
    pub(crate) fn activate(&mut self, i: usize) {
        if self.page.dialog().is_some() {
            match i {
                NEW_CODE => {
                    self.page.close_dialog();
                    self.page.add_phone();
                }
                _ => self.page.close_dialog(),
            }
            self.button = 0;
            return;
        }
        if i == KEEP {
            self.page.keep();
            return;
        }
        self.page.select(i);
        self.page.activate();
    }

    /// The page's rows at `width`.
    pub(crate) fn rows(&self, width: usize, focused: bool) -> Vec<Row> {
        let muted = Style::default().fg(palette().muted);
        let bold = Style::default().fg(palette().white).add_modifier(Modifier::BOLD);
        if let Some(dialog) = self.page.dialog() {
            return self.dialog_rows(dialog, width, focused);
        }
        let mut rows = vec![Row::text(Line::from(Span::styled(SettingsPage::Phones.label(), bold)))];
        wrapped(&mut rows, ph::INTRO, width, muted);
        rows.push(Row::blank());
        let on = |i: usize| focused && self.page.cursor() == i;
        rows.push(buttons_row(&[(ph::ADD, 0, on(0))], None));
        rows.push(Row::blank());
        match self.page.list() {
            List::Loading => wrapped(&mut rows, "Reading…", width, muted),
            List::Failed(e) => wrapped(&mut rows, e, width, Style::default().fg(palette().red)),
            List::Shown(phones) if phones.is_empty() => wrapped(&mut rows, ph::NONE, width, muted),
            List::Shown(phones) => {
                let now = Utc::now();
                let name_w = phones.iter().map(|p| panel::display_width(&p.name)).max().unwrap_or(0);
                for (i, phone) in phones.iter().enumerate() {
                    let action = 1 + i;
                    let confirming = self.page.confirming() == Some(phone.id.as_str());
                    let name = format!("{}{}", phone.name, " ".repeat(name_w - panel::display_width(&phone.name)));
                    let text = format!("{name}  {}  {}", ph::last_used(phone, now), phone.fingerprint);
                    let text = panel::truncate_right(&text, width.saturating_sub(14));
                    let label = if confirming { ph::CONFIRM_REMOVE } else { ph::REMOVE };
                    let mut row = buttons_row(&[(label, action, on(action))], Some(text));
                    row.action = Some(action);
                    rows.push(row);
                    if confirming {
                        let ask = format!(
                            "Remove {}? Its key comes out of authorized_keys and its connections end.",
                            phone.name
                        );
                        wrapped(&mut rows, &ask, width, Style::default().fg(palette().yellow));
                        rows.push(buttons_row(&[(ph::CONFIRM_REMOVE, action, false), (ph::KEEP, KEEP, false)], None));
                    }
                }
            }
        }
        if let Some(notice) = self.page.notice() {
            rows.push(Row::blank());
            wrapped(&mut rows, notice, width, muted);
        }
        rows
    }

    fn dialog_rows(&self, dialog: &Dialog, width: usize, focused: bool) -> Vec<Row> {
        let muted = Style::default().fg(palette().muted);
        let bold = Style::default().fg(palette().white).add_modifier(Modifier::BOLD);
        let mut rows = vec![Row::text(Line::from(Span::styled(ph::DIALOG_TITLE, bold)))];
        match dialog {
            Dialog::Starting => wrapped(&mut rows, ph::STARTING, width, muted),
            Dialog::Showing(code) => {
                let remaining = code.remaining(Utc::now()).unwrap_or_default();
                rows.push(Row::text(Line::from(vec![
                    Span::styled(ph::SCAN, Style::default().fg(palette().white)),
                    Span::raw("  "),
                    Span::styled(remaining, muted),
                ])));
                rows.push(Row::blank());
                // Black on white, whatever the theme, so a camera reads it.
                let ink = qr_style();
                for line in code.qr.lines() {
                    rows.push(Row::text(Line::from(vec![Span::raw("  "), Span::styled(line, ink)])));
                }
                rows.push(Row::blank());
                rows.push(Row::text(Line::from(Span::styled(code.summary.clone(), bold))));
                if code.tailscale_ssh {
                    wrapped(&mut rows, ph::TAILSCALE_SSH, width, muted);
                } else {
                    wrapped(&mut rows, ph::POWER, width, muted);
                }
                if let (Some(note), Some(line)) = (code.line_note(), &code.line) {
                    rows.push(Row::blank());
                    wrapped(&mut rows, &note, width, muted);
                    wrapped(&mut rows, line, width, Style::default().fg(palette().gray));
                }
            }
            Dialog::Paired { name, line, authorized_keys } => {
                wrapped(&mut rows, &format!("Paired {name}."), width, Style::default().fg(palette().green));
                wrapped(
                    &mut rows,
                    &format!("Its line in {}, which can run only shelbi relay:", ph::tilde(authorized_keys)),
                    width,
                    muted,
                );
                wrapped(&mut rows, line, width, Style::default().fg(palette().gray));
            }
            Dialog::Failed { message, link } => {
                wrapped(&mut rows, message, width, Style::default().fg(palette().red));
                if let Some(link) = link {
                    wrapped(&mut rows, &format!("Open the setting: open \"{link}\""), width, muted);
                }
            }
            Dialog::Expired => wrapped(
                &mut rows,
                "The code expired, and its key is out of authorized_keys again.",
                width,
                muted,
            ),
        }
        rows.push(Row::blank());
        let buttons: Vec<(&str, usize, bool)> =
            self.buttons().into_iter().map(|(label, i)| (label, i, focused && self.button == i)).collect();
        let mut row = buttons_row(&buttons, None);
        row.action = Some(self.button);
        rows.push(row);
        rows
    }
}

/// A line of `[ Label ]` buttons, after `lead` when given; each runs its
/// action on a click.
fn buttons_row(buttons: &[(&str, usize, bool)], lead: Option<String>) -> Row {
    let (mut spans, mut targets) = (Vec::new(), Vec::new());
    let mut x = 0u16;
    if let Some(lead) = lead {
        x = panel::display_width(&lead) as u16 + 2;
        spans.push(Span::raw(format!("{lead}  ")));
    }
    for &(label, action, on) in buttons {
        let text = format!("[ {label} ]");
        let w = panel::display_width(&text) as u16;
        let mut style = Style::default().fg(palette().cyan);
        if on {
            style = style.add_modifier(Modifier::BOLD | Modifier::REVERSED);
        }
        targets.push((x, w, Hit::Action(action)));
        spans.extend([Span::styled(text, style), Span::raw("  ")]);
        x += w + 2;
    }
    let focus = buttons.iter().any(|b| b.2);
    Row { targets, focus, ..Row::text(Line::from(spans)) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::KeyModifiers;

    fn enter() -> (KeyEvent, Nav) {
        (KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), Nav { up: false, down: false, activate: true })
    }

    #[test]
    fn enter_on_add_phone_asks_for_a_code_and_esc_closes_it() {
        let mut page = PhonesSettingsPage::default();
        page.visit();
        assert_eq!(page.take_work(), vec![PhonesWork::List]);
        page.done(PhonesDone::Listed(Ok(vec![])));
        let text: Vec<String> = page.rows(60, true).iter().map(|r| r.line.to_string()).collect();
        assert!(text.iter().any(|l| l.contains("[ Add Phone ]")), "{text:?}");
        assert!(text.iter().any(|l| l.contains(ph::NONE)));

        let (k, nav) = enter();
        assert!(page.key(k, nav));
        assert_eq!(page.take_work(), vec![PhonesWork::Start]);
        let text: Vec<String> = page.rows(60, true).iter().map(|r| r.line.to_string()).collect();
        assert!(text.iter().any(|l| l.contains(ph::STARTING)) && text.iter().any(|l| l.contains("[ Cancel ]")));
        assert!(page.holds_esc());
        assert!(page.key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE), Nav { up: false, down: false, activate: false }));
        assert!(page.page().dialog().is_none());
        assert!(!page.holds_esc());
        assert_eq!(page.page().items(), vec![shelbi_app::settings::phones::Item::Add]);
    }
}
