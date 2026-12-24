//! The TUI's launch screen and Connect to Remote Session (`launch-tui`).
//!
//! `shelbi` started outside a registered project, with no daemon running,
//! shows the launch screen ([`run`]) instead of the onboarding prompt: the
//! projects on this machine and the recent remote sessions
//! ([`shelbi_app::launch::LaunchModel`]), Add project and Connect to remote.
//! Opening a project starts the daemon and hands back the project for
//! [`crate::run_main`] to open, as `shelbi` in that project's folder would;
//! connecting to a remote session hands that back for [`open_remote`].
//! Inside a project, or with a daemon running, the CLI never comes here.
//!
//! Connecting is offered only when this build has a connector
//! ([`remote_connector`]); that is what turns the client's
//! `CommandModel::remote_connect` on, and with it Connect to remote, the
//! recent sessions' Connect and the palette's "Connect to Remote
//! Session…".
//!
//! Three pieces, each usable on its own, so the shell's palette can open
//! them too ([`crate::shell`]: "Connect to Remote Session…", "Show Launch
//! Screen"):
//!
//! - [`screen::LaunchScreen`]: the screen, its keys and mouse, and the
//!   off-thread open and reconnect;
//! - [`connect::ConnectDialog`]: the two-step dialog over it;
//! - [`rows`]: the project and session rows both draw.
//!
//! [`LaunchApp`] is the standalone screen: the launch screen with the
//! add-project form ([`crate::overlay::add_project`], the shell's Add
//! project) or the Connect dialog over it, without a terminal of its own, so
//! tests drive it over a `TestBackend`.

pub mod connect;
pub(crate) mod rows;
pub mod screen;

#[cfg(test)]
mod tests;

use std::io;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, TryRecvError};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use crossterm::event::{self, Event, KeyEventKind, MouseButton, MouseEventKind};
use ratatui::{backend::CrosstermBackend, widgets::Clear, Frame, Terminal};
use shelbi_app::launch::{
    DaemonStarter, LaunchModel, RecentRemotes, RemoteConnector, RemoteSession, SharedDaemon, SshRemote,
};
use shelbi_orchestrator::project_create;

pub use connect::{ConnectDialog, ConnectStep};
pub use screen::{LaunchScreen, LaunchStep, Notice, Target};

use crate::overlay::{self, add_project};

/// How the launch screen ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LaunchExit {
    /// Open this project (the daemon is running).
    Open(String),
    /// Connected to this remote session: open it ([`open_remote`]).
    OpenRemote(RemoteSession),
    /// The user left.
    Quit,
}

/// The connector this build reaches other machines through: the user's own
/// `ssh` ([`SshRemote`]). A test gets one that knows no hosts, so nothing it
/// drives reaches a real machine.
pub fn remote_connector() -> Option<Arc<dyn RemoteConnector>> {
    #[cfg(test)]
    return Some(Arc::new(shelbi_app::launch::FakeRemote::new()));
    #[cfg(not(test))]
    Some(Arc::new(SshRemote::new()))
}

/// What Install Shelbi and Update Shelbi run on another machine. A test gets one
/// that answers nothing, so none reaches a real machine.
pub fn host_installer() -> Arc<dyn shelbi_app::launch::setup::HostInstaller> {
    #[cfg(test)]
    return Arc::new(shelbi_app::launch::setup::FakeInstaller::default());
    #[cfg(not(test))]
    shelbi_orchestrator::host_setup::installer()
}

/// What turns Tailscale SSH on or off at another machine. A test gets one that
/// answers from a script, so none reaches a real machine.
pub fn ssh_actions() -> Arc<dyn shelbi_app::settings::tailscale_ssh::SshActions> {
    #[cfg(test)]
    return Arc::new(shelbi_app::settings::tailscale_ssh::test_support::FakeSsh::default());
    #[cfg(not(test))]
    shelbi_orchestrator::tailscale_ssh::actions()
}

/// Open `session`, connected to from the standalone launch screen (the
/// terminal is back to normal by now): that machine's Shelbi for the project
/// runs in this terminal until the user quits it, reconnecting when `ssh`
/// drops ([`crate::shell::remote_session`]). The shell opens one the same
/// way from its own run loop.
pub fn open_remote(session: &RemoteSession) -> Result<()> {
    let remote = SshRemote::new();
    let status = crate::shell::remote_session::run(session, &remote);
    eprintln!("{status}");
    Ok(())
}

/// What's drawn over the launch screen.
enum Layer {
    AddProject(Box<add_project::Form>),
    Connect(Box<ConnectDialog>),
}

/// The standalone launch screen and the dialogs it opens.
pub struct LaunchApp {
    screen: LaunchScreen,
    layer: Option<Layer>,
    /// The add-project scaffold running off the UI thread: the created
    /// project's id, or why it failed.
    create_job: Option<Receiver<Result<String, String>>>,
    /// `None`: connecting isn't offered.
    remote: Option<Arc<dyn RemoteConnector>>,
    recents: RecentRemotes,
    cwd: PathBuf,
    emoji: bool,
}

impl LaunchApp {
    pub fn new(
        model: LaunchModel,
        daemon: Arc<dyn DaemonStarter>,
        remote: Option<Arc<dyn RemoteConnector>>,
        recents: RecentRemotes,
        cwd: &Path,
        emoji: bool,
    ) -> Self {
        LaunchApp {
            screen: LaunchScreen::new(model, daemon, remote.clone(), recents.clone(), emoji),
            layer: None,
            create_job: None,
            remote,
            recents,
            cwd: cwd.to_path_buf(),
            emoji,
        }
    }

    pub fn screen(&self) -> &LaunchScreen {
        &self.screen
    }

    pub fn screen_mut(&mut self) -> &mut LaunchScreen {
        &mut self.screen
    }

    /// The Connect dialog, when it's open.
    #[cfg(test)]
    pub fn connect_dialog_mut(&mut self) -> Option<&mut ConnectDialog> {
        match &mut self.layer {
            Some(Layer::Connect(d)) => Some(d),
            _ => None,
        }
    }

    pub fn connect_dialog(&self) -> Option<&ConnectDialog> {
        match &self.layer {
            Some(Layer::Connect(d)) => Some(d),
            _ => None,
        }
    }

    /// Whether the add-project form is open.
    pub fn adding_project(&self) -> bool {
        matches!(self.layer, Some(Layer::AddProject(_)))
    }

    /// One terminal event: `Some` when the screen is done.
    pub fn handle_event(&mut self, ev: Event) -> Option<LaunchExit> {
        match ev {
            Event::Key(key) if key.kind != KeyEventKind::Release => match self.layer.as_mut() {
                Some(Layer::AddProject(form)) => {
                    let step = form.handle_key(key);
                    self.add_project_step(step);
                    None
                }
                Some(Layer::Connect(dialog)) => {
                    let step = dialog.handle_key(key);
                    self.connect_step(step)
                }
                None => {
                    let step = self.screen.handle_key(key);
                    self.launch_step(step)
                }
            },
            Event::Mouse(m) => match self.layer.as_mut() {
                Some(Layer::Connect(dialog)) => {
                    let step = dialog.handle_mouse(m);
                    self.connect_step(step)
                }
                Some(Layer::AddProject(form)) => {
                    let step = form.handle_mouse(m);
                    self.add_project_step(step);
                    None
                }
                None => {
                    if self.create_job.is_some() && m.kind == MouseEventKind::Down(MouseButton::Left) {
                        return None;
                    }
                    let step = self.screen.handle_mouse(m);
                    self.launch_step(step)
                }
            },
            Event::Paste(text) => {
                if let Some(Layer::Connect(dialog)) = self.layer.as_mut() {
                    dialog.paste(&text);
                }
                None
            }
            _ => None,
        }
    }

    /// Fold in what finished off the UI thread: `(redraw, exit)`.
    pub fn tick(&mut self) -> (bool, Option<LaunchExit>) {
        let mut redraw = false;
        if let Some(Layer::Connect(dialog)) = self.layer.as_mut() {
            if let Some(step) = dialog.poll() {
                redraw = true;
                if let Some(exit) = self.connect_step(step) {
                    return (true, Some(exit));
                }
            }
        }
        if let Some(step) = self.screen.poll() {
            redraw = true;
            if let Some(exit) = self.launch_step(step) {
                return (true, Some(exit));
            }
        }
        if let Some(exit) = self.poll_create() {
            return (true, Some(exit));
        }
        (redraw || self.create_job.is_some(), None)
    }

    fn launch_step(&mut self, step: LaunchStep) -> Option<LaunchExit> {
        match step {
            LaunchStep::Stay => None,
            LaunchStep::Open(slug) => Some(LaunchExit::Open(slug)),
            LaunchStep::Connected(session) => Some(LaunchExit::OpenRemote(session)),
            LaunchStep::Quit => Some(LaunchExit::Quit),
            LaunchStep::AddProject => {
                self.layer = Some(Layer::AddProject(Box::new(add_project::Form::new(&self.cwd))));
                None
            }
            LaunchStep::ConnectDialog => {
                if let Some(remote) = self.remote.clone() {
                    let dialog = ConnectDialog::new(remote, self.recents.clone(), self.emoji);
                    self.layer = Some(Layer::Connect(Box::new(dialog)));
                }
                None
            }
            LaunchStep::OfferSetup(host, error) => {
                if let Some(remote) = self.remote.clone() {
                    let dialog = ConnectDialog::new(remote, self.recents.clone(), self.emoji);
                    self.layer = Some(Layer::Connect(Box::new(dialog.for_failure(&host, &error))));
                }
                None
            }
        }
    }

    fn connect_step(&mut self, step: ConnectStep) -> Option<LaunchExit> {
        match step {
            ConnectStep::Stay => None,
            ConnectStep::Close => {
                self.layer = None;
                None
            }
            ConnectStep::Connected(session) => {
                self.layer = None;
                Some(LaunchExit::OpenRemote(session))
            }
        }
    }

    /// Read the lists again from disk.
    fn reload(&mut self) {
        match LaunchModel::load(&self.recents) {
            Ok(model) => self.screen.set_model(model),
            Err(e) => self.screen.set_notice(Notice::Error(e.to_string())),
        }
    }

    fn add_project_step(&mut self, step: add_project::Step) {
        match step {
            // Page 1's validation and the pickers' menus are the form's own.
            add_project::Step::Continue
            | add_project::Step::Validate
            | add_project::Step::Preflight(_)
            | add_project::Step::Menu(_) => {}
            add_project::Step::Cancel => self.layer = None,
            add_project::Step::Submit => self.submit_project(),
        }
    }

    /// Create the form's answers off the UI thread through the one creation
    /// engine, or say what's wrong on the form.
    fn submit_project(&mut self) {
        let Some(Layer::AddProject(form)) = self.layer.as_mut() else {
            return;
        };
        let Some(plan) = form.plan() else {
            return;
        };
        self.layer = None;
        let (tx, rx) = std::sync::mpsc::channel();
        let spawned = std::thread::Builder::new().name("shelbi-add-project".into()).spawn(move || {
            let created = project_create::create_project(
                &plan,
                project_create::Attempt::New,
                &mut project_create::NullReporter,
            );
            let _ = tx.send(created.map_err(|e| match e {
                project_create::AddProjectError::Invalid(msg) => format!("Add project failed: {msg}"),
                project_create::AddProjectError::Failed(msg) => msg,
            }));
        });
        match spawned {
            Ok(_) => {
                self.create_job = Some(rx);
                self.screen.set_notice(Notice::Info("Creating project…".to_string()));
            }
            Err(e) => self.screen.set_notice(Notice::Error(format!("Add project failed: {e}"))),
        }
    }

    /// The scaffold came back: open the new project (`shelbi` starts the
    /// daemon as it opens it), or say why it failed.
    fn poll_create(&mut self) -> Option<LaunchExit> {
        let result = match self.create_job.as_ref()?.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return None,
            Err(TryRecvError::Disconnected) => Err("add project stopped unexpectedly".to_string()),
        };
        self.create_job = None;
        match result {
            Ok(slug) => Some(LaunchExit::Open(slug)),
            Err(msg) => {
                self.screen.set_notice(Notice::Error(msg));
                self.reload();
                None
            }
        }
    }

    /// [`Self::draw`], then a palette theme's ground under it (the shell's
    /// frame does the same).
    pub fn draw_themed(&mut self, f: &mut Frame) {
        self.draw(f);
        crate::theme::paint_frame(f.buffer_mut());
    }

    /// Draw the screen and whatever is over it.
    pub fn draw(&mut self, f: &mut Frame) {
        let area = f.area();
        self.screen.render(f.buffer_mut(), area);
        // Dimmed under a dialog, as the shell dims its view under one.
        if self.layer.is_some() {
            crate::shell::dim_area(f.buffer_mut(), area);
        }
        match self.layer.as_mut() {
            Some(Layer::AddProject(form)) => {
                let rect = overlay::centered_pct(area, 70, 60, 60, 26);
                f.render_widget(Clear, rect);
                form.render(f, rect);
            }
            Some(Layer::Connect(dialog)) => {
                let rect = dialog.rect(area);
                dialog.render(f, rect);
            }
            None => {}
        }
    }
}

/// Run the launch screen in this terminal until a project is chosen or the
/// user leaves. `notice` is said under the lists from the start (why
/// `shelbi` came here rather than to a project).
pub fn run(notice: Option<String>) -> Result<LaunchExit> {
    let caps = crate::shell::caps::Caps::detect_fast();
    crate::theme::install_from_config();
    let recents = RecentRemotes::live();
    let model = LaunchModel::load(&recents).map_err(|e| anyhow::anyhow!(e))?;
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let mut app = LaunchApp::new(model, Arc::new(SharedDaemon), remote_connector(), recents, &cwd, caps.emoji);
    if let Some(text) = notice {
        app.screen_mut().set_notice(Notice::Info(text));
    }

    let _guard = crate::shell::RawGuard::enter().context("entering raw mode")?;
    let mut term = Terminal::new(CrosstermBackend::new(io::stdout())).context("initializing the terminal")?;
    term.draw(|f| app.draw_themed(f))?;
    if crate::shell::follow_terminal_colors() {
        term.draw(|f| app.draw_themed(f))?;
    }
    loop {
        let mut dirty = false;
        if event::poll(Duration::from_millis(50)).unwrap_or(false) {
            while event::poll(Duration::ZERO).unwrap_or(false) {
                let Ok(ev) = event::read() else { break };
                if matches!(ev, Event::Resize(..)) {
                    let _ = term.autoresize();
                }
                if let Some(exit) = app.handle_event(ev) {
                    return Ok(exit);
                }
                dirty = true;
            }
        }
        let (changed, exit) = app.tick();
        if let Some(exit) = exit {
            return Ok(exit);
        }
        if dirty || changed {
            term.draw(|f| app.draw_themed(f))?;
        }
    }
}
