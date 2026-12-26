//! Connect to Remote Session in the TUI, in two steps (the far TUI it opens
//! shows one project, so the user picks it): the dialogs' bordered panel
//! ([`crate::overlay::dialog_frame`]), opened from the launch screen's Connect
//! to remote and from the palette.
//!
//! [`ConnectFlow`] (shared with the desktop) holds the steps and decides
//! what a press does; this draws it, keeps the keyboard, types into the
//! host field, and runs the two blocking calls (find the host's sessions,
//! connect to one) off the UI thread ([`ConnectDialog::poll`]).
//!
//! ```text
//!  ┌──────────────────────────────────────────────────────────────┐
//!  │                                                              │
//!  │ Connect to Remote Session                                    │
//!  │ Connect to Shelbi running on another machine.                │
//!  │                                                              │
//!  │ SSH host                                                     │
//!  │ ▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄ │
//!  │  devbox█                                                     │
//!  │ ▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀ │
//!  │ Use an SSH alias or user@hostname. Your existing SSH keys    │
//!  │ and configuration are used.                                  │
//!  │                                                              │
//!  │                             ▄▄▄▄▄▄▄▄▄▄ ▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄ │
//!  │                               Cancel     Find Sessions       │
//!  │                             ▀▀▀▀▀▀▀▀▀▀ ▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀ │
//!  └──────────────────────────────────────────────────────────────┘
//! ```
//!
//! The Choose session step swaps the field for "✓ Connected as <user>" with
//! Change Host beside it, then the host's sessions (the launch screen's
//! rows, [`super::rows`]), and Connect for Find Sessions. A refusal or a
//! failed call is said in red under the field or the list.
//!
//! Keys: Tab / ⇧Tab walk the controls and never leave the dialog; ↑/↓ move
//! between sessions; Return presses (in the field, Find Sessions; on a
//! session, its Connect); Esc cancels. A click works on every control, a
//! session's body picks it and its Connect connects.
//!
//! A host whose Shelbi isn't running says so under the list, and the
//! primary button becomes Start Shelbi: it starts the host's daemon (only
//! then), and connects once it's up.
//!
//! A host with no Shelbi, or an older copy Shelbi manages there, makes the
//! primary button Install Shelbi or Update Shelbi. The panel then shows the
//! setup's checklist and its buttons, and searches the host again once it's
//! done. Esc stops a setup that's running, then goes back to the host.
//!
//! On the host step, Ctrl+T lists the tailnet's machines to fill the host in
//! from ([`crate::tailnet_picker`]), for someone who uses Tailscale.

use std::sync::mpsc::{Receiver, TryRecvError};
use std::sync::Arc;
use std::time::Instant;

use chrono::Utc;
use crossterm::event::{KeyEvent, MouseButton, MouseEvent, MouseEventKind};
use ratatui::{
    layout::Rect,
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::Clear,
    Frame,
};
use shelbi_app::launch::connect::{ConnectFlow, Next, Opens, Stage};
use shelbi_app::launch::remote::{self, RemoteError};
use shelbi_app::launch::setup::{self, HostInstaller, HostSetup, SetupPress};
use shelbi_app::launch::{connect_remote, LaunchError, RecentRemotes, RemoteConnector, RemoteSession};
use shelbi_app::settings::machine_check::StageState;
use shelbi_app::text_area::TextArea;
use shelbi_state::keymap::{Key, KeyChord, Mods};

use super::rows::{self, Item, Lit};
use crate::button::{self, Align, Button};
use crate::modal_form::{Control, FormLines};
use crate::overlay::{centered_rect, dialog_frame, DIALOG_PAD_X};
use crate::panel;
use crate::tailnet_picker::{self, TailnetPicker, Took};
use crate::textbox::Textbox;
use crate::theme::palette;

/// The panel's width (the desktop's 580pt), less on a narrower terminal.
pub const PANEL_W: u16 = 66;
/// The columns between the panel's edge and its content.
const PAD_X: u16 = 1 + DIALOG_PAD_X;

/// What has the keyboard.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Focus {
    Host,
    ChangeHost,
    Session(usize),
    Cancel,
    Primary,
    /// One of the checklist's buttons.
    Setup(SetupPress),
}

/// What a click lands on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Hit {
    Control(Focus),
    /// A session's Connect.
    Connect(usize),
    Tailnet(tailnet_picker::Row),
}

/// What the dialog's host does next.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConnectStep {
    Stay,
    /// Cancelled.
    Close,
    /// Connected to this session (and remembered it): close.
    Connected(RemoteSession),
}

enum Job {
    Find(String, Receiver<Result<(String, Vec<RemoteSession>), RemoteError>>),
    Connect(Receiver<Result<RemoteSession, LaunchError>>),
    Start(Receiver<Result<(), RemoteError>>),
}

/// The open dialog.
pub struct ConnectDialog {
    flow: ConnectFlow,
    host: TextArea,
    focus: Focus,
    hover: Option<Hit>,
    hits: Vec<(Rect, Hit)>,
    job: Option<Job>,
    remote: Arc<dyn RemoteConnector>,
    recents: RecentRemotes,
    installer: Arc<dyn HostInstaller>,
    /// The setup the checklist shows, and its revision as last drawn.
    setup: Option<(HostSetup, u64)>,
    emoji: bool,
    tailnet: TailnetPicker,
}

impl ConnectDialog {
    /// The Host step, the field empty and typed in.
    pub fn new(remote: Arc<dyn RemoteConnector>, recents: RecentRemotes, emoji: bool) -> Self {
        ConnectDialog {
            // The far TUI opens one project: the user picks it.
            flow: ConnectFlow::new(Opens::Project),
            host: TextArea::default(),
            focus: Focus::Host,
            hover: None,
            hits: Vec::new(),
            job: None,
            remote,
            recents,
            installer: super::host_installer(),
            setup: None,
            emoji,
            // It connects from this computer, so no project.
            tailnet: TailnetPicker::new(tailnet_picker::live_peers(None)),
        }
    }

    /// The dialog for a connect to `host` that failed with `error`, its fix
    /// offered (a recent session whose host has no Shelbi any more).
    pub fn for_failure(mut self, host: &str, error: &RemoteError) -> Self {
        self.flow = ConnectFlow::new(Opens::Project).with_failure(host, error);
        self.host.insert_str(host);
        if self.flow.offers_setup().is_some() {
            self.focus = Focus::Primary;
        }
        self
    }

    #[cfg(test)]
    pub fn set_installer(&mut self, installer: Arc<dyn HostInstaller>) {
        self.installer = installer;
    }

    /// The running setup, for a test to look at.
    #[cfg(test)]
    pub fn setup(&self) -> Option<&HostSetup> {
        self.setup.as_ref().map(|(s, _)| s)
    }

    /// Offer the machines `reader` gives instead.
    #[cfg(test)]
    pub(crate) fn with_peers(mut self, reader: tailnet_picker::PeersReader) -> Self {
        self.tailnet = TailnetPicker::new(reader);
        self
    }

    pub fn flow(&self) -> &ConnectFlow {
        &self.flow
    }

    pub fn focus(&self) -> Focus {
        self.focus
    }

    /// The step's controls in Tab order.
    fn order(&self) -> Vec<Focus> {
        match self.flow.stage() {
            Stage::Host => vec![Focus::Host, Focus::Cancel, Focus::Primary],
            Stage::Choose => {
                let mut out = vec![Focus::ChangeHost];
                out.extend((0..self.flow.sessions().len()).map(Focus::Session));
                out.extend([Focus::Cancel, Focus::Primary]);
                out
            }
            Stage::Setup => {
                let flow = self.setup.as_ref().map(|(s, _)| s.flow());
                let back = flow.as_ref().is_none_or(|f| !f.running()).then_some(Focus::ChangeHost);
                let buttons = flow.map(|f| f.buttons()).unwrap_or_default();
                back.into_iter().chain(buttons.iter().map(|b| Focus::Setup(b.press))).collect()
            }
        }
    }

    fn set_focus(&mut self, focus: Focus) {
        if let Focus::Session(i) = focus {
            self.flow.select(i);
        }
        self.focus = focus;
    }

    fn step_focus(&mut self, forward: bool) {
        let order = self.order();
        let n = order.len();
        if n == 0 {
            return;
        }
        let at = order.iter().position(|f| *f == self.focus).unwrap_or(0);
        self.set_focus(order[if forward { (at + 1) % n } else { (at + n - 1) % n }]);
    }

    /// A key press.
    pub fn handle_key(&mut self, ev: KeyEvent) -> ConnectStep {
        if self.takes_host() {
            let took = self.tailnet.key(ev);
            if self.tailnet_took(took) {
                return ConnectStep::Stay;
            }
        }
        match crate::keymap::chord_from_event(ev) {
            Some(chord) => self.key(chord),
            None => ConnectStep::Stay,
        }
    }

    /// Whether the host field shows and can be changed.
    fn takes_host(&self) -> bool {
        self.flow.stage() == Stage::Host && self.flow.busy().is_none()
    }

    /// Carry out what the tailnet list did. `false` when it was the dialog's.
    fn tailnet_took(&mut self, took: Took) -> bool {
        match took {
            Took::Pass => return false,
            Took::Moved => {}
            Took::Picked(peer) => {
                self.host = TextArea::default();
                self.host.insert_str(&peer.host);
                self.flow.set_host(&peer.host);
            }
        }
        self.focus = Focus::Host;
        true
    }

    pub fn key(&mut self, chord: KeyChord) -> ConnectStep {
        let bare = chord.mods.is_empty();
        let in_field = self.focus == Focus::Host && self.flow.busy().is_none();
        match chord.code {
            Key::Esc if bare => match &self.setup {
                Some((setup, _)) if setup.flow().running() => {
                    setup.cancel();
                    ConnectStep::Stay
                }
                Some(_) => self.press(Focus::ChangeHost),
                None => ConnectStep::Close,
            },
            Key::Tab if bare => {
                self.step_focus(true);
                ConnectStep::Stay
            }
            Key::BackTab => {
                self.step_focus(false);
                ConnectStep::Stay
            }
            Key::Tab if chord.mods == Mods::SHIFT => {
                self.step_focus(false);
                ConnectStep::Stay
            }
            Key::Enter if bare => self.press(self.focus),
            Key::Char(' ') if bare && !in_field => self.press(self.focus),
            Key::Up | Key::Down if bare => {
                if let Focus::Session(i) = self.focus {
                    let n = self.flow.sessions().len();
                    let to = if chord.code == Key::Down { (i + 1).min(n.saturating_sub(1)) } else { i.saturating_sub(1) };
                    self.set_focus(Focus::Session(to));
                }
                ConnectStep::Stay
            }
            _ => {
                if in_field && self.host.edit(chord, true, 1) {
                    self.flow.set_host(&self.host.text());
                }
                ConnectStep::Stay
            }
        }
    }

    /// Bracketed paste into the host field. `false` when it isn't typed in.
    pub fn paste(&mut self, text: &str) -> bool {
        if self.focus != Focus::Host || self.flow.busy().is_some() {
            return false;
        }
        self.tailnet.close();
        self.host.insert_str(&text.replace(['\r', '\n'], ""));
        self.flow.set_host(&self.host.text());
        true
    }

    /// Press `focus`'s control.
    fn press(&mut self, focus: Focus) -> ConnectStep {
        match focus {
            Focus::Cancel => return ConnectStep::Close,
            Focus::Setup(press) => {
                if let Some(text) = self.setup.as_ref().and_then(|(s, _)| s.press(press)) {
                    crate::shell::copy_to_clipboard(&text);
                }
            }
            Focus::ChangeHost if self.flow.stage() == Stage::Setup => {
                // Dropped whatever it's doing: nothing runs once this shows.
                self.setup = None;
                self.flow.leave_setup();
                self.focus = Focus::Host;
            }
            Focus::Primary if self.flow.offers_setup().is_some() => self.set_up(),
            Focus::ChangeHost => {
                self.flow.change_host();
                if self.flow.stage() == Stage::Host {
                    self.focus = Focus::Host;
                }
            }
            Focus::Primary if self.flow.offers_start() => self.start(),
            Focus::Host | Focus::Primary if self.flow.stage() == Stage::Host => self.find(),
            Focus::Primary => self.connect(None),
            Focus::Session(i) => self.connect(Some(i)),
            Focus::Host => {}
        }
        ConnectStep::Stay
    }

    fn find(&mut self) {
        if let Some(host) = self.flow.find() {
            self.spawn_find(host);
        }
    }

    /// Install Shelbi or Update Shelbi was pressed: the only way one starts.
    fn set_up(&mut self) {
        let Some((host, kind)) = self.flow.begin_setup() else {
            return;
        };
        // The run loop polls: nothing to wake.
        let changed: setup::Changed = Arc::new(|| {});
        let run = HostSetup::start(self.installer.clone(), &host, kind, setup::spawn_thread(), changed);
        self.setup = Some((run, 0));
        self.focus = Focus::Setup(SetupPress::Cancel);
    }

    /// What the setup did since the last poll. Once it's done, the host is
    /// searched again.
    fn poll_setup(&mut self) -> Option<ConnectStep> {
        let (setup, drawn) = self.setup.as_mut()?;
        setup.tick(Instant::now());
        let revision = setup.revision();
        if revision == *drawn {
            return None;
        }
        *drawn = revision;
        let flow = setup.flow();
        if *flow.phase() == setup::Phase::Done {
            self.setup = None;
            self.focus = Focus::Host;
            if let Some(host) = self.flow.setup_done(flow.host()) {
                self.spawn_find(host);
            }
        } else if !self.order().contains(&self.focus) {
            // The buttons changed: the main one takes the keyboard.
            self.focus = self.order().last().copied().unwrap_or(Focus::ChangeHost);
        }
        Some(ConnectStep::Stay)
    }

    fn spawn_find(&mut self, host: String) {
        let (tx, rx) = std::sync::mpsc::channel();
        let remote = self.remote.clone();
        let searched = host.clone();
        let spawned = std::thread::Builder::new().name("shelbi-find-sessions".into()).spawn(move || {
            shelbi_orchestrator::tailscale_ssh::settle_before_connecting(&searched);
            let _ = tx.send(remote.find_sessions(&searched));
        });
        match spawned {
            Ok(_) => self.job = Some(Job::Find(host, rx)),
            Err(e) => self.flow.found(&host, Err(RemoteError::Failed(e.to_string()))),
        }
    }

    fn connect(&mut self, index: Option<usize>) {
        let Some(session) = self.flow.connect(index) else {
            return;
        };
        self.spawn_connect(session);
    }

    /// Start Shelbi on the host a connect found it stopped on (the user
    /// pressed Start Shelbi), then connect.
    fn start(&mut self) {
        let Some(host) = self.flow.start() else {
            return;
        };
        let (tx, rx) = std::sync::mpsc::channel();
        let remote = self.remote.clone();
        let spawned = std::thread::Builder::new().name("shelbi-start-remote".into()).spawn(move || {
            let _ = tx.send(remote.start_daemon(&host));
        });
        match spawned {
            Ok(_) => self.job = Some(Job::Start(rx)),
            Err(e) => {
                self.flow.started(Err(RemoteError::Failed(e.to_string())));
            }
        }
    }

    fn spawn_connect(&mut self, session: RemoteSession) {
        let (tx, rx) = std::sync::mpsc::channel();
        let (remote, recents) = (self.remote.clone(), self.recents.clone());
        let spawned = std::thread::Builder::new().name("shelbi-connect".into()).spawn(move || {
            let _ = tx.send(connect_remote(session, remote.as_ref(), &recents));
        });
        match spawned {
            Ok(_) => self.job = Some(Job::Connect(rx)),
            Err(e) => {
                self.flow.connected(Err(LaunchError::Remote(RemoteError::Failed(e.to_string()))));
            }
        }
    }

    /// A finished call's answer: `Some` when one came back (redraw), with
    /// [`ConnectStep::Connected`] when the connection was made.
    pub fn poll(&mut self) -> Option<ConnectStep> {
        let listed = self.takes_host() && self.tailnet.poll(Instant::now());
        self.poll_job().or(listed.then_some(ConnectStep::Stay))
    }

    fn poll_job(&mut self) -> Option<ConnectStep> {
        if self.setup.is_some() {
            return self.poll_setup();
        }
        let gone = || "stopped unexpectedly".to_string();
        match self.job.as_ref()? {
            Job::Find(host, rx) => {
                let result = match rx.try_recv() {
                    Ok(r) => r,
                    Err(TryRecvError::Empty) => return None,
                    Err(TryRecvError::Disconnected) => Err(RemoteError::Failed(gone())),
                };
                let host = host.clone();
                self.job = None;
                self.flow.found(&host, result);
                if self.flow.stage() == Stage::Choose {
                    self.set_focus(Focus::Session(0));
                } else if self.flow.offers_setup().is_some() {
                    self.focus = Focus::Primary;
                }
                Some(ConnectStep::Stay)
            }
            Job::Start(rx) => {
                let result = match rx.try_recv() {
                    Ok(r) => r,
                    Err(TryRecvError::Empty) => return None,
                    Err(TryRecvError::Disconnected) => Err(RemoteError::Failed(gone())),
                };
                self.job = None;
                match self.flow.started(result) {
                    Some(Next::Find(host)) => self.spawn_find(host),
                    Some(Next::Project(session) | Next::Machine { session, .. }) => self.spawn_connect(session),
                    None => {}
                }
                Some(ConnectStep::Stay)
            }
            Job::Connect(rx) => {
                let result = match rx.try_recv() {
                    Ok(r) => r,
                    Err(TryRecvError::Empty) => return None,
                    Err(TryRecvError::Disconnected) => Err(LaunchError::Remote(RemoteError::Failed(gone()))),
                };
                self.job = None;
                let session = result.as_ref().ok().cloned();
                Some(match (self.flow.connected(result), session) {
                    (true, Some(session)) => ConnectStep::Connected(session),
                    _ => ConnectStep::Stay,
                })
            }
        }
    }

    /// A mouse event (screen cells).
    pub fn handle_mouse(&mut self, m: MouseEvent) -> ConnectStep {
        let at = self.hits.iter().rev().find(|(r, _)| panel::in_rect(*r, m.column, m.row)).map(|(_, h)| *h);
        match m.kind {
            MouseEventKind::Moved | MouseEventKind::Drag(_) => {
                self.hover = at;
                ConnectStep::Stay
            }
            MouseEventKind::Down(MouseButton::Left) => match at {
                Some(Hit::Tailnet(row)) => {
                    let took = self.tailnet.click(row);
                    self.tailnet_took(took);
                    ConnectStep::Stay
                }
                _ if self.tailnet.is_open() => {
                    self.tailnet.close();
                    ConnectStep::Stay
                }
                Some(Hit::Control(f @ (Focus::Host | Focus::Session(_)))) => {
                    self.set_focus(f);
                    ConnectStep::Stay
                }
                Some(Hit::Control(f)) => {
                    self.focus = f;
                    self.press(f)
                }
                Some(Hit::Connect(i)) => {
                    self.set_focus(Focus::Session(i));
                    self.press(Focus::Session(i))
                }
                None => ConnectStep::Stay,
            },
            _ => ConnectStep::Stay,
        }
    }

    /// The panel's rect in `area`: centered, as tall as its content, never
    /// taller than `area`.
    pub fn rect(&self, area: Rect) -> Rect {
        let width = PANEL_W.min(area.width.saturating_sub(2)).max(1);
        let lines = self.lines(content_width(width) as usize).lines.len() as u16;
        centered_rect(area, width, lines + 4)
    }

    /// Draw the panel into `rect` ([`Self::rect`]'s).
    pub fn render(&mut self, f: &mut Frame, rect: Rect) {
        self.hits.clear();
        f.render_widget(Clear, rect);
        if rect.width < 8 || rect.height < 4 {
            return;
        }
        dialog_frame(f.buffer_mut(), rect, Some(palette().dialog), None);
        let pad = u16::from(rect.height >= 8);
        let content = Rect {
            x: rect.x + PAD_X,
            y: rect.y + 1 + pad,
            width: content_width(rect.width),
            height: rect.height - 2 - 2 * pad,
        };
        let out = self.lines(content.width as usize);
        let focus = self.tailnet.focus().map_or(Hit::Control(self.focus), Hit::Tailnet);
        out.render(f, content, focus, &mut self.hits);
    }

    fn lines(&self, width: usize) -> FormLines<Hit> {
        let mut out = FormLines::new(width).with_rest(palette().dialog_control);
        out.heading(remote::DIALOG_TITLE, &self.flow.intro());
        match self.flow.stage() {
            Stage::Host => self.host_step(&mut out),
            Stage::Choose => self.choose_step(&mut out),
            Stage::Setup => {
                self.setup_step(&mut out);
                return out;
            }
        }
        if let Some(kind) = self.flow.offers_setup() {
            out.text(&kind.note(self.flow.host()), Style::default().fg(palette().muted));
        }
        out.footer();
        out.blank();
        let busy = self.flow.busy().is_some();
        let hovered = |f: Focus| self.hover == Some(Hit::Control(f));
        let cancel = Button::secondary(remote::CANCEL_LABEL)
            .focused(self.focus == Focus::Cancel)
            .hovered(hovered(Focus::Cancel));
        let primary = Button::primary(self.flow.primary_label())
            .focused(self.focus == Focus::Primary && !busy)
            .hovered(hovered(Focus::Primary))
            .enabled(!busy);
        out.buttons(&[(cancel, Hit::Control(Focus::Cancel)), (primary, Hit::Control(Focus::Primary))], Align::Right);
        out
    }

    /// The checklist, what it ended with, and its buttons.
    fn setup_step(&self, out: &mut FormLines<Hit>) {
        let Some((setup, _)) = &self.setup else {
            return;
        };
        let p = palette();
        let flow = setup.flow();
        out.lines.push(Line::from(Span::styled(
            flow.title(),
            Style::default().fg(p.foreground).add_modifier(Modifier::BOLD),
        )));
        out.blank();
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
        if let Some(message) = flow.message() {
            out.blank();
            out.text(&message, Style::default().fg(if flow.failed() { p.red } else { p.muted }));
        }
        out.footer();
        out.blank();
        let lit = |focus: Focus| (self.focus == focus, self.hover == Some(Hit::Control(focus)));
        let mut buttons = Vec::new();
        if !flow.running() {
            let (focused, hovered) = lit(Focus::ChangeHost);
            let back = Button::secondary(remote::CHANGE_HOST_LABEL).focused(focused).hovered(hovered);
            buttons.push((back, Hit::Control(Focus::ChangeHost)));
        }
        for b in flow.buttons() {
            let focus = Focus::Setup(b.press);
            let button = match b.press {
                SetupPress::Cancel | SetupPress::CopyDetails => Button::secondary(b.label),
                SetupPress::TryAgain | SetupPress::Restart => Button::primary(b.label),
            };
            let (focused, hovered) = lit(focus);
            buttons.push((button.focused(focused).hovered(hovered).enabled(b.enabled), Hit::Control(focus)));
        }
        out.buttons(&buttons, Align::Right);
    }

    fn host_step(&self, out: &mut FormLines<Hit>) {
        let p = palette();
        let focused = self.focus == Focus::Host;
        let busy = self.flow.busy().is_some();
        let text = self.flow.host();
        let field = Textbox::new(text)
            .focused(focused)
            .disabled(busy)
            .invalid(self.flow.error().is_some());
        let field = if focused && !busy { field.caret(Some(self.host.cursor().1)) } else { field };
        let under = match self.flow.error() {
            Some(error) => vec![(error, Style::default().fg(p.red))],
            None => vec![(remote::HOST_HINT, Style::default().fg(p.muted))],
        };
        out.field(remote::HOST_LABEL, field, focused, busy, &under, Hit::Control(Focus::Host));
        if !busy {
            self.tailnet.lines(out, Utc::now(), Hit::Tailnet);
        }
    }

    fn choose_step(&self, out: &mut FormLines<Hit>) {
        let p = palette();
        let width = out.width;
        // "✓ Connected as jlong", Change Host at the right.
        let change = Button::secondary(remote::CHANGE_HOST_LABEL)
            .focused(self.focus == Focus::ChangeHost)
            .hovered(self.hover == Some(Hit::Control(Focus::ChangeHost)))
            .enabled(self.flow.busy().is_none());
        let as_user = self.flow.connected_as().unwrap_or_default();
        let left = [
            Line::raw(""),
            Line::from(vec![
                Span::styled("✓ ", Style::default().fg(p.green).add_modifier(Modifier::BOLD)),
                Span::styled(
                    panel::truncate_right(&as_user, width.saturating_sub(change.width() + 4)),
                    Style::default().fg(p.foreground),
                ),
            ]),
            Line::raw(""),
        ];
        let (right, _) = button::row(&[change], change.width(), Align::Left);
        let first = out.lines.len();
        out.lines.extend(button::beside(left, right, width, change.width()));
        let x = width.saturating_sub(change.width());
        out.controls.push(Control {
            first,
            end: first + button::BUTTON_H,
            line: first,
            x: x as u16,
            w: change.width() as u16,
            h: button::BUTTON_H as u16,
            hit: Hit::Control(Focus::ChangeHost),
        });
        out.blank();

        let sessions = self.flow.sessions();
        let addresses: Vec<String> = sessions.iter().map(RemoteSession::address).collect();
        let items: Vec<Item> = sessions
            .iter()
            .zip(&addresses)
            .map(|(s, a)| Item { title: s.display_label(), detail: a, action: Some(remote::CONNECT_LABEL) })
            .collect();
        let lit = Lit {
            focused: match self.focus {
                Focus::Session(i) => Some(i),
                _ => None,
            },
            hovered: match self.hover {
                Some(Hit::Control(Focus::Session(i)) | Hit::Connect(i)) => Some(i),
                _ => None,
            },
            action_hovered: match self.hover {
                Some(Hit::Connect(i)) => Some(i),
                _ => None,
            },
        };
        let (lines, places) = rows::lines(&items, lit, width, self.emoji);
        let base = out.lines.len();
        out.lines.extend(lines);
        for (i, place) in places.iter().enumerate() {
            let line = base + place.line;
            out.controls.push(Control {
                first: line - 1,
                end: line + 3,
                line,
                x: 0,
                w: width as u16,
                h: 2,
                hit: Hit::Control(Focus::Session(i)),
            });
            if let Some((x, w)) = place.action {
                out.controls.push(Control { first: line - 1, end: line + 3, line, x, w, h: 1, hit: Hit::Connect(i) });
            }
        }
        if let Some(error) = self.flow.error() {
            out.text(error, Style::default().fg(p.red));
        }
    }
}

fn content_width(panel_w: u16) -> u16 {
    panel_w.saturating_sub(2 * PAD_X).max(1)
}
