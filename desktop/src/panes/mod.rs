//! Split panes in the desktop app (`Plans/split-panes.md`, `sp-desktop-panes`).
//!
//! A project tab's main area is a tree of panes
//! ([`shelbi_app::panes::Layout`]): the **main pane** shows what the tab
//! always showed there (the orchestrator chat, the board, a workspace, a
//! review, docs, settings), and every other pane runs a session of its own,
//! named `<project>/pane/<id>`, in a [`SessionView`].
//!
//! - [`set::PaneSet`] is one page's panes (an item of a project tab's
//!   sidebar, [`shelbi_app::panes::Page`]) or one shell tab's: the layout,
//!   each session pane's view and how it ended, the load menu's facts, and
//!   the mouse's drag. The window keeps one per [`PaneHome`], across page and
//!   tab switches: a hidden page's views detach (their sessions keep running)
//!   and reattach when it shows again.
//! - [`render`] draws a split tab: the solved layout's panes at their rects
//!   over the measured area, the dividers and their grab areas, the
//!   unfocused panes' click layer and the squeezed band. A tab of one pane is
//!   its page's view.
//! - [`header`] is the header every pane has, whatever it shows, with the ⋮
//!   menu and the zoom chip.
//! - The window's half (`app_panes.rs`) runs the chords, the split → load
//!   menu flow, focus, close and the pane sessions' events; `app_pane_pages.rs`
//!   shows each page's panes and sees to those of a page that is gone.
//!
//! The sessions come from a [`PaneEnv`]: [`LivePaneEnv`] resolves the load
//! menu's pick on the connect worker (`shelbi_app::panes::launch::resolve`)
//! and attaches or spawns by name with [`PaneConnector`]; a test sets its own
//! ([`TestPanes`]). A remote tab's panes run on its machine instead
//! ([`remote::RemotePanes`], over the tab's relay link). One kind of pane may
//! run on another of the project's machines than its tab: the shell a
//! workspace's Shell button opens ([`shelbi_app::panes::WorkspaceShell`]),
//! which runs where the workspace is. Its launch names the machine, and
//! [`set::PaneMachine`] passes that on wherever its session is reached.
//!
//! [`store`] keeps the layouts (`sp-desktop-restore`): a project tab's, page
//! by page, in its `panes.json`, a shell tab's in the window's
//! saved state, and brings each pane back on its session, or with a card
//! saying how it ended.
//!
//! [`far_ends`] keeps the panes closed while their machine couldn't be
//! reached, until their sessions there have ended.

pub mod drag;
pub mod far_ends;
pub mod header;
pub mod remote;
pub mod render;
pub mod set;
pub mod store;

use std::path::PathBuf;
#[cfg(not(test))]
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
#[cfg(not(test))]
use std::sync::Mutex;
use std::time::Duration;

use gpui::App;
use shelbi_app::panes::facts::MenuFacts;
use shelbi_app::panes::{Page, PaneId, PaneLaunch, WorkspacePlace};
#[cfg(not(test))]
use shelbi_app::session::{self as app_session, Connector, PaneConnector};
use shelbi_app::session::{ConnectFailure, GridSize, PaneActivity, RetryPolicy, SessionRef};
use shelbi_app::source::ProjectKey;
#[cfg(not(test))]
use shelbi_term::Size;

use crate::elements::terminal::session::Connected;
use crate::views::session_view::SessionConnector;

pub use set::PaneSet;

/// A session pane's terminal inset from its leading and trailing edges in a
/// split tab: the one a lone pane has.
pub const SPLIT_INSET_X: f32 = crate::views::session_view::TERMINAL_INSET_X;
/// A session pane's terminal inset from its top and bottom in a split tab:
/// the one a lone pane has.
pub const SPLIT_INSET_Y: f32 = crate::views::session_view::TERMINAL_INSET_Y;

/// How long a Close Pane that asked first waits for the second ⌘W.
pub const CLOSE_CONFIRM: Duration = Duration::from_secs(3);

/// How long an unfocused pane's edge flashes for its bell.
pub const BELL_FLASH: Duration = Duration::from_millis(300);

/// One resize chord moves a divider by this share of its split (plan 2.1).
pub const RESIZE_SHARE: f32 = 0.05;

/// How long a pane's new session may take to be found under its name.
pub const QUICK_START: Duration = Duration::from_secs(10);

/// Where a set of panes belongs: a page of a project tab, or a shell tab.
/// What a frame's handlers hold on to, so one from a page that no longer
/// shows acts on that page, or on nothing.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct PaneHome {
    /// The tab's id.
    pub tab: String,
    /// The page of a project tab; `None` for a shell tab, which has one
    /// layout.
    pub page: Option<Page>,
}

impl PaneHome {
    /// Page `page` of project tab `tab`.
    pub fn page(tab: &str, page: Page) -> Self {
        PaneHome { tab: tab.to_string(), page: Some(page) }
    }

    /// Shell tab `tab`.
    pub fn shell(tab: &str) -> Self {
        PaneHome { tab: tab.to_string(), page: None }
    }

    pub fn is_shell_tab(&self) -> bool {
        self.page.is_none()
    }
}

/// The placeholder a pane still choosing shows (plan 9.1).
pub const CHOOSING_TEXT: &str = "Open a shell, editor, runner or agent";

/// The name of a pane still choosing, in its header.
pub const NEW_PANE: &str = "New Pane";

/// What a restored pane says while its session is looked for.
pub const REATTACHING_TEXT: &str = "Reattaching…";

/// The title of a pane whose session couldn't be attached to (plan 2.5).
pub const CANT_ATTACH_TEXT: &str = "Can't attach to this pane's session";

/// What the load menu and a split's directory need to know about the
/// project, read off the UI thread ([`PaneEnv::facts`]).
#[derive(Debug, Clone)]
pub struct PaneFacts {
    pub menu: MenuFacts,
    pub home: PathBuf,
    /// The project's checkout: where a split from the main pane starts
    /// (unless it shows a workspace).
    pub checkout: Option<PathBuf>,
}

/// Ends a pane's session (a hangup). Blocking, briefly. `Err` is what the
/// user is told when it may still be running: a pane on a machine that can't
/// be reached ([`far_ends`]).
pub type EndSession = Arc<dyn Fn() -> Result<(), String> + Send + Sync>;

/// A session pane's link: what its view attaches with, and how its session
/// ends when the pane closes.
pub struct PaneLink {
    pub connector: Arc<dyn SessionConnector>,
    pub end: EndSession,
    /// Whether closing the pane ends the session off the UI thread (the
    /// real one; a test's ends at once, so it can tell).
    pub end_in_background: bool,
}

/// Where a window's panes get their facts and their sessions on this
/// machine: the real one, or a test's fakes. `project` is empty for a shell
/// tab's panes (named `/pane/<id>`). `on` is the project's machine a pane
/// runs on when that isn't this one.
pub trait PaneEnv: Send + Sync {
    /// The load menu's facts for `project`. Blocking: it reads the config
    /// and the login `PATH`.
    fn facts(&self, project: &str) -> Result<PaneFacts, String>;
    /// Where workspace `ws` is: its worktree, and its machine when that isn't
    /// this one. Blocking (a config read).
    fn workspace_place(&self, project: &str, ws: &str) -> Result<WorkspacePlace, String>;
    /// The SSH host of the project's machine `machine`. Blocking (a config
    /// read).
    fn machine_host(&self, project: &str, machine: &str) -> Option<String>;
    /// The link for pane `id` running `launch`, on the machine it names. With `spawn`, a connect
    /// starts the session when none runs under its name, once; without, it
    /// only attaches (a restored pane: a gone session shows its card).
    fn link(&self, project: &str, id: &PaneId, launch: &PaneLaunch, size: GridSize, spawn: bool) -> PaneLink;
    /// The attach-only look at pane `id`'s session (a restore asks before
    /// it attaches). Blocking: a directory scan, or a question to `on`.
    fn probe(&self, project: &str, id: &PaneId, on: Option<&str>) -> Result<store::Found, String>;
    /// What pane `id`'s session is doing, when its page is gone. Blocking: a
    /// directory scan and one question to the session.
    fn activity(&self, project: &str, id: &PaneId, on: Option<&str>) -> PaneActivity;
    /// Where project `key`'s layouts are kept (`panes.json`); `None` keeps
    /// none.
    fn layout_path(&self, key: &ProjectKey) -> Option<PathBuf>;
}

/// A test's (or the visual check's) [`PaneEnv`]. With none set, a test
/// window's panes never connect.
#[cfg(any(test, feature = "visual-check"))]
pub struct TestPanes(pub Arc<dyn PaneEnv>);

#[cfg(any(test, feature = "visual-check"))]
impl gpui::Global for TestPanes {}

/// The window's [`PaneEnv`]: a test's, else the real machine's.
pub fn env(cx: &App) -> Arc<dyn PaneEnv> {
    #[cfg(test)]
    {
        if let Some(t) = cx.try_global::<TestPanes>() {
            return t.0.clone();
        }
        let _ = cx;
        Arc::new(NoPanes)
    }
    #[cfg(not(test))]
    {
        #[cfg(feature = "visual-check")]
        if let Some(t) = cx.try_global::<TestPanes>() {
            return t.0.clone();
        }
        // The CLI bootstrap found runs the sessions (`shelbi __session`).
        let exe = crate::app::running_cli(cx)
            .map(|(cli, _)| cli)
            .unwrap_or_else(|| PathBuf::from("shelbi"));
        let ends = cx.try_global::<far_ends::FarEnds>().cloned().unwrap_or_default();
        Arc::new(LivePaneEnv { exe, ends })
    }
}

/// A test window's panes when the test set none: nothing to read, nothing
/// connects.
#[cfg(test)]
struct NoPanes;

#[cfg(test)]
impl PaneEnv for NoPanes {
    fn facts(&self, _: &str) -> Result<PaneFacts, String> {
        Err("a test runs no panes".into())
    }

    fn workspace_place(&self, _: &str, _: &str) -> Result<WorkspacePlace, String> {
        Err("a test runs no panes".into())
    }

    fn machine_host(&self, _: &str, _: &str) -> Option<String> {
        None
    }

    fn link(&self, _: &str, _: &PaneId, _: &PaneLaunch, _: GridSize, _: bool) -> PaneLink {
        PaneLink {
            connector: Arc::new(NoPane),
            end: Arc::new(|| Ok(())),
            end_in_background: false,
        }
    }

    fn probe(&self, _: &str, _: &PaneId, _: Option<&str>) -> Result<store::Found, String> {
        Err("a test runs no panes".into())
    }

    fn activity(&self, _: &str, _: &PaneId, _: Option<&str>) -> PaneActivity {
        PaneActivity::Unknown
    }

    fn layout_path(&self, _: &ProjectKey) -> Option<PathBuf> {
        None
    }
}

#[cfg(test)]
struct NoPane;

#[cfg(test)]
impl SessionConnector for NoPane {
    fn connect(&self, _: &str, _: &SessionRef, _: RetryPolicy) -> Result<Connected, ConnectFailure> {
        Err(ConnectFailure::Message("a test runs no panes".into()))
    }
}

/// The real machine: [`LaunchEnv::live`](shelbi_app::panes::launch::LaunchEnv::live)
/// for the facts, and [`PaneConnector`] (spawned by this client, no daemon)
/// for the sessions. A pane on another of the project's machines is
/// [`shelbi_orchestrator::machine_panes`]'s.
#[cfg(not(test))]
pub struct LivePaneEnv {
    /// The `shelbi` that runs a spawned session.
    exe: PathBuf,
    /// The panes closed on machines that couldn't be reached.
    ends: far_ends::FarEnds,
}

#[cfg(not(test))]
impl PaneEnv for LivePaneEnv {
    fn facts(&self, project: &str) -> Result<PaneFacts, String> {
        let env = shelbi_app::panes::launch::LaunchEnv::live(Some(project).filter(|p| !p.is_empty()))?;
        Ok(PaneFacts {
            menu: shelbi_app::panes::facts::menu_facts(&env),
            home: env.home.clone(),
            checkout: env.project.as_ref().and_then(|p| p.checkout.clone()),
        })
    }

    fn workspace_place(&self, project: &str, ws: &str) -> Result<WorkspacePlace, String> {
        let project = shelbi_state::load_project(project).map_err(|e| e.to_string())?;
        WorkspacePlace::of(&project, ws)
    }

    fn machine_host(&self, project: &str, machine: &str) -> Option<String> {
        match shelbi_state::load_project(project).ok()?.machine(machine)?.host() {
            shelbi_core::Host::Ssh { host } => Some(host),
            shelbi_core::Host::Local => None,
        }
    }

    fn link(&self, project: &str, id: &PaneId, launch: &PaneLaunch, size: GridSize, spawn: bool) -> PaneLink {
        if let Some(machine) = launch.kind.machine() {
            return self.machine_link(project, id, machine, launch, size, spawn);
        }
        let link = Arc::new(LaunchLink {
            project: project.to_string(),
            id: id.clone(),
            launch: launch.clone(),
            size,
            spawn,
            exe: self.exe.clone(),
            inner: Mutex::new(None),
            ended: AtomicBool::new(false),
        });
        let ender = link.clone();
        PaneLink {
            connector: link,
            end: Arc::new(move || {
                ender.end();
                Ok(())
            }),
            end_in_background: true,
        }
    }

    fn probe(&self, project: &str, id: &PaneId, on: Option<&str>) -> Result<store::Found, String> {
        if let Some(machine) = on {
            return match shelbi_orchestrator::machine_panes::probe(project, machine, id) {
                Ok(probe) => Ok(probe.into()),
                Err(ConnectFailure::Unreachable(_)) => Ok(store::Found::Unreachable),
                Err(error) => Err(remote::said(error)),
            };
        }
        let root = shelbi_state::sessions_dir().map_err(|e| e.to_string())?;
        Ok(shelbi_app::session::probe_pane(&root, &app_session::pane_session_name(project, id)).into())
    }

    fn activity(&self, project: &str, id: &PaneId, on: Option<&str>) -> PaneActivity {
        if let Some(machine) = on {
            return shelbi_orchestrator::machine_panes::activity(project, machine, id);
        }
        match shelbi_state::sessions_dir() {
            Ok(root) => app_session::pane_activity(&root, &app_session::pane_session_name(project, id)),
            Err(_) => PaneActivity::Unknown,
        }
    }

    fn layout_path(&self, key: &ProjectKey) -> Option<PathBuf> {
        match shelbi_app::panes::store::path_for(key) {
            Ok(path) => Some(path),
            Err(error) => {
                tracing::warn!(%error, project = %key, "no place to keep the panes' layout");
                None
            }
        }
    }
}

#[cfg(not(test))]
impl LivePaneEnv {
    /// The link for pane `id`, a shell on `machine`, another of the project's:
    /// started there over SSH, and attached through that machine's relay.
    fn machine_link(
        &self,
        project: &str,
        id: &PaneId,
        machine: &str,
        launch: &PaneLaunch,
        size: GridSize,
        spawn: bool,
    ) -> PaneLink {
        use shelbi_orchestrator::machine_panes::MachinePane;
        let pane = Arc::new(if spawn {
            MachinePane::attach_or_spawn(machine, id.clone(), launch.dir.clone(), size)
        } else {
            MachinePane::attach_only(machine, id.clone())
        });
        let (ender, ends) = (pane.clone(), self.ends.clone());
        let end = far_ends::FarEnd::from_here(project, machine, id);
        PaneLink {
            connector: Arc::new(MachineLink {
                pane,
                machine: machine.to_string(),
                name: app_session::pane_session_name(project, id),
            }),
            end: Arc::new(move || {
                ends.end(&end, || {
                    ender.end(&end.project).map_err(shelbi_app::session::remote::RemotePaneError::Failed)
                })
            }),
            end_in_background: true,
        }
    }
}

/// The [`SessionConnector`] of a pane on another of this project's machines.
/// It names the machine, so one that can't be reached is waited for, and
/// nothing opens here meanwhile.
#[cfg(not(test))]
struct MachineLink {
    pane: Arc<shelbi_orchestrator::machine_panes::MachinePane>,
    machine: String,
    name: String,
}

#[cfg(not(test))]
impl SessionConnector for MachineLink {
    fn machine(&self) -> Option<&str> {
        Some(&self.machine)
    }

    fn drop_route(&self, project: &str, target: &SessionRef) -> shelbi_app::drops::DropRoute {
        self.pane.drop_route(project, target)
    }

    fn connect(&self, project: &str, target: &SessionRef, retry: RetryPolicy) -> Result<Connected, ConnectFailure> {
        let c = app_session::retry_connect(self.pane.as_ref(), project, target, retry)?;
        crate::elements::terminal::session::wire(c.conn, c.events, Size::new(c.size.cols, c.size.rows), self.name.clone())
            .map_err(ConnectFailure::Message)
    }
}

/// A pane's link on this machine: it resolves the launch (the editor
/// setting, the agent's runner, the login `PATH`) on the connect worker, the
/// first time it connects, and then attaches or spawns by name. Later
/// connects (the tab shown again) attach to the same session. A restored
/// pane's link (`spawn` false) only attaches.
#[cfg(not(test))]
struct LaunchLink {
    project: String,
    id: PaneId,
    launch: PaneLaunch,
    size: GridSize,
    spawn: bool,
    exe: PathBuf,
    inner: Mutex<Option<Arc<PaneConnector>>>,
    ended: AtomicBool,
}

#[cfg(not(test))]
impl LaunchLink {
    fn name(&self) -> String {
        app_session::pane_session_name(&self.project, &self.id)
    }

    fn connector(&self) -> Result<Arc<PaneConnector>, ConnectFailure> {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(c) = inner.as_ref() {
            return Ok(c.clone());
        }
        let connector = if self.spawn {
            let project = Some(self.project.as_str()).filter(|p| !p.is_empty());
            let env = shelbi_app::panes::launch::LaunchEnv::live(project).map_err(ConnectFailure::Message)?;
            let resolved = shelbi_app::panes::launch::resolve(&env, &self.id, &self.launch)
                .map_err(|refused| ConnectFailure::Message(refused.to_string()))?;
            resolved
                .write_files()
                .map_err(|e| ConnectFailure::Message(format!("couldn't write the agent's instructions: {e}")))?;
            PaneConnector::attach_or_spawn(self.name(), resolved.spawn, self.exe.clone(), self.size)
        } else {
            PaneConnector::attach_only(self.name())
        };
        let connector = Arc::new(connector);
        if self.ended.load(Ordering::SeqCst) {
            connector.end();
        }
        *inner = Some(connector.clone());
        Ok(connector)
    }

    fn end(&self) {
        self.ended.store(true, Ordering::SeqCst);
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner()).clone();
        match inner {
            Some(c) => c.end(),
            None => PaneConnector::attach_only(self.name()).end(),
        }
    }
}

#[cfg(not(test))]
impl SessionConnector for LaunchLink {
    fn connect(&self, project: &str, target: &SessionRef, retry: RetryPolicy) -> Result<Connected, ConnectFailure> {
        let connector = self.connector()?;
        let c = app_session::retry_connect(connector.as_ref() as &dyn Connector, project, target, retry)?;
        crate::elements::terminal::session::wire(c.conn, c.events, Size::new(c.size.cols, c.size.rows), self.name())
            .map_err(ConnectFailure::Message)
    }
}
