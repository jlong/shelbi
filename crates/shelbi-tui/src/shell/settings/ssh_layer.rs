//! "Connect with Tailscale SSH" on the General page: the machines' table, and
//! what opens over the page from it ([`shelbi_app::settings::tailscale_ssh`]).
//!
//! - A machine that offers it opens a menu: Automatic, On, Off, and Turn Off
//!   where Shelbi turned it on. A pick saves at once.
//! - Turn On… and Turn Off open the dialog, which asks, runs the change, and
//!   shows the link to approve or what to do by hand. Its own buttons are the
//!   only way to change anything at the machine. Cancel has the keys when it
//!   asks, so Enter twice agrees to nothing.
//!
//! Closing Settings closes the dialog, which cancels what it runs.

use std::sync::Arc;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::{
    layout::Rect,
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::Paragraph,
    Frame,
};
use shelbi_app::launch::setup::{self, HostInstaller, SetupFlow};
use shelbi_app::settings::machine_check::StageState;
use shelbi_app::settings::tailscale_ssh::{
    self as ssh, Control, Machine, Offers, Phase, Pick, Place, Press, Pressed, SshActions, SshDialog, SshTable, Turn,
    View,
};

use super::workflows::{Nav, WorkflowsPage};
use super::{Row, SettingsAction};
use crate::button::{Align, Button};
use crate::modal_form::FormLines;
use crate::panel;
use crate::table::{Cell, Column, Table};
use crate::theme::palette;

const MENU_W: u16 = 44;
const DIALOG_W: u16 = 78;
/// The wheel's and Page Up's steps through a dialog that doesn't fit.
const WHEEL: isize = 2;
const PAGE: isize = 8;

/// What a click on the layer hits, and what its keys are on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Hit {
    /// Entry `.0` of the menu.
    Pick(usize),
    At(Place),
    Panel,
}

enum Layer {
    Menu { machine: String, selected: usize },
    Dialog(Box<Dialog>),
}

struct Dialog {
    ssh: SshDialog,
    /// Its revision when the keys' place was chosen.
    revision: u64,
    focus: Hit,
    /// Lines scrolled by hand.
    nudge: isize,
    copied: Option<usize>,
}

/// The layer over the General page, while one shows, and what reaches a machine
/// from it.
pub(crate) struct SshLayer {
    layer: Option<Layer>,
    /// Click targets from the last draw, the layer's rect last.
    hits: Vec<(Rect, Hit)>,
    pub(crate) actions: Arc<dyn SshActions>,
    installer: Arc<dyn HostInstaller>,
}

impl Default for SshLayer {
    fn default() -> Self {
        SshLayer {
            layer: None,
            hits: Vec::new(),
            actions: crate::launch::ssh_actions(),
            installer: crate::launch::host_installer(),
        }
    }
}

impl SshLayer {
    pub(crate) fn is_open(&self) -> bool {
        self.layer.is_some()
    }

    #[cfg(all(test, unix))]
    pub(crate) fn view(&self) -> Option<View> {
        match self.layer.as_ref()? {
            Layer::Dialog(d) => Some(d.ssh.view()),
            Layer::Menu { .. } => None,
        }
    }

    /// Close what shows. What a dialog runs is cancelled, and undone.
    pub(crate) fn close(&mut self) {
        self.layer = None;
        self.hits.clear();
    }

    /// A machine's "Use it" was pressed.
    pub(crate) fn open(&mut self, machine: &Machine) {
        if machine.dimmed().is_some() {
            return;
        }
        match machine.control() {
            Control::None => {}
            Control::TurnOn => self.ask(machine, Turn::On),
            Control::Choose => {
                let is_chosen = |p: &Pick| *p == Pick::Use(machine.choice);
                let selected = machine.picks().iter().position(is_chosen).unwrap_or(0);
                self.layer = Some(Layer::Menu { machine: machine.id.clone(), selected });
            }
        }
    }

    /// The question before a change. No shell in this app is ever on another
    /// machine, so it counts none.
    fn ask(&mut self, machine: &Machine, turn: Turn) {
        let (actions, installer) = (self.actions.clone(), self.installer.clone());
        let dialog = SshDialog::ask(machine, turn, 0, actions, installer, setup::spawn_thread(), Arc::new(|| {}));
        let focus = Hit::At(dialog.view().first_place());
        let revision = dialog.revision();
        self.layer = Some(Layer::Dialog(Box::new(Dialog { ssh: dialog, revision, focus, nudge: 0, copied: None })));
    }

    /// Show `phase` in the dialog.
    #[cfg(test)]
    pub(crate) fn stage(&mut self, machine: &Machine, turn: Turn, phase: Phase) {
        self.ask(machine, turn);
        if let Some(Layer::Dialog(d)) = &self.layer {
            d.ssh.stage(phase);
        }
        self.poll();
    }

    /// What the dialog runs may have moved on. Whether to draw again.
    pub(crate) fn poll(&mut self) -> bool {
        let Some(Layer::Dialog(d)) = self.layer.as_mut() else { return false };
        d.ssh.tick();
        let revision = d.ssh.revision();
        let is_new = revision != d.revision;
        if is_new {
            d.revision = revision;
            d.refocus();
        }
        is_new
    }

    fn pick(&mut self, table: &mut SshTable, machine: &str, at: usize) -> SettingsAction {
        self.close();
        let Some(machine) = table.machine(machine) else { return SettingsAction::Stay };
        match machine.picks().get(at) {
            Some(Pick::Use(choice)) => {
                table.choose(&machine.id, *choice).map_or(SettingsAction::Stay, SettingsAction::ChooseSsh)
            }
            Some(Pick::TurnOff) if machine.dimmed().is_none() => {
                self.ask(&machine, Turn::Off);
                SettingsAction::Stay
            }
            _ => SettingsAction::Stay,
        }
    }

    pub(crate) fn key(&mut self, table: &mut SshTable, k: KeyEvent, nav: Nav) -> SettingsAction {
        match self.layer.as_mut() {
            None => SettingsAction::Stay,
            Some(Layer::Menu { machine, selected }) => {
                let last = table.machine(machine).map_or(0, |m| m.picks().len() - 1);
                match k.code {
                    KeyCode::Esc => self.close(),
                    KeyCode::Home => *selected = 0,
                    KeyCode::End => *selected = last,
                    _ if nav.up => *selected = selected.saturating_sub(1),
                    _ if nav.down => *selected = (*selected + 1).min(last),
                    _ if nav.activate || k.code == KeyCode::Char(' ') => {
                        let (machine, selected) = (machine.clone(), *selected);
                        return self.pick(table, &machine, selected);
                    }
                    _ => {}
                }
                SettingsAction::Stay
            }
            Some(Layer::Dialog(d)) => {
                let back = k.code == KeyCode::BackTab || k.modifiers.contains(KeyModifiers::SHIFT);
                match k.code {
                    KeyCode::Esc => {
                        let pressed = d.ssh.escape();
                        return self.pressed(pressed);
                    }
                    KeyCode::Tab | KeyCode::BackTab => d.step(!back),
                    KeyCode::Left => d.step(false),
                    KeyCode::Right => d.step(true),
                    KeyCode::PageUp => d.nudge -= PAGE,
                    KeyCode::PageDown => d.nudge += PAGE,
                    _ if nav.up => d.step(false),
                    _ if nav.down => d.step(true),
                    _ if nav.activate || k.code == KeyCode::Char(' ') => {
                        let focus = d.focus;
                        return self.hit(focus);
                    }
                    _ => {}
                }
                SettingsAction::Stay
            }
        }
    }

    pub(crate) fn mouse(&mut self, table: &mut SshTable, m: MouseEvent) -> SettingsAction {
        let hit = self.hits.iter().find(|(r, _)| panel::in_rect(*r, m.column, m.row)).map(|(_, h)| *h);
        let is_click = matches!(m.kind, MouseEventKind::Down(MouseButton::Left));
        match (self.layer.as_mut(), hit) {
            (Some(Layer::Menu { machine, .. }), Some(Hit::Pick(at))) if is_click => {
                let machine = machine.clone();
                self.pick(table, &machine, at)
            }
            (Some(Layer::Menu { .. }), None) if is_click => {
                self.close();
                SettingsAction::Stay
            }
            (Some(Layer::Dialog(d)), hit) => {
                match (m.kind, hit) {
                    (MouseEventKind::ScrollUp, _) => d.nudge -= WHEEL,
                    (MouseEventKind::ScrollDown, _) => d.nudge += WHEEL,
                    (_, Some(hit)) if is_click && hit != Hit::Panel => {
                        d.focus = hit;
                        return self.hit(hit);
                    }
                    _ => {}
                }
                SettingsAction::Stay
            }
            _ => SettingsAction::Stay,
        }
    }

    fn hit(&mut self, hit: Hit) -> SettingsAction {
        let Some(Layer::Dialog(d)) = self.layer.as_mut() else { return SettingsAction::Stay };
        match hit {
            Hit::At(Place::Press(press)) => {
                let pressed = d.ssh.press(press);
                self.pressed(pressed)
            }
            Hit::At(Place::Copy(at)) => {
                d.copied = Some(at);
                d.ssh.view().copies().into_iter().nth(at).map_or(SettingsAction::Stay, SettingsAction::Copy)
            }
            Hit::At(Place::Policy) => SettingsAction::OpenUrl(ssh::ACCESS_CONTROLS.into()),
            Hit::Pick(_) | Hit::Panel => SettingsAction::Stay,
        }
    }

    fn pressed(&mut self, pressed: Pressed) -> SettingsAction {
        match pressed {
            Pressed::Stay => SettingsAction::Stay,
            // The machine may be another way now, so the table looks again.
            Pressed::Close => {
                self.close();
                SettingsAction::LookForTailscale
            }
            Pressed::Open(link) => SettingsAction::OpenUrl(link),
            Pressed::Copy(text) => SettingsAction::Copy(text),
        }
    }

    pub(crate) fn hints(&self, moves: &str) -> String {
        match self.layer {
            Some(Layer::Dialog(_)) => "Tab next · PgUp/PgDn scroll · ⏎ press · Esc close".into(),
            _ => format!("{moves} choose · ⏎ pick · Esc close"),
        }
    }

    pub(crate) fn render(&mut self, table: &SshTable, f: &mut Frame, area: Rect) {
        self.hits.clear();
        match &mut self.layer {
            None => {}
            Some(Layer::Menu { machine, selected }) => {
                let Some(machine) = table.machine(machine) else { return };
                render_menu(&machine, *selected, f, area, &mut self.hits);
            }
            Some(Layer::Dialog(d)) => d.render(f, area, &mut self.hits),
        }
    }
}

fn render_menu(machine: &Machine, selected: usize, f: &mut Frame, area: Rect, hits: &mut Vec<(Rect, Hit)>) {
    let picks = machine.picks();
    let Some(rect) = WorkflowsPage::popup(area, MENU_W, picks.len() as u16 + 2) else { return };
    let inner = WorkflowsPage::frame(f, rect, &format!(" Use it on {} ", machine.name));
    for (i, pick) in picks.iter().enumerate().take(inner.height as usize) {
        let row = Rect { y: inner.y + i as u16, height: 1, ..inner };
        let note = match (*pick == Pick::Use(machine.choice), pick.detail()) {
            (true, Some(detail)) => format!("{detail} ✓"),
            (true, None) => "✓".into(),
            (false, detail) => detail.unwrap_or_default().into(),
        };
        let line = super::menu_line(&pick.label(&machine.name), &note, inner.width as usize, i == selected, false);
        f.render_widget(Paragraph::new(line), row);
        hits.push((row, Hit::Pick(i)));
    }
    hits.push((rect, Hit::Panel));
}

impl Dialog {
    fn refocus(&mut self) {
        let view = self.ssh.view();
        self.focus = Hit::At(match self.focus {
            Hit::At(was) => view.place_after(was),
            _ => view.first_place(),
        });
        (self.nudge, self.copied) = (0, None);
    }

    fn step(&mut self, forward: bool) {
        let controls: Vec<Hit> = self.lines(DIALOG_W as usize).controls.iter().map(|c| c.hit).collect();
        let Some(at) = controls.iter().position(|h| *h == self.focus) else {
            self.focus = Hit::At(self.ssh.view().first_place());
            return;
        };
        let by = if forward { 1 } else { controls.len() - 1 };
        self.focus = controls[(at + by) % controls.len()];
        self.nudge = 0;
    }

    fn lines(&self, width: usize) -> FormLines<Hit> {
        let p = palette();
        let (plain, muted) = (Style::default().fg(p.foreground), Style::default().fg(p.muted));
        let view = self.ssh.view();
        let mut out = FormLines::new(width);
        out.heading(&view.title(), "");
        match &view.phase {
            Phase::Ask => {
                out.text(&view.will_run(), plain);
                out.blank();
                code(&mut out, "  ", view.command());
                out.blank();
                for means in view.means() {
                    bullet(&mut out, "•", &means, plain);
                }
            }
            Phase::SettingUp(flow) => setup_rows(&mut out, flow),
            Phase::Running { .. } => {
                out.text(&view.message().unwrap_or_default(), plain);
                if let Some(link) = view.link() {
                    out.blank();
                    out.text(link.as_str(), Style::default().fg(p.cyan));
                }
            }
            Phase::Failed(failed) => {
                out.text(&failed.message, Style::default().fg(p.red));
                self.by_hand(&mut out, &view);
            }
            Phase::Done => out.text(&view.message().unwrap_or_default(), Style::default().fg(p.green)),
        }
        if let (Phase::SettingUp(_), Some(message)) = (&view.phase, view.message()) {
            out.blank();
            out.text(&message, muted);
        }
        out.footer();
        out.blank();
        let buttons = view.buttons();
        let shown: Vec<(Button, Hit)> = buttons
            .iter()
            .enumerate()
            .map(|(i, b)| {
                let hit = Hit::At(Place::Press(b.press));
                let is_main = i + 1 == buttons.len() && !matches!(b.press, Press::Cancel | Press::Close);
                let button = if is_main { Button::primary(&b.label) } else { Button::secondary(&b.label) };
                (button.focused(self.focus == hit).enabled(b.enabled), hit)
            })
            .collect();
        out.buttons(&shown, Align::Right);
        out
    }

    /// The steps, then the rules, each with its Copy.
    fn by_hand(&self, out: &mut FormLines<Hit>, view: &View) {
        let p = palette();
        let (plain, muted) = (Style::default().fg(p.foreground), Style::default().fg(p.muted));
        let mut copy = 0;
        for (n, step) in view.steps().iter().enumerate() {
            out.blank();
            let first = out.lines.len();
            bullet(out, &format!("{}.", n + 1), &step.text, plain);
            if let Some(command) = step.copy {
                self.copy_line(out, first, &format!("   {command}"), Style::default().fg(p.cyan), &mut copy);
            }
        }
        let Some(policy) = view.policy() else { return };
        let rules = match ssh::rules(policy) {
            Ok(rules) => rules,
            Err(why) => {
                out.blank();
                return out.text(why, plain);
            }
        };
        for (title, rule) in rules {
            out.blank();
            let first = out.lines.len();
            self.copy_line(out, first, title, plain.add_modifier(Modifier::BOLD), &mut copy);
            for step in &rule.steps {
                bullet(out, "•", step, plain);
            }
            for line in rule.text.lines() {
                code(out, "  ", line);
            }
            out.text(&rule.allows, muted);
            // Its place takes in the whole rule, so the keys show all of it.
            let end = out.lines.len();
            if let Some(control) = out.controls.last_mut() {
                control.end = end;
            }
        }
        out.blank();
        out.text(&format!("{} {}", ssh::POLICY_NOTE, ssh::ACCEPT_NOTE), muted);
        let line = out.lines.len();
        let label = format!("{} ›", ssh::OPEN_POLICY_LABEL);
        out.lines.push(Line::from(Span::styled(label.clone(), self.link_style(Hit::At(Place::Policy)))));
        out.control(line, line, 0, panel::display_width(&label), Hit::At(Place::Policy));
    }

    /// `text`, with Copy at the right of it.
    fn copy_line(&self, out: &mut FormLines<Hit>, first: usize, text: &str, style: Style, copy: &mut usize) {
        let hit = Hit::At(Place::Copy(*copy));
        let label = if self.copied == Some(*copy) { "Copied" } else { ssh::COPY_LABEL };
        *copy += 1;
        let label_w = panel::display_width(label);
        let room = out.width.saturating_sub(label_w + 2);
        let text = panel::truncate_right(text, room);
        let x = out.width.saturating_sub(label_w);
        let gap = " ".repeat(x.saturating_sub(panel::display_width(&text)));
        let line = out.lines.len();
        let spans = vec![Span::styled(text, style), Span::raw(gap), Span::styled(label, self.link_style(hit))];
        out.lines.push(Line::from(spans));
        out.control(first, line, x, label_w, hit);
    }

    fn link_style(&self, hit: Hit) -> Style {
        let style = Style::default().fg(palette().cyan);
        match self.focus == hit {
            true => super::selected_style(true).add_modifier(Modifier::UNDERLINED),
            false => style,
        }
    }

    fn render(&mut self, f: &mut Frame, area: Rect, hits: &mut Vec<(Rect, Hit)>) {
        let width = DIALOG_W.min(area.width);
        if width < 24 || area.height < 8 {
            return;
        }
        let out = self.lines(width as usize - 4);
        let height = (out.lines.len() as u16 + 2).min(area.height);
        let x = area.x + (area.width - width) / 2;
        let rect = Rect { x, y: area.y + (area.height - height) / 2, width, height };
        let content = super::overlay_panel(f, rect, area, None);
        self.nudge = out.render_scrolled(f, content, self.focus, self.nudge, hits);
        hits.push((rect, Hit::Panel));
    }
}

/// `text` after a mark, its further lines under the text.
fn bullet(out: &mut FormLines<Hit>, mark: &str, text: &str, style: Style) {
    let indent = panel::display_width(mark) + 1;
    let lines = shelbi_app::overlay::error_log::wrap(text, out.width.saturating_sub(indent).max(1));
    for (i, line) in lines.iter().enumerate() {
        let mark = if i == 0 { format!("{mark} ") } else { " ".repeat(indent) };
        out.lines.push(Line::from(Span::styled(format!("{mark}{}", line.trim_start()), style)));
    }
}

/// A line to copy, indented as it is, its further lines under its start.
fn code(out: &mut FormLines<Hit>, indent: &str, text: &str) {
    let start = text.trim_start();
    let indent = format!("{indent}{}", &text[..text.len() - start.len()]);
    let room = out.width.saturating_sub(panel::display_width(&indent)).max(1);
    for line in shelbi_app::overlay::error_log::wrap(start, room) {
        let line = format!("{indent}{}", line.trim_start());
        out.lines.push(Line::from(Span::styled(line, Style::default().fg(palette().cyan))));
    }
}

fn setup_rows(out: &mut FormLines<Hit>, flow: &SetupFlow) {
    let p = palette();
    for row in flow.rows() {
        let color = match row.state {
            StageState::Passed => p.green,
            StageState::Running | StageState::Attention => p.yellow,
            StageState::Failed => p.red,
            StageState::Waiting | StageState::Skipped => p.muted,
        };
        let text = if row.state == StageState::Waiting { p.muted } else { p.foreground };
        out.lines.push(Line::from(vec![
            Span::styled(format!("{} ", setup::mark(row.state)), Style::default().fg(color)),
            Span::styled(panel::truncate_right(&row.text, out.width.saturating_sub(2)), Style::default().fg(text)),
        ]));
    }
}

/// The page's table, and under it what the focused machine or one that waits
/// needs said. `at` gives a machine's action, and its Open Link's.
pub(super) fn table_rows(
    rows: &mut Vec<Row>,
    table: &SshTable,
    at: impl Fn(&Machine) -> (Option<usize>, Option<usize>),
    focus: Option<usize>,
    width: usize,
) {
    let machines = table.machines();
    if machines.is_empty() {
        return;
    }
    let p = palette();
    let (plain, muted) = (Style::default().fg(p.foreground), Style::default().fg(p.muted));
    let name_w = machines.iter().map(|m| panel::display_width(&m.name)).max().unwrap_or(0).clamp(8, 20);
    const USE_W: usize = 13;
    // Two rules with a space on each side.
    let offers_w = width.saturating_sub(name_w + USE_W + 6).max(8);
    let mut drawn = Table::new(vec![
        Column::new(ssh::COLUMNS[0]).min(name_w).max(name_w),
        Column::new(ssh::COLUMNS[1]).min(8).fill(),
        Column::new(ssh::COLUMNS[2]).min(USE_W).max(USE_W),
    ]);
    for m in &machines {
        let style = match m.offers {
            Offers::Yes => plain,
            _ => muted,
        };
        let says = shelbi_app::overlay::error_log::wrap(&m.says(), offers_w);
        let says = says.iter().fold(Cell::empty(), |cell, line| cell.and(line.trim_start(), style));
        let is_dim = m.dimmed().is_some() || table.is_saving();
        let use_it = match m.control() {
            Control::None => Cell::empty(),
            control => {
                let label = match control {
                    Control::TurnOn => ssh::TURN_ON_LABEL.to_string(),
                    _ => format!("{} ▾", ssh::choice_label(m.choice)),
                };
                Cell::text(label, if is_dim { muted } else { Style::default().fg(p.cyan) })
            }
        };
        let name = Style::default().fg(p.white).add_modifier(Modifier::BOLD);
        drawn.push(vec![Cell::text(m.name.clone(), name), says, use_it]);
    }
    let focused = machines.iter().position(|m| focus.is_some() && at(m).0 == focus);
    for line in drawn.selected(focused, true).lines(width) {
        let action = line.row.and_then(|r| at(&machines[r]).0);
        rows.push(Row { action, ..Row::table(line, TABLE) });
    }
    if let Some(why) = focused.and_then(|i| machines[i].dimmed()) {
        rows.push(Row::blank());
        super::wrapped(rows, &why, width, muted);
    }
    for m in &machines {
        if let Some(why) = table.refused(&m.id) {
            rows.push(Row::blank());
            super::wrapped(rows, why, width, Style::default().fg(p.red));
        }
        if let (Some(_), (_, Some(open))) = (&m.approval, at(m)) {
            rows.push(Row::blank());
            let says = shelbi_state::tailnet::ssh::needs_approval(&m.name) + ".";
            super::wrapped(rows, &says, width, Style::default().fg(p.yellow));
            let button = Button::secondary(ssh::OPEN_LINK_LABEL).focused(focus == Some(open));
            super::button_rows(rows, &[(button, Some(open))], width, Align::Left);
        }
    }
    rows.push(Row::blank());
    super::wrapped(rows, ssh::OFF_NOTE, width, muted);
}

/// The General page has no other table.
const TABLE: u8 = 0;
