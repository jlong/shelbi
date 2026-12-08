//! Switch orchestrator provider in the TUI (`orchestrator-provider-switch`):
//! the palette's command opens this dialog over the Orchestrator view. It
//! draws [`shelbi_app::orchestrator_switch::SwitchState`], the state the
//! desktop's panel draws too, with the onboarding's Harness and Model
//! pickers (`crate::picker`).
//!
//! ```text
//! ┌ Switch orchestrator ───────────────────────────────────────────┐
//! │ Now on Claude Code · Opus                                      │
//! │ Harness   [ Codex  OpenAI                                   ▾ ]│
//! │ Model     [ GPT-5                                           ▾ ]│
//! │ The current orchestrator writes a handoff, then restarts on    │
//! │ the new provider. Workers keep running.                        │
//! │ Starting Codex…                                                │
//! │                              [ Cancel ]  [ Switch & reload ]   │
//! └────────────────────────────────────────────────────────────────┘
//! ```
//!
//! Keys: Tab / Shift+Tab and ↑ ↓ move between the controls, ← → step a
//! picker in place, Enter or Space presses a button or opens a picker, Esc
//! closes an open picker or the dialog (not while a switch runs: it can't be
//! called back). Model's "Custom model…" types a name (Enter keeps it, Esc
//! cancels). Clicks press the buttons, open the pickers and choose their
//! rows.
//!
//! The agents are read, and the switch runs, off the input loop;
//! [`SwitchDialog::poll`] folds them in, and the shell closes the dialog once
//! a switch lands (the chat reattaches to the new session by itself).

use std::sync::mpsc::{channel, Receiver, Sender, TryRecvError};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::{
    layout::Rect,
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::Paragraph,
    Frame,
};
use shelbi_app::orchestrator_switch::{
    self as model, SwitchJob, SwitchState, BODY, HARNESS_LABEL, LOADING, MODEL_LABEL, TITLE,
};
use shelbi_app::view::OrchestratorSwitchModel;
use shelbi_state::agents_config::AgentsConfig;

use crate::button::{self, Align, Button};
use crate::panel;
use crate::picker::{self, select_lines};
use crate::textbox::{self, Textbox};
use crate::theme::palette;

/// The dialog's width, border included.
pub const WIDTH: u16 = 72;

/// A control the keys stop on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Item {
    Harness,
    Model,
    Cancel,
    Switch,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Hit {
    Item(Item),
    Choice(usize),
}

/// A finished job.
enum Done {
    Loaded(Result<AgentsConfig, String>),
    Progress(String),
    Switched(Result<(), String>),
}

/// Runs the blocking read and the switch (a thread each in the app; a test
/// runs them in place).
pub(crate) trait Worker: Send + Sync {
    fn run(&self, job: Box<dyn FnOnce() + Send>);
}

struct Threads;

impl Worker for Threads {
    fn run(&self, job: Box<dyn FnOnce() + Send>) {
        let _ = std::thread::Builder::new().name("shelbi-orch-switch".into()).spawn(job);
    }
}

/// The switch itself, behind a seam so a test needn't reach a daemon.
pub(crate) type Switcher = std::sync::Arc<dyn Fn(&SwitchJob, &mut dyn FnMut(&str)) -> Result<(), String> + Send + Sync>;

/// What a key, click or poll asks of the shell.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    Stay,
    /// Cancel / Keep: close the dialog.
    Close,
    /// The switch landed: close the dialog and say so.
    Switched(String),
}

/// The dialog's state.
pub struct SwitchDialog {
    state: SwitchState,
    focus: Item,
    menu: Option<picker::Menu<Item>>,
    /// Model's name being typed (Custom model…).
    custom: Option<String>,
    worker: Box<dyn Worker>,
    switcher: Switcher,
    tx: Sender<Done>,
    rx: Receiver<Done>,
    hits: Vec<(Rect, Hit)>,
}

impl SwitchDialog {
    /// The dialog for `project`'s orchestrator, its agents read off the
    /// input loop, the switch sent to this machine's daemon.
    pub fn new(project: &str) -> SwitchDialog {
        let switcher: Switcher = std::sync::Arc::new(|job, progress| model::run(job, None, progress));
        Self::with(project, Box::new(Threads), switcher, |p| {
            AgentsConfig::load(p).map_err(|e| e.to_string())
        })
    }

    pub(crate) fn with(
        project: &str,
        worker: Box<dyn Worker>,
        switcher: Switcher,
        load: impl FnOnce(&str) -> Result<AgentsConfig, String> + Send + 'static,
    ) -> SwitchDialog {
        let (tx, rx) = channel();
        let mut state = SwitchState::new(project);
        state.open();
        let dialog = SwitchDialog {
            state,
            focus: Item::Harness,
            menu: None,
            custom: None,
            worker,
            switcher,
            tx,
            rx,
            hits: Vec::new(),
        };
        let project = project.to_string();
        let tx = dialog.tx.clone();
        dialog.worker.run(Box::new(move || {
            let _ = tx.send(Done::Loaded(load(&project)));
        }));
        dialog
    }

    /// A dialog whose agents never read and whose switch reaches nothing:
    /// what the overlay tests draw.
    #[cfg(test)]
    pub(crate) fn unread(project: &str) -> SwitchDialog {
        struct Never;
        impl Worker for Never {
            fn run(&self, _job: Box<dyn FnOnce() + Send>) {}
        }
        Self::with(project, Box::new(Never), std::sync::Arc::new(|_, _| Ok(())), |_| Err("unread".into()))
    }

    pub fn state(&self) -> &SwitchState {
        &self.state
    }

    /// Fold in the read, the switch's progress and its result.
    pub fn poll(&mut self) -> (bool, Step) {
        let mut changed = false;
        loop {
            let done = match self.rx.try_recv() {
                Ok(done) => done,
                Err(TryRecvError::Empty | TryRecvError::Disconnected) => return (changed, Step::Stay),
            };
            changed = true;
            match done {
                Done::Loaded(read) => {
                    self.state.loaded(read);
                    if !self.state.is_open() {
                        self.state.open();
                    }
                }
                Done::Progress(line) => self.state.progress(&line),
                Done::Switched(result) => {
                    let ok = result.is_ok();
                    self.state.finished(result);
                    if ok {
                        let to = shelbi_app::orchestrator_switch::chip_label(
                            self.state.runner(),
                            self.state.model_choice(),
                        );
                        return (true, Step::Switched(format!("Orchestrator restarted on {to}.")));
                    }
                    self.reload();
                    self.focus = Item::Cancel;
                }
            }
        }
    }

    /// Read the agents again (after a failed switch: the daemon put the
    /// previous runner back).
    fn reload(&self) {
        let project = self.state.project().to_string();
        let tx = self.tx.clone();
        self.worker.run(Box::new(move || {
            let _ = tx.send(Done::Loaded(AgentsConfig::load(&project).map_err(|e| e.to_string())));
        }));
    }

    fn items(&self) -> Vec<Item> {
        let mut items = vec![Item::Harness];
        if self.state.model().model_enabled {
            items.push(Item::Model);
        }
        items.extend([Item::Cancel, Item::Switch]);
        items
    }

    fn step_focus(&mut self, forward: bool) {
        let items = self.items();
        let at = items.iter().position(|i| *i == self.focus).unwrap_or(0);
        let n = items.len();
        self.focus = items[if forward { (at + 1) % n } else { (at + n - 1) % n }];
    }

    fn press(&mut self, item: Item) -> Step {
        self.focus = item;
        match item {
            Item::Harness | Item::Model => {
                self.open_menu(item);
                Step::Stay
            }
            Item::Cancel => {
                if self.state.busy() {
                    return Step::Stay;
                }
                self.state.close();
                Step::Close
            }
            Item::Switch => {
                if let Some(job) = self.state.begin() {
                    let tx = self.tx.clone();
                    let switcher = self.switcher.clone();
                    self.worker.run(Box::new(move || {
                        let progress_tx = tx.clone();
                        let result = switcher(&job, &mut |line| {
                            let _ = progress_tx.send(Done::Progress(line.to_string()));
                        });
                        let _ = tx.send(Done::Switched(result));
                    }));
                }
                Step::Stay
            }
        }
    }

    fn choices(&self, item: Item) -> (Vec<String>, Option<usize>) {
        let m = self.state.model();
        match item {
            Item::Harness => picker::harness_labels(&m.harnesses),
            Item::Model => picker::model_labels(&m.models),
            _ => (Vec::new(), None),
        }
    }

    fn open_menu(&mut self, item: Item) {
        let m = self.state.model();
        if m.busy || m.loading || (item == Item::Model && !m.model_enabled) {
            return;
        }
        if self.menu.is_some_and(|menu| menu.item == item) {
            self.menu = None;
            return;
        }
        let (labels, chosen) = self.choices(item);
        if !labels.is_empty() {
            self.menu = Some(picker::Menu { item, selected: chosen.unwrap_or(0) });
        }
    }

    fn choose(&mut self, item: Item, index: usize) {
        self.menu = None;
        let m = self.state.model();
        match item {
            Item::Harness => {
                if let Some(h) = m.harnesses.get(index) {
                    self.state.select_runner(h.kind);
                }
            }
            Item::Model => match m.models.get(index) {
                Some(o) => self.state.select_model(o.model.as_deref()),
                None => self.custom = Some(self.state.model_choice().unwrap_or_default().to_string()),
            },
            _ => {}
        }
    }

    fn cycle(&mut self, item: Item, forward: bool) {
        let (labels, chosen) = self.choices(item);
        let n = if item == Item::Model { labels.len().saturating_sub(1) } else { labels.len() };
        let m = self.state.model();
        if n == 0 || m.busy || m.loading || (item == Item::Model && !m.model_enabled) {
            return;
        }
        let at = chosen.unwrap_or(0);
        let next = if forward { (at + 1).min(n - 1) } else { at.saturating_sub(1) };
        self.choose(item, next);
    }

    pub fn paste(&mut self, text: &str) -> bool {
        match self.custom.as_mut() {
            Some(custom) => {
                custom.push_str(&text.replace(['\n', '\r'], " "));
                true
            }
            None => false,
        }
    }

    pub fn handle_key(&mut self, k: KeyEvent) -> Step {
        if let Some(custom) = self.custom.as_mut() {
            match k.code {
                KeyCode::Enter => {
                    let text = std::mem::take(custom);
                    self.custom = None;
                    self.state.select_model(Some(&text));
                }
                KeyCode::Esc => self.custom = None,
                KeyCode::Backspace => {
                    custom.pop();
                }
                KeyCode::Char(c) if !k.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) => custom.push(c),
                _ => {}
            }
            return Step::Stay;
        }
        if let Some(menu) = self.menu {
            let n = self.choices(menu.item).0.len().max(1);
            match k.code {
                KeyCode::Esc => self.menu = None,
                KeyCode::Up | KeyCode::BackTab => {
                    self.menu = Some(picker::Menu { selected: (menu.selected + n - 1) % n, ..menu })
                }
                KeyCode::Down | KeyCode::Tab => {
                    self.menu = Some(picker::Menu { selected: (menu.selected + 1) % n, ..menu })
                }
                KeyCode::Enter | KeyCode::Char(' ') => self.choose(menu.item, menu.selected),
                _ => {}
            }
            return Step::Stay;
        }
        if !self.items().contains(&self.focus) {
            self.focus = Item::Harness;
        }
        match k.code {
            KeyCode::Tab | KeyCode::Down => self.step_focus(true),
            KeyCode::BackTab | KeyCode::Up => self.step_focus(false),
            KeyCode::Left | KeyCode::Right if matches!(self.focus, Item::Harness | Item::Model) => {
                self.cycle(self.focus, k.code == KeyCode::Right)
            }
            KeyCode::Left => self.step_focus(false),
            KeyCode::Right => self.step_focus(true),
            KeyCode::Esc => return self.press(Item::Cancel),
            KeyCode::Enter | KeyCode::Char(' ') => return self.press(self.focus),
            _ => {}
        }
        Step::Stay
    }

    pub fn handle_mouse(&mut self, m: MouseEvent) -> Step {
        if m.kind != MouseEventKind::Down(MouseButton::Left) {
            return Step::Stay;
        }
        let hit = self.hits.iter().rev().find(|(r, _)| panel::in_rect(*r, m.column, m.row)).map(|h| h.1);
        match hit {
            Some(Hit::Choice(i)) => {
                if let Some(menu) = self.menu {
                    self.choose(menu.item, i);
                }
                Step::Stay
            }
            Some(Hit::Item(item)) => {
                if self.menu.is_some_and(|menu| menu.item != item) {
                    self.menu = None;
                }
                self.custom = None;
                self.press(item)
            }
            None => {
                self.menu = None;
                Step::Stay
            }
        }
    }

    // -----------------------------------------------------------------------
    // Drawing

    /// Centered over `area`, as tall as its rows.
    pub fn rect(&self, area: Rect) -> Rect {
        let w = super::dialog_content(Rect { width: WIDTH, height: 10, ..area }).width as usize;
        let rows = self.rows(&self.state.model(), w).0.len() as u16;
        super::centered_rect(area, WIDTH, rows + 2)
    }

    /// The dialog's rows at `w` columns (each with what a click on it hits),
    /// and the row its buttons start on.
    fn rows(&self, m: &OrchestratorSwitchModel, w: usize) -> (Vec<(Line<'static>, Option<Hit>)>, usize, usize, usize) {
        let mut rows: Vec<(Line<'static>, Option<Hit>)> = Vec::new();
        let now = match &m.chip {
            Some(chip) => format!("Now on {chip}"),
            None => LOADING.to_string(),
        };
        rows.push((Line::from(Span::styled(now, Style::default().fg(palette().muted))), None));
        rows.push((Line::default(), None));

        let harness = m.harnesses.iter().find(|h| h.selected).filter(|_| !m.loading);
        let (label, provider) = harness.map_or((LOADING.to_string(), None), |h| (h.label.clone(), h.provider.clone()));
        rows.push((textbox::label(HARNESS_LABEL, self.focus == Item::Harness, false, w), None));
        let harness_at = rows.len();
        for line in select_lines(&label, provider.as_deref(), self.focus == Item::Harness, m.loading || m.busy, w) {
            rows.push((line, Some(Hit::Item(Item::Harness))));
        }
        rows.push((Line::default(), None));

        let focused = self.focus == Item::Model;
        rows.push((textbox::label(MODEL_LABEL, focused, !m.model_enabled, w), None));
        let model_at = rows.len();
        match &self.custom {
            Some(text) => {
                for line in Textbox::new(text).caret_at_end().placeholder("Model name").focused(true).lines(w) {
                    rows.push((line, Some(Hit::Item(Item::Model))));
                }
            }
            None => {
                let shown = if m.loading { LOADING.to_string() } else { m.model_label.clone() };
                for line in select_lines(&shown, None, focused, !m.model_enabled, w) {
                    rows.push((line, m.model_enabled.then_some(Hit::Item(Item::Model))));
                }
            }
        }
        if let Some(note) = &m.model_note {
            for line in wrap(note, w) {
                rows.push((Line::from(Span::styled(line, Style::default().fg(palette().muted))), None));
            }
        }
        rows.push((Line::default(), None));
        for line in wrap(BODY, w) {
            rows.push((Line::from(Span::styled(line, Style::default().fg(palette().foreground))), None));
        }
        if let Some(progress) = &m.progress {
            rows.push((Line::default(), None));
            rows.push((
                Line::from(Span::styled(progress.clone(), Style::default().fg(palette().cyan).add_modifier(Modifier::BOLD))),
                None,
            ));
        }
        if let Some(error) = &m.error {
            rows.push((Line::default(), None));
            for line in wrap(error, w) {
                rows.push((Line::from(Span::styled(line, Style::default().fg(palette().red))), None));
            }
        }
        rows.push((Line::default(), None));
        let buttons_at = rows.len();
        let (lines, _) = button::row(&self.buttons(m), w, Align::Right);
        for line in lines {
            rows.push((line, None));
        }
        (rows, harness_at, model_at, buttons_at)
    }

    fn buttons<'a>(&self, m: &'a OrchestratorSwitchModel) -> [Button<'a>; 2] {
        [
            Button::secondary(&m.cancel_label).focused(self.focus == Item::Cancel).enabled(!m.busy),
            Button::primary(&m.switch_label).focused(self.focus == Item::Switch).enabled(m.can_switch),
        ]
    }

    pub fn render(&mut self, f: &mut Frame, rect: Rect) {
        self.hits.clear();
        let inner = super::dialog_frame(f.buffer_mut(), rect, None, Some(TITLE));
        if inner.width < 8 || inner.height < 3 {
            return;
        }
        let m = self.state.model();
        let w = inner.width as usize;
        let (rows, harness_at, model_at, buttons_at) = self.rows(&m, w);
        for (i, (line, hit)) in rows.into_iter().enumerate() {
            let y = inner.y + i as u16;
            if y >= inner.bottom() {
                break;
            }
            let row = Rect { y, height: 1, ..inner };
            f.render_widget(Paragraph::new(line), row);
            if let Some(hit) = hit {
                self.hits.push((row, hit));
            }
        }
        let (_, at) = button::row(&self.buttons(&m), w, Align::Right);
        for ((x, bw), item) in at.into_iter().zip([Item::Cancel, Item::Switch]) {
            self.hits.push((
                Rect { x: inner.x + x, y: inner.y + buttons_at as u16, width: bw, height: 3 }.intersection(inner),
                Hit::Item(item),
            ));
        }
        if let Some(menu) = self.menu {
            let below = if menu.item == Item::Harness { harness_at } else { model_at } + 3;
            let (labels, chosen) = self.choices(menu.item);
            let at = Rect { y: inner.y + below as u16, height: 1, ..inner };
            let full = f.area();
            for (row, i) in picker::render_menu(f, full, at, &labels, chosen, menu.selected) {
                self.hits.push((row, Hit::Choice(i)));
            }
        }
    }
}

/// `text` word-wrapped to `w` columns.
fn wrap(text: &str, w: usize) -> Vec<String> {
    let w = w.max(1);
    let mut out = Vec::new();
    let mut line = String::new();
    for word in text.split_whitespace() {
        let need = if line.is_empty() { 0 } else { 1 } + panel::display_width(word);
        if !line.is_empty() && panel::display_width(&line) + need > w {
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

#[cfg(test)]
#[path = "orchestrator_switch_tests.rs"]
mod tests;
