//! A remote tab's panes (`Plans/split-panes.md` 7.1, `sp-desktop-restore`):
//! their sessions run on the tab's machine, spawned there by its relay's
//! `pane` service with that machine's config (its editor, agents, runners
//! and `PATH`), and attached through its `session` service. Everything rides
//! the tab's [`RemoteSessionConnector`], so a pane reconnects exactly as the
//! tab's other sessions do when the link drops, and never respawns.
//!
//! A far Shelbi too old for panes refuses the split with its reason
//! (catalog row 31): the load menu's facts are the first thing a split
//! asks of it.
//!
//! A workspace of the project may be on another of its machines than the
//! tab's. Its shell runs there, reached through the tab's machine (`on`): this
//! Mac may have no way to it.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use shelbi_app::drops::DropRoute;
use shelbi_app::launch::HostLink;
use shelbi_app::panes::remote::{FarPlace, PlacedShell};
use shelbi_app::panes::{PaneId, PaneLaunch, WorkspacePlace};
use shelbi_app::session::remote::{RemotePaneConnector, RemotePaneError, RemoteSessionConnector};
use shelbi_app::session::{self as app_session, ConnectFailure, Connector, GridSize, PaneActivity, RetryPolicy, SessionRef};
use shelbi_app::source::{ProjectLink, ProjectSource};
use shelbi_term::Size;

use super::far_ends::{FarEnd, FarEnds};
use super::store::Found;
use super::{PaneFacts, PaneLink};
use crate::elements::terminal::session::{self as pane_session, Connected};
use crate::views::session_view::SessionConnector;

/// Where a far split starts when nothing better is known: the far side reads
/// it as its home folder.
const FAR_HOME: &str = "~";

/// One remote tab's panes: its machine, its project there (empty for a shell
/// tab's), and the tab's session connector (the host's one link).
#[derive(Clone)]
pub struct RemotePanes {
    pub host: String,
    pub project: String,
    pub sessions: Arc<RemoteSessionConnector>,
    /// The host's link, as the tab has it: a machine let go and connected
    /// again has another, and panes on the old one don't come back by
    /// themselves.
    pub link: Arc<HostLink>,
    /// The project's link, for the paths clicked in a pane: they are the far
    /// machine's.
    pub files: ProjectLink,
    /// The project's folder there, as the host's listing names it: where a
    /// split from the main pane starts, when the far side doesn't say.
    pub checkout: Option<PathBuf>,
    /// The closed panes still to be ended there.
    pub ends: FarEnds,
}

impl RemotePanes {
    /// The far load menu's facts. Blocking: a request over the link.
    pub fn facts(&self) -> Result<PaneFacts, String> {
        let probe = RemotePaneConnector::attach_only(self.sessions.clone(), PaneId::fresh(&|_| false), None);
        let far = probe.menu(&self.project).map_err(|e| e.to_string())?;
        Ok(PaneFacts {
            menu: far.menu,
            home: far.home.unwrap_or_else(|| PathBuf::from(FAR_HOME)),
            checkout: far.checkout.or_else(|| self.checkout.clone()),
        })
    }

    /// Where workspace `ws` of the far project is: its worktree, and its
    /// machine when that isn't the tab's. Blocking.
    pub fn workspace_place(&self, project: &dyn ProjectSource, ws: &str) -> Result<WorkspacePlace, String> {
        match self.sessions.place_shell(&self.project, FarPlace::Workspace { name: ws.to_string() }) {
            Ok(shell) => return Ok(WorkspacePlace { dir: shell.dir, machine: None }),
            Err(error @ RemotePaneError::Unreachable(_)) => return Err(error.to_string()),
            // It isn't on the tab's machine, or that Shelbi is too old to say.
            Err(_) => {}
        }
        let there = project.workspace_details(ws)?;
        Ok(WorkspacePlace { dir: there.worktree.into(), machine: there.is_remote.then_some(there.machine) })
    }

    /// Where a shell whose session is gone starts again there: `cwd`, the
    /// folder it was last in, while that's still a folder, else the one it
    /// opened in, else the home folder. Blocking.
    pub fn folder(&self, cwd: Option<&Path>, opened_in: &Path) -> Result<PlacedShell, RemotePaneError> {
        let dirs = cwd.into_iter().chain([opened_in]).map(Path::to_path_buf).collect();
        self.sessions.place_shell(&self.project, FarPlace::Folder { dirs })
    }

    /// The attach-only look at pane `id`'s far session. Blocking.
    pub fn probe(&self, id: &PaneId, on: Option<&str>) -> Result<Found, String> {
        let conn = RemotePaneConnector::attach_only(self.sessions.clone(), id.clone(), on);
        match conn.probe(&self.project) {
            Ok(probe) => Ok(probe.into()),
            Err(RemotePaneError::Unreachable(_)) => Ok(Found::Unreachable),
            Err(error) => Err(error.to_string()),
        }
    }

    /// What pane `id`'s far session is doing. Blocking.
    pub fn activity(&self, id: &PaneId, on: Option<&str>) -> PaneActivity {
        self.sessions.pane_activity(&self.project, id, on)
    }

    /// Pane `id`, as the list of what is left to end names it.
    pub fn far_end(&self, id: &PaneId, on: Option<&str>) -> FarEnd {
        FarEnd {
            host: self.host.clone(),
            project: self.project.clone(),
            id: id.clone(),
            on: on.map(str::to_string),
        }
    }

    /// The link for pane `id`: with `spawn`, the far side starts `launch`
    /// under its name when nothing runs there (once); without, it only
    /// attaches.
    pub fn link(&self, id: &PaneId, launch: &PaneLaunch, size: GridSize, spawn: bool) -> PaneLink {
        let on = launch.kind.machine();
        let conn = Arc::new(if spawn {
            RemotePaneConnector::attach_or_spawn(self.sessions.clone(), id.clone(), launch.clone(), size)
        } else {
            RemotePaneConnector::attach_only(self.sessions.clone(), id.clone(), on)
        });
        let (ender, ends, end) = (conn.clone(), self.ends.clone(), self.far_end(id, on));
        PaneLink {
            connector: Arc::new(FarPane {
                conn,
                host: self.host.clone(),
                name: app_session::pane_session_name(&self.project, id),
                // Those files are the tab's machine's.
                files: on.is_none().then(|| self.files.clone()),
            }),
            end: Arc::new(move || ends.end(&end, || ender.end(&end.project))),
            end_in_background: true,
        }
    }
}

/// Why a look at a pane failed, in words.
#[cfg(not(test))]
pub(super) fn said(failure: ConnectFailure) -> String {
    match failure {
        ConnectFailure::Idle(info) => format!("no session `{}`", info.name),
        ConnectFailure::Awaiting(m)
        | ConnectFailure::Starting(m)
        | ConnectFailure::Unreachable(m)
        | ConnectFailure::Message(m) => m,
    }
}

/// A far pane's [`SessionConnector`]: the far attach (or spawn), retried,
/// then wired onto the pane's threads. It names its machine, so a stream
/// that ends without an exit is a lost link the view reconnects, not a
/// death.
struct FarPane {
    conn: Arc<RemotePaneConnector>,
    host: String,
    name: String,
    /// Its machine's files (`None`: a machine this Mac has no link to).
    files: Option<ProjectLink>,
}

impl SessionConnector for FarPane {
    fn machine(&self) -> Option<&str> {
        Some(&self.host)
    }

    fn far_files(&self) -> Option<ProjectLink> {
        self.files.clone()
    }

    fn drop_route(&self, project: &str, target: &SessionRef) -> DropRoute {
        self.conn.drop_route(project, target)
    }

    fn connect(&self, project: &str, target: &SessionRef, retry: RetryPolicy) -> Result<Connected, ConnectFailure> {
        let c = app_session::retry_connect(self.conn.as_ref(), project, target, retry)?;
        pane_session::wire(c.conn, c.events, Size::new(c.size.cols, c.size.rows), self.name.clone())
            .map_err(ConnectFailure::Message)
    }
}
