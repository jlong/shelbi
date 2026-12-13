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

use std::path::PathBuf;
use std::sync::Arc;

use shelbi_app::panes::remote::FarProbe;
use shelbi_app::panes::{PaneId, PaneLaunch};
use shelbi_app::session::remote::{RemotePaneConnector, RemotePaneError, RemoteSessionConnector};
use shelbi_app::session::{self as app_session, ConnectFailure, GridSize, RetryPolicy, SessionRef};
use shelbi_term::Size;

use super::store::Found;
use super::{PaneFacts, PaneLink};
use crate::elements::terminal::session::{self as pane_session, Connected};
use crate::views::session_view::SessionConnector;

/// Where a far split starts when the tab knows nothing better: the far
/// side resolves it to the nearest directory that exists there (its
/// project's checkout, else its home).
const FAR_HOME: &str = "~";

/// One remote tab's panes: its machine, its project there, and the tab's
/// session connector (the host's one link).
#[derive(Clone)]
pub struct RemotePanes {
    pub host: String,
    pub project: String,
    pub sessions: Arc<RemoteSessionConnector>,
    /// The project's folder there, as the host's listing names it: where a
    /// split from the main pane starts.
    pub checkout: Option<PathBuf>,
}

impl RemotePanes {
    /// The far load menu's facts. Blocking: a request over the link.
    pub fn facts(&self) -> Result<PaneFacts, String> {
        let probe = RemotePaneConnector::attach_only(self.sessions.clone(), PaneId::fresh(&|_| false));
        let menu = probe.menu(&self.project).map_err(|e| e.to_string())?;
        Ok(PaneFacts {
            menu,
            home: PathBuf::from(FAR_HOME),
            checkout: self.checkout.clone(),
        })
    }

    /// The attach-only look at pane `id`'s far session. Blocking. A link
    /// that's down is [`Found::Unreachable`]: the pane attaches and waits for
    /// its machine, as the tab's other sessions do.
    pub fn probe(&self, id: &PaneId) -> Result<Found, String> {
        let conn = RemotePaneConnector::attach_only(self.sessions.clone(), id.clone());
        match conn.probe(&self.project) {
            Ok(FarProbe::Live) => Ok(Found::Live),
            Ok(FarProbe::Exiting) => Ok(Found::Exiting),
            Ok(FarProbe::Gone { ended }) => Ok(Found::Gone(ended)),
            Err(RemotePaneError::Unreachable(_)) => Ok(Found::Unreachable),
            Err(error) => Err(error.to_string()),
        }
    }

    /// The link for pane `id`: with `spawn`, the far side starts `launch`
    /// under its name when nothing runs there (once); without, it only
    /// attaches.
    pub fn link(&self, id: &PaneId, launch: &PaneLaunch, size: GridSize, spawn: bool) -> PaneLink {
        let conn = Arc::new(if spawn {
            RemotePaneConnector::attach_or_spawn(self.sessions.clone(), id.clone(), launch.clone(), size)
        } else {
            RemotePaneConnector::attach_only(self.sessions.clone(), id.clone())
        });
        let ender = conn.clone();
        let project = self.project.clone();
        PaneLink {
            connector: Arc::new(FarPane {
                conn,
                host: self.host.clone(),
                name: app_session::pane_session_name(&self.project, id),
            }),
            end: Arc::new(move || {
                if let Err(error) = ender.end(&project) {
                    tracing::warn!(%error, "couldn't end a far pane's session");
                }
            }),
            end_in_background: true,
        }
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
}

impl SessionConnector for FarPane {
    fn machine(&self) -> Option<&str> {
        Some(&self.host)
    }

    fn connect(&self, project: &str, target: &SessionRef, retry: RetryPolicy) -> Result<Connected, ConnectFailure> {
        let c = app_session::retry_connect(self.conn.as_ref(), project, target, retry)?;
        pane_session::wire(c.conn, c.events, Size::new(c.size.cols, c.size.rows), self.name.clone())
            .map_err(ConnectFailure::Message)
    }
}
