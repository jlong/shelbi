//! A shell tab (`desktop-open-shell`): the New tab's Open Shell turns the tab
//! into a plain login shell (the user's `$SHELL`, in their home folder).
//! The command palette's Open shell commands (`desktop-palette-open-shell`)
//! open one in a new tab beside the others: in the home folder, the current
//! project's root or the selected workspace's worktree ([`ShellPlace`],
//! found off the UI thread by [`spec_at`]). One opened somewhere says where
//! on its tab (`zsh · alpha`).
//!
//! It is no project and needs no daemon: its terminal is a local Shelbi
//! session ([`shelbi_app::launch::shell::ShellConnector`]) shown in the same
//! [`SessionView`] a workspace's panes are. The tab holds the view attached
//! the whole time it is open, shown or not, so the shell keeps running and
//! its exit is seen wherever the window is: the view then ends
//! ([`OnDeath::Close`], [`SessionViewEvent::Ended`]) and the window closes the
//! tab. Closing the tab (its `×`, ⌘W) drops the [`ShellTab`], which ends the
//! session; so does quitting the app ([`ShellTab::ender`]).
//!
//! The tab bar draws a shell's tab with the terminal mark where a project's
//! has its dot, labelled with the shell's name (`zsh`).
//!
//! Tests swap the session for their own ([`TestShells`]), and where a shell
//! opens ([`TestShellPlaces`]); with none set a test window runs no shell at
//! all.

use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Instant;

use gpui::{AnyWindowHandle, App, AppContext, Entity};
#[cfg_attr(test, allow(unused_imports))]
use shelbi_app::launch::shell::ShellConnector;
use shelbi_app::launch::shell::{ShellPlace, ShellSpec};
#[cfg_attr(test, allow(unused_imports))]
use shelbi_app::session::GridSize;
use shelbi_app::session::{self as app_session, ConnectFailure, NoopRelauncher, ReconnectPolicy, RetryPolicy, SessionRef};
use shelbi_term::Size;

use crate::elements::terminal::session::{self as pane_session, Connected};
use crate::project_tabs::shell_tab_id;
use crate::views::session_view::{OnDeath, SessionConnector, SessionDeps, SessionView};

/// The `View::Session` name a shell's view is shown under.
pub const VIEW_NAME: &str = "shell";

/// What a shell tab runs on: its label, the session it attaches to, and how
/// that session ends.
pub struct ShellDeps {
    /// The tab's label: the shell's name.
    pub label: String,
    /// What the view's notices name ("Connecting to zsh…").
    pub target: SessionRef,
    pub connector: Arc<dyn SessionConnector>,
    /// End the session. Blocking, briefly.
    pub end: Arc<dyn Fn() + Send + Sync>,
    /// Whether dropping the tab ends the session off the UI thread (the
    /// real one; a test's ends at once, so it can tell).
    pub end_in_background: bool,
}

/// A test's [`ShellDeps`] for each shell a window opens, given what it
/// runs.
#[cfg(test)]
pub struct TestShells(pub Rc<dyn Fn(&ShellSpec) -> ShellDeps>);

#[cfg(test)]
impl gpui::Global for TestShells {}

/// Where a test's shells open: what [`spec_at`] answers in place of the
/// project's config.
#[cfg(test)]
pub struct TestShellPlaces(pub SpecAt);

#[cfg(test)]
impl gpui::Global for TestShellPlaces {}

/// Finds a shell's [`ShellSpec`] at a place in a project: blocking (a config
/// read), so it runs off the UI thread.
pub type SpecAt = Arc<dyn Fn(Option<&str>, &ShellPlace) -> Result<ShellSpec, String> + Send + Sync>;

/// How to find the shell for a place in a project: a test's, else from the
/// project's config ([`ShellSpec::at`]).
pub fn spec_at(cx: &App) -> SpecAt {
    #[cfg(test)]
    if let Some(t) = cx.try_global::<TestShellPlaces>() {
        return t.0.clone();
    }
    let _ = cx;
    Arc::new(ShellSpec::at)
}

/// The [`ShellDeps`] for a new shell running `spec`: a test's, else the
/// user's login shell.
fn deps(spec: ShellSpec, cx: &App) -> ShellDeps {
    #[cfg(test)]
    {
        if let Some(t) = cx.try_global::<TestShells>() {
            return (t.0)(&spec);
        }
        let _ = cx;
        ShellDeps {
            label: ShellSpec { shell: "sh".into(), ..spec }.label(),
            target: SessionRef::Workspace("sh".into()),
            connector: Arc::new(NoShell),
            end: Arc::new(|| {}),
            end_in_background: false,
        }
    }
    #[cfg(not(test))]
    {
        // The CLI bootstrap found runs the session (`shelbi __session`); a
        // New tab only opens in a window that has it.
        let exe = crate::app::running_cli(cx)
            .map(|(cli, _)| cli)
            .unwrap_or_else(|| std::path::PathBuf::from("shelbi"));
        let shell = Arc::new(ShellConnector::new(spec.clone(), exe, GridSize::new(120, 40)));
        let ender = shell.clone();
        ShellDeps {
            label: spec.label(),
            target: spec.target(),
            connector: Arc::new(ShellTerminal(shell)),
            end: Arc::new(move || ender.end()),
            end_in_background: true,
        }
    }
}

/// A test window's shell when the test set none: it never connects.
#[cfg(test)]
struct NoShell;

#[cfg(test)]
impl SessionConnector for NoShell {
    fn connect(&self, _: &str, _: &SessionRef, _: RetryPolicy) -> Result<Connected, ConnectFailure> {
        Err(ConnectFailure::Message("a test runs no shell".into()))
    }
}

/// The desktop's [`SessionConnector`] over the shared shell connector: the
/// attach, then the pane's reader and writer threads.
#[cfg_attr(test, allow(dead_code))]
struct ShellTerminal(Arc<ShellConnector>);

impl SessionConnector for ShellTerminal {
    fn connect(&self, project: &str, target: &SessionRef, retry: RetryPolicy) -> Result<Connected, ConnectFailure> {
        let c = app_session::retry_connect(self.0.as_ref(), project, target, retry)?;
        pane_session::wire(c.conn, c.events, Size::new(c.size.cols, c.size.rows), self.0.name().to_string())
            .map_err(ConnectFailure::Message)
    }
}

/// A fresh shell tab's id, unique across the app's windows.
pub fn next_id() -> String {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    shell_tab_id(NEXT.fetch_add(1, Ordering::Relaxed))
}

/// One open shell tab. Dropping it ends its session.
pub struct ShellTab {
    view: Entity<SessionView>,
    label: String,
    end: Arc<dyn Fn() + Send + Sync>,
    end_in_background: bool,
}

impl ShellTab {
    /// Open `spec`'s login shell for a tab in `window`: its view attaches at
    /// once and stays attached until the tab goes.
    pub fn open(spec: ShellSpec, window: AnyWindowHandle, cx: &mut App) -> ShellTab {
        let ShellDeps {
            label,
            target,
            connector,
            end,
            end_in_background,
        } = deps(spec, cx);
        let session_deps = SessionDeps {
            connector,
            relauncher: Arc::new(NoopRelauncher),
            retry: RetryPolicy::default(),
            reconnect: ReconnectPolicy::default(),
            clock: Rc::new(Instant::now),
        };
        let view = cx.new(|cx| {
            let mut view = SessionView::new("", target, VIEW_NAME, window, session_deps, None, cx);
            // Exiting the shell closes its tab.
            view.set_on_death(OnDeath::Close);
            view.show(cx);
            view
        });
        ShellTab {
            view,
            label,
            end,
            end_in_background,
        }
    }

    /// Its terminal.
    pub fn view(&self) -> &Entity<SessionView> {
        &self.view
    }

    /// What its tab says: the shell's name.
    pub fn label(&self) -> &str {
        &self.label
    }

    /// How its session ends (blocking), for the app quitting, which waits
    /// for it rather than leave a thread that wouldn't outlive the app.
    pub fn ender(&self) -> Arc<dyn Fn() + Send + Sync> {
        self.end.clone()
    }
}

impl Drop for ShellTab {
    fn drop(&mut self) {
        let end = self.end.clone();
        if self.end_in_background {
            std::thread::spawn(move || end());
        } else {
            end();
        }
    }
}
