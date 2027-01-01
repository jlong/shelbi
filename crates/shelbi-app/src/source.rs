//! The seam between a client's views and every read they make of a project.
//!
//! A window shows one project, named by a [`ProjectKey`] (its name and where
//! it lives: this machine, or a host reached over SSH). It owns a
//! [`ProjectHandle`]: the key, an `Arc<dyn` [`ProjectSource`]`>` its views ask
//! for every read of the project, and a [`ProjectLink`] for everything that
//! isn't a read (mutations and session ops, change and layout subscriptions,
//! the session connector). Views never call a `shelbi_state` or
//! `shelbi_orchestrator` reader for the project directly, so a window for a
//! project on another machine can draw the same views by swapping the source
//! and link behind them.
//!
//! The local source (`shelbi_orchestrator::source::LocalSource`) lives beside
//! the readers it wraps, since this crate must not depend on the orchestrator;
//! it is also what a far machine's `shelbi relay` answers a remote window's
//! queries with (over the `query` service, whose messages are [`wire`]), so
//! local and remote answers come from the same code. A project on another
//! machine is read by [`remote::RemoteSource`], which asks that machine's
//! relay; its link ([`ProjectLink::remote`]) subscribes and commands over the
//! same relay channel. The local link uses this machine's daemon sockets, as
//! the clients always have.
//!
//! What stays the viewer's own, and so is never asked of a source: the user
//! config (`load_user_config` / `update_user_config`), window state, recent
//! remotes, the update check, feedback, and bootstrap / discovery.
//!
//! Every query is blocking, like the readers it replaces, and runs where they
//! ran: off the UI thread, on a background executor or a worker thread. A
//! query whose reader returns a `Result` answers `Result<_, String>`: every
//! caller showed the error as text, and text crosses a wire as it is.

pub mod answers;
pub mod lenient;
pub mod remote;
pub mod wire;

use std::fmt;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::Receiver;
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use shelbi_core::Reachability;
use shelbi_proto::control::{ExpectedState, ReviewSessionOp, Stream, WorkspaceSessionOp};
use shelbi_state::agents_config::AgentsConfig;
use shelbi_state::changelog::ChangelogStamp;
use shelbi_state::keymap::{KeymapDiagnostic, Keymaps};
use shelbi_state::workflow_config::WorkflowConfig;
use shelbi_state::{ErrorLogEntry, LayoutEvent, ZenModeState};

pub use answers::{
    FolderReview, ResultOpenInfo, ResultRound, ReviewOpenInfo, ReviewOpenTarget, ReviewSlot, ReviewSlotOccupant,
    WorkspaceDetails,
};

use crate::activity::{ActivityData, ProjectInfo};
use crate::board::{BoardRead, ClosedPage};
use crate::board_search::{SearchClient, SearchFailure, SearchPage, SearchWorker};
use crate::changelog::ChangelogData;
use crate::changes::{ChangeSubscription, ChangeWake};
use crate::command::EditItem;
use crate::exec::{ExecError, ExecOutcome, Mutation};
use crate::launch::TailnetPeer;
use crate::layout_sub::LayoutSubscription;
use crate::session::Connector;
use crate::settings::store::WriteFailure;
use crate::settings::summary::ProjectSummary;
use crate::settings::properties::CodeHost;
use crate::settings::workflow_editor::ProjectGit;
use crate::settings::workspaces::PoolIndex;
use crate::view::{MachinesModel, SidebarModel};

// ---------------------------------------------------------------------------
// Keys
// ---------------------------------------------------------------------------

/// Where a project lives.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum ProjectOrigin {
    /// This machine's Shelbi.
    Local,
    /// The Shelbi on `host`, reached over SSH (`host` as the user typed it).
    Remote { host: String },
}

/// A project as a window names it: its name and where it lives. Everything
/// a client keys by project (feeds, window slots, saved view state) keys by
/// this, so a remote project named like a local one never shares their state.
///
/// Serializes as the bare name for a local project (what the window session
/// file has always held, so an existing file reads unchanged) and as
/// `{"host": .., "name": ..}` for a remote one.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ProjectKey {
    pub origin: ProjectOrigin,
    pub name: String,
}

impl ProjectKey {
    /// `name` on this machine.
    pub fn local(name: impl Into<String>) -> Self {
        ProjectKey {
            origin: ProjectOrigin::Local,
            name: name.into(),
        }
    }

    /// `name` on `host`.
    pub fn remote(host: impl Into<String>, name: impl Into<String>) -> Self {
        ProjectKey {
            origin: ProjectOrigin::Remote { host: host.into() },
            name: name.into(),
        }
    }

    pub fn is_local(&self) -> bool {
        self.origin == ProjectOrigin::Local
    }

    /// The host a remote project lives on.
    pub fn host(&self) -> Option<&str> {
        match &self.origin {
            ProjectOrigin::Local => None,
            ProjectOrigin::Remote { host } => Some(host),
        }
    }

    /// Where this machine keeps the client's own state for the project (its
    /// saved view state): a local project's state directory, or for a remote
    /// one `~/.shelbi/remote/<host>/<project>/` here, never on the far side.
    pub fn state_dir(&self) -> shelbi_core::Result<PathBuf> {
        match &self.origin {
            ProjectOrigin::Local => shelbi_state::project_dir(&self.name),
            ProjectOrigin::Remote { host } => Ok(shelbi_state::shelbi_home()?
                .join("remote")
                .join(path_part(host))
                .join(path_part(&self.name))),
        }
    }
}

/// `part` as one path component: a separator or a leading dot can't climb
/// out of `~/.shelbi/remote/`.
fn path_part(part: &str) -> String {
    let safe: String = part
        .chars()
        .map(|c| if c == '/' || c == '\\' { '_' } else { c })
        .collect();
    match safe.strip_prefix('.') {
        Some(rest) => format!("_{rest}"),
        None => safe,
    }
}

impl fmt::Display for ProjectKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.origin {
            ProjectOrigin::Local => f.write_str(&self.name),
            ProjectOrigin::Remote { host } => write!(f, "{}:{}", host, self.name),
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(untagged)]
enum KeyForm {
    Local(String),
    Remote { host: String, name: String },
}

impl Serialize for ProjectKey {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match &self.origin {
            ProjectOrigin::Local => KeyForm::Local(self.name.clone()),
            ProjectOrigin::Remote { host } => KeyForm::Remote {
                host: host.clone(),
                name: self.name.clone(),
            },
        }
        .serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for ProjectKey {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Ok(match KeyForm::deserialize(deserializer)? {
            KeyForm::Local(name) => ProjectKey::local(name),
            KeyForm::Remote { host, name } => ProjectKey::remote(host, name),
        })
    }
}

// ---------------------------------------------------------------------------
// Reads
// ---------------------------------------------------------------------------

/// One Activity read: the newest `window` lines of the event log with their
/// task titles resolved, and the project config the feed is drawn with.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ActivityWindow {
    pub info: ProjectInfo,
    pub data: ActivityData,
    /// More titles wait than one pass resolves: reading again soon fills
    /// them in (a batch a pass).
    pub more_titles: bool,
}

/// Every read a client's views make of one project, each returning what the
/// reader it stands for returns. Blocking: call it off the UI thread.
///
/// A source answers for exactly one project, [`ProjectSource::key`].
pub trait ProjectSource: Send + Sync {
    /// The project this source answers for.
    fn key(&self) -> &ProjectKey;

    // --- sidebar and project ---------------------------------------------

    /// The sidebar model (`read_sidebar_model`): `None` when the project
    /// doesn't load.
    fn sidebar(&self) -> Option<SidebarModel>;
    /// The config-only sidebar skeleton a first frame paints
    /// (`read_config_skeleton`).
    fn config_skeleton(&self) -> Option<SidebarModel>;
    /// Whether the project's config loads.
    fn project_exists(&self) -> bool;
    /// The project section of Settings ▸ General.
    fn project_summary(&self) -> Result<ProjectSummary, String>;
    /// The files Open in editor offers (the palette's edit targets).
    fn edit_targets(&self) -> Vec<EditItem>;

    // --- board -------------------------------------------------------------

    /// The open board (`shelbi_app::board::read_open_board`).
    fn open_board(&self) -> BoardRead;
    /// The newest page of closed issues (`read_closed_page`); `Err` says why
    /// there's none.
    fn closed_page(&self) -> Result<ClosedPage, String>;
    /// [`closed_page`](Self::closed_page) for the user's Retry
    /// (`retry_closed_page`).
    fn retry_closed_page(&self) -> Result<ClosedPage, String>;
    /// The page of closed issues after `cursor` (the done column's "load
    /// more"): a live fetch from the tracker.
    fn more_closed(&self, cursor: &str) -> Result<ClosedPage, String>;
    /// Page `page` (1-based) of the tracker's search for `query`.
    fn search(&self, query: &str, page: u32) -> Result<SearchPage, SearchFailure>;
    /// Issue `id`'s `(status, revision)` as the store has it now: what a
    /// mutation sent without a client snapshot expects.
    fn issue_state(&self, id: &str) -> Option<ExpectedState>;

    // --- activity and history ----------------------------------------------

    /// The Activity feed's newest `window` lines. A read whose titles wait on
    /// the tracker answers twice: `early` with the titles already at hand,
    /// then the return value once the tracker answers. The source keeps the
    /// title cache between reads, so each read only resolves ids it hasn't
    /// seen. The feed's filter is the view's and applies to what comes back.
    fn activity_window(&self, window: usize, early: &mut dyn FnMut(ActivityWindow)) -> ActivityWindow;
    /// The Changelog, or `None` when its directory's stamp still equals
    /// `unless` (nothing changed since the read that stamp came from).
    fn changelog(&self, unless: Option<&ChangelogStamp>) -> Option<ChangelogData>;
    /// The error log, newest first, each with whether it is unread.
    fn errors(&self) -> Result<Vec<(ErrorLogEntry, bool)>, String>;
    /// The project's Zen Mode state.
    fn zen_state(&self) -> Result<ZenModeState, String>;

    // --- workspaces and machines -------------------------------------------

    /// Workspace `ws`'s details (its machine, worktree, branch and task).
    fn workspace_details(&self, ws: &str) -> Result<WorkspaceDetails, String>;
    /// How to open `task`'s review: serving on a slot, or still queued.
    fn review_open_target(&self, task: &str) -> Result<ReviewOpenTarget, String>;
    /// Every review slot with what's loaded on it.
    fn review_slots(&self) -> Result<Vec<ReviewSlot>, String>;
    /// The Machines page.
    fn machines(&self) -> Result<MachinesModel, String>;
    /// The project's active awareness jobs (the Jobs screen).
    fn jobs(&self) -> crate::jobs::JobsRead;
    /// Cancel job `id` (`shelbi job cancel`): a running command is sent
    /// SIGTERM. Off the UI thread.
    fn cancel_job(&self, id: &str) -> Result<(), String>;
    /// What job `row`'s sheet shows ([`crate::jobs::open_sheet`]): attached to
    /// its live terminal, or its saved output. Blocking.
    fn open_job(&self, row: &crate::jobs::JobRow) -> crate::jobs::SheetLoad;
    /// The project's pending reminders and the ones that fired (the
    /// Reminders screen).
    fn reminders(&self) -> crate::reminders::RemindersRead;
    /// Cancel pending reminder `id` (`shelbi remind cancel`). Off the UI
    /// thread.
    fn cancel_reminder(&self, id: &str) -> Result<(), String>;
    /// Whether `host` answers over SSH, probed from the project's machine
    /// (the machine that would run agents there).
    fn machine_reachability(&self, host: &str) -> Reachability;
    /// The tailnet's machines Add machine offers, as the project's machine
    /// sees them ([`crate::launch::tailnet_peers`]). Empty when there's nothing
    /// to offer, which includes a far Shelbi too old to know the question: the
    /// form then shows nothing about Tailscale.
    fn tailnet_peers(&self) -> Vec<TailnetPeer>;

    // --- config ------------------------------------------------------------

    /// The project's workflows and statuses.
    fn workflow_config(&self) -> Result<WorkflowConfig, String>;
    /// The project's git settings the workflow editor shows (read with the
    /// workflow config's project YAML).
    fn project_git(&self) -> ProjectGit;
    /// What the project's Git and GitHub are, for Settings ▸ Project's Code
    /// host ([`CodeHost::read`], on the project's machine). `None` when it
    /// couldn't be looked at, which includes a far Shelbi too old to know the
    /// question: the page then warns about nothing.
    fn code_host(&self) -> Option<CodeHost>;
    /// The project's agents.
    fn agents_config(&self) -> Result<AgentsConfig, String>;
    /// The project's machines and workspaces (Settings ▸ Workspaces).
    fn workspaces_config(&self) -> Result<PoolIndex, String>;
    /// The key bindings in effect for the project and what the loader
    /// refused. Locally that's `keys.yaml` with the project's overlay.
    fn project_keymap(&self) -> (Keymaps, Vec<KeymapDiagnostic>);
}

/// A [`SearchClient`] over a project source, for the board's
/// [`SearchWorker`].
pub struct SourceSearch(pub Arc<dyn ProjectSource>);

impl SearchClient for SourceSearch {
    fn search(&self, _project: &str, query: &str, page: u32) -> Result<SearchPage, SearchFailure> {
        self.0.search(query, page)
    }
}

impl SearchWorker {
    /// The board search worker over `source`'s search.
    pub fn over(source: Arc<dyn ProjectSource>) -> SearchWorker {
        let project = source.key().name.clone();
        SearchWorker::spawn(project, Arc::new(SourceSearch(source)))
    }
}

// ---------------------------------------------------------------------------
// Everything that isn't a read
// ---------------------------------------------------------------------------

/// A window's handle to everything about its project that isn't a read:
/// issue mutations and the daemon's review / workspace session ops, the
/// change and layout subscriptions that wake its feed, and the connector its
/// terminal panes attach through. Cheap to clone.
///
/// The local link uses this machine's daemon sockets; a remote one
/// ([`ProjectLink::remote`]) the host's relay channel.
#[derive(Clone)]
pub struct ProjectLink {
    key: ProjectKey,
    sessions: Arc<dyn Connector>,
    /// The host's relay channel, for a project on another machine.
    relay: Option<Arc<dyn remote::RelayLink>>,
}

/// Asks the far daemon one request ([`ProjectLink::far_talk`]).
pub(crate) type FarAsk<'a> =
    dyn FnMut(&crate::far::Request) -> Result<crate::far::Reply, shelbi_client::ClientError> + 'a;

impl fmt::Debug for ProjectLink {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProjectLink").field("key", &self.key).finish_non_exhaustive()
    }
}

impl ProjectLink {
    /// The link to `name` on this machine, its panes attaching through
    /// `sessions`.
    pub fn local(name: impl Into<String>, sessions: Arc<dyn Connector>) -> Self {
        ProjectLink {
            key: ProjectKey::local(name),
            sessions,
            relay: None,
        }
    }

    /// The link to `name` on `relay`'s host: subscriptions and commands over
    /// that host's relay channel, its panes attaching through `sessions`.
    pub fn remote(name: impl Into<String>, relay: Arc<dyn remote::RelayLink>, sessions: Arc<dyn Connector>) -> Self {
        ProjectLink {
            key: ProjectKey::remote(relay.host(), name),
            sessions,
            relay: Some(relay),
        }
    }

    /// A `control` client on the far daemon, for a remote link.
    fn far_control(relay: &dyn remote::RelayLink, project: &str) -> Result<shelbi_client::ControlClient, ExecError> {
        Self::far_client(relay, project).map_err(|e| ExecError::Backend(format!("{}: {e}", relay.host())))
    }

    /// [`Self::far_control`], with the client's own error.
    fn far_client(
        relay: &dyn remote::RelayLink,
        project: &str,
    ) -> Result<shelbi_client::ControlClient, shelbi_client::ClientError> {
        use shelbi_client::transport::Transport;
        let stream = relay.open_service(shelbi_proto::RelayService::Control {
            project: project.to_string(),
        })?;
        let (reader, writer, _shutdown) = Box::new(stream).split()?;
        let reader: Box<dyn std::io::Read + Send> = reader;
        shelbi_client::ControlClient::over(reader, writer, shelbi_state::CLIENT_VERSION)
    }

    /// Read a far daemon's reply to `request`. Parts this build doesn't know
    /// are left out of one that is only shown ([`lenient`]).
    fn read_reply(request: &crate::far::Request, body: serde_json::Value) -> serde_json::Result<crate::far::Reply> {
        if !lenient::reads_loosely(request) {
            return serde_json::from_value(body);
        }
        // The reply's own kind stays.
        lenient::from_slice(&serde_json::to_vec(&body)?, 1)
    }

    /// Run one request on a remote project's far daemon. One that is on its way
    /// out refuses new work, so wait and send it to the one that replaces it,
    /// over a fresh `control` stream each time.
    fn on_far_daemon<T>(
        relay: &dyn remote::RelayLink,
        project: &str,
        send: impl FnMut(&mut shelbi_client::ControlClient) -> Result<T, ExecError>,
    ) -> Result<T, ExecError> {
        crate::exec_daemon::retry_through_drain(|| Self::far_control(relay, project), send)
    }

    pub fn key(&self) -> &ProjectKey {
        &self.key
    }

    /// What a remote project's machine and this one have in common
    /// ([`crate::launch::window`]); `None` for a project here, which has
    /// everything.
    pub fn agreement(&self) -> Option<Arc<crate::launch::window::WindowAgreement>> {
        self.relay.as_ref()?.agreement()
    }

    /// The connector the project's terminal panes attach through.
    pub fn sessions(&self) -> Arc<dyn Connector> {
        self.sessions.clone()
    }

    /// Subscribe to the daemon's change notes for the project; `connected`
    /// says whether the subscription is open.
    ///
    /// A remote link's wakes come from the far hub's change lines and the far
    /// daemon's `Changed` notes, plus [`ChangeWake::Reload`] when the far
    /// daemon asks its clients to reload; `connected` follows the far change
    /// stream.
    pub fn subscribe_changes(&self, connected: Arc<AtomicBool>) -> (ChangeSubscription, Receiver<ChangeWake>) {
        match &self.relay {
            None => crate::changes::spawn_observed(&self.key.name, connected),
            Some(relay) => remote::subscribe_changes(relay.clone(), &self.key.name, connected),
        }
    }

    /// Subscribe to the daemon's layout events for the project (a review
    /// slot opening or closing).
    pub fn subscribe_layout(&self) -> (LayoutSubscription, Receiver<LayoutEvent>) {
        match &self.relay {
            None => crate::layout_sub::spawn(&self.key.name),
            Some(relay) => remote::subscribe_layout(relay.clone(), &self.key.name),
        }
    }

    /// Subscribe to the project's docs change: documents changed, the sync
    /// status, a `shelbi docs open` ([`crate::docs_sub`]).
    pub fn subscribe_docs(&self) -> (ChangeSubscription, Receiver<crate::docs_sub::DocsWake>) {
        match &self.relay {
            None => crate::docs_sub::spawn(&self.key.name),
            Some(relay) => remote::subscribe_docs(relay.clone(), &self.key.name),
        }
    }

    /// Whether this link reaches a project on another machine.
    pub fn is_remote(&self) -> bool {
        self.relay.is_some()
    }

    /// The project's orchestrator window title, asked of its session without
    /// attaching (the session protocol's `info`): this machine's session
    /// socket, or over the host's relay for a remote project. `None` when it
    /// isn't running or has set no title. Blocking.
    pub fn orchestrator_title(&self) -> Option<String> {
        match &self.relay {
            None => crate::session::remote::local_orchestrator_title(&self.key.name),
            Some(relay) => crate::session::remote::orchestrator_title_over(&**relay, &self.key.name),
        }
    }

    /// Run an issue mutation, expecting the issue at `expected` (`None`: no
    /// expectation). Answers the issue's state right after the change.
    pub fn mutate(
        &self,
        mutation: &Mutation,
        expected: Option<ExpectedState>,
        on_line: &mut dyn FnMut(Stream, &str),
    ) -> Result<Option<ExpectedState>, ExecError> {
        match &self.relay {
            None => crate::exec_daemon::execute_mutation_expecting(mutation, expected, on_line),
            Some(relay) => Self::on_far_daemon(&**relay, &self.key.name, |client| {
                crate::exec_daemon::mutate_over(client, mutation, expected.clone(), on_line)
            }),
        }
    }

    /// [`Self::mutate`], waiting at most `deadline` for the answer: a daemon
    /// that takes the request and never replies is [`ExecError::NoAnswer`].
    /// The caller gets exactly one result. A later answer is dropped (a read
    /// shows what it did), and the thread stays parked on the silent daemon
    /// until its connection closes. The request's expected state still guards
    /// anything that thread resends after the deadline.
    pub fn mutate_within(
        &self,
        deadline: Duration,
        mutation: &Mutation,
        expected: Option<ExpectedState>,
    ) -> Result<Option<ExpectedState>, ExecError> {
        let (tx, rx) = std::sync::mpsc::channel();
        let link = self.clone();
        let mutation = mutation.clone();
        std::thread::spawn(move || {
            let _ = tx.send(link.mutate(&mutation, expected, &mut |_stream, _line| {}));
        });
        rx.recv_timeout(deadline).unwrap_or(Err(ExecError::NoAnswer))
    }

    /// Add the issue [`Mutation::AddIssue`] describes and answer with the id
    /// the daemon created (`None` from a daemon that doesn't report one).
    pub fn add_issue(
        &self,
        mutation: &Mutation,
        on_line: &mut dyn FnMut(Stream, &str),
    ) -> Result<Option<String>, ExecError> {
        match &self.relay {
            None => crate::exec_daemon::add_issue(mutation, on_line),
            Some(relay) => Self::on_far_daemon(&**relay, &self.key.name, |client| {
                crate::exec_daemon::add_issue_over(client, mutation, on_line)
            }),
        }
    }

    /// Type `text` into the project's orchestrator session (a paste, then
    /// Return), on this machine or over the host's relay. Blocking.
    pub fn message_orchestrator(&self, text: &str) -> Result<(), crate::new_task::HandoffError> {
        use crate::new_task::OrchestratorMessenger;
        match &self.relay {
            None => crate::new_task::SessionMessenger.send(&self.key.name, text),
            Some(relay) => crate::session::remote::message_orchestrator_over(&**relay, &self.key.name, text),
        }
    }

    /// Quit the project on the far daemon (its agents stop; the far Shelbi
    /// keeps running), for a remote link: the relay allows Quit Project only
    /// for the window's own project. `None` for a local link, whose client
    /// quits through its own control connection.
    pub fn quit_far_project(&self) -> Option<Result<(), String>> {
        self.quit_far_sibling(&self.key.name)
    }

    /// Quit `project`, another project on this link's far machine (Close All
    /// Other Projects in a remote window): over a control stream opened for
    /// `project` itself, which the relay lets quit its own project. `None`
    /// for a local link.
    pub fn quit_far_sibling(&self, project: &str) -> Option<Result<(), String>> {
        let relay = self.relay.as_ref()?;
        Some(
            Self::far_control(&**relay, project)
                .map_err(|e| e.to_string())
                .and_then(|mut client| {
                    client
                        .quit_project(project)
                        .map_err(|e| format!("{}: {e}", relay.host()))
                }),
        )
    }

    /// Ask the daemon to start or stop review `task`'s sessions.
    pub fn review_session(&self, task: &str, op: ReviewSessionOp, on_line: &mut dyn FnMut(Stream, &str)) -> ExecOutcome {
        match &self.relay {
            None => crate::exec_daemon::review_session(&self.key.name, task, op, on_line),
            Some(relay) => Self::on_far_daemon(&**relay, &self.key.name, |client| {
                crate::exec_daemon::review_session_over(client, &self.key.name, task, op.clone(), on_line)
            }),
        }
    }

    /// Write a config save planned by Settings (`SaveConfig`): the project's
    /// daemon checks each file is as the plan read it and writes the plan,
    /// or refuses it whole. A local project's daemon when it's running (with
    /// none, nothing else writes through it, and the plan is written here);
    /// a remote project's far daemon, whose refusal names the host.
    /// Blocking.
    pub fn save_config(&self, plan: &shelbi_state::config_write::Plan) -> Result<(), WriteFailure> {
        match &self.relay {
            None => crate::settings::store::save_here(&self.key.name, plan),
            Some(relay) => {
                relay.allows(crate::launch::window::SETTINGS).map_err(WriteFailure::Failed)?;
                let host = crate::remote_window::bare_host(relay.host()).to_string();
                crate::settings::store::through_drain(
                    || Self::far_control(&**relay, &self.key.name).map_err(|e| WriteFailure::Failed(e.to_string())),
                    |client| crate::settings::store::send_save(client, &self.key.name, plan, Some(host.clone())),
                )
            }
        }
    }

    /// Run one of the app's requests on a remote project's far daemon
    /// ([`crate::far`]): a workspace or machine change, a machine check, an
    /// editor session. `Err` for a local link (its client runs these
    /// itself) and when the far daemon can't be asked. Blocking.
    pub fn far_request(&self, request: &crate::far::Request) -> Result<crate::far::Reply, String> {
        let relay = self.relay.as_ref().ok_or_else(|| "not a project on another machine".to_string())?;
        Self::far_request_over(&**relay, &self.key.name, request)
    }

    /// [`Self::far_request`] for `project` over `relay`.
    pub(crate) fn far_request_over(
        relay: &dyn remote::RelayLink,
        project: &str,
        request: &crate::far::Request,
    ) -> Result<crate::far::Reply, String> {
        relay.allows(crate::window_features::of_request(request))?;
        let host = relay.host().to_string();
        let asked = shelbi_proto::control::AppRequest {
            request_id: 1,
            project: project.to_string(),
            body: serde_json::to_value(request).map_err(|e| e.to_string())?,
        };
        let body = Self::on_far_daemon(relay, project, |client| {
            client
                .app_request(&asked)
                .map_err(|e| crate::exec_daemon::map_client_err(e).with_host(&host))
        })
        .map_err(|e| e.to_string())?;
        Self::read_reply(request, body).map_err(|e| format!("{host} answered something this build can't read: {e}"))
    }

    /// Run `talk` with a way to ask the far daemon one request after another
    /// on a single connection, for a remote project: a file in pieces
    /// ([`crate::far_files`]). It keeps the client's own error, which says
    /// whether the daemon refused or the connection went. A daemon on its way
    /// out runs nothing, so `talk` starts again on the one that replaces it.
    /// Blocking.
    pub(crate) fn far_talk<T>(
        &self,
        mut talk: impl FnMut(&mut FarAsk<'_>) -> Result<T, shelbi_client::ClientError>,
    ) -> Result<T, shelbi_client::ClientError> {
        use shelbi_client::ClientError;
        use shelbi_proto::control::{AppRequest, MutationError};
        let relay = self
            .relay
            .as_ref()
            .ok_or_else(|| ClientError::Relay("not a project on another machine".into()))?;
        let bad = |e: serde_json::Error| ClientError::Io(std::io::Error::new(std::io::ErrorKind::InvalidData, e));
        shelbi_client::retry_through_drain(
            shelbi_state::DAEMON_RESTART_WINDOW,
            || Self::far_client(&**relay, &self.key.name),
            |client| {
                let mut request_id = 0;
                talk(&mut |request| {
                    relay.allows(crate::window_features::of_request(request)).map_err(ClientError::NotAgreed)?;
                    request_id += 1;
                    let body = client.app_request(&AppRequest {
                        request_id,
                        project: self.key.name.clone(),
                        body: serde_json::to_value(request).map_err(bad)?,
                    })?;
                    Self::read_reply(request, body).map_err(bad)
                })
            },
            |e| matches!(e, ClientError::Mutation(MutationError::ShuttingDown)),
        )
    }

    /// Whether the far machine can be asked now: always for a project on
    /// this one.
    pub fn is_up(&self) -> bool {
        self.relay.as_ref().is_none_or(|relay| relay.is_reachable())
    }

    /// Where files dropped on a session of this link's own machine go: that
    /// machine, for a remote project.
    pub fn host_drops(&self) -> crate::drops::DropRoute {
        use crate::drops::{DropRoute, ThroughLink};
        match &self.relay {
            None => DropRoute::Here,
            Some(relay) => DropRoute::Far(Arc::new(ThroughLink {
                link: relay.clone(),
                project: self.key.name.clone(),
                target: None,
            })),
        }
    }

    /// Start an editor session on the far machine for `file` (the far
    /// `$EDITOR`, in a terminal session there), for a remote project, and
    /// answer the session's name for [`ProjectLink::attach_named`].
    /// Blocking.
    pub fn open_far_editor(&self, file: crate::far::FarFile) -> Result<String, String> {
        let key = crate::far::fresh_editor_key();
        match self.far_request(&crate::far::Request::OpenEditor { key, file })? {
            crate::far::Reply::Editor(result) => result,
            other => Err(format!("the far daemon answered something else ({other:?})")),
        }
    }

    /// Attach to the session named `name` on a remote project's host (an
    /// editor session [`ProjectLink::open_far_editor`] started). Blocking.
    pub fn attach_named(&self, name: &str) -> Result<crate::session::Connected, crate::session::ConnectFailure> {
        match &self.relay {
            Some(relay) => crate::session::remote::attach_named_over(&**relay, name),
            None => Err(crate::session::ConnectFailure::Message(format!(
                "`{name}` isn't a session on another machine"
            ))),
        }
    }

    /// Ask the daemon to start or stop workspace `ws`'s sessions.
    pub fn workspace_session(
        &self,
        ws: &str,
        op: WorkspaceSessionOp,
        on_line: &mut dyn FnMut(Stream, &str),
    ) -> ExecOutcome {
        match &self.relay {
            None => crate::exec_daemon::workspace_session(&self.key.name, ws, op, on_line),
            Some(relay) => Self::on_far_daemon(&**relay, &self.key.name, |client| {
                crate::exec_daemon::workspace_session_over(client, &self.key.name, ws, op.clone(), on_line)
            }),
        }
    }

    /// Ask the project's daemon to make one write to its state files (the
    /// board's filter and column overrides, Zen Mode, the error log, a pane's
    /// reopen marker): this machine's, or the host's over its relay. The
    /// daemon is their single writer and tells its other clients. Blocking.
    pub fn write_state(&self, write: crate::state_write::StateWrite) -> Result<(), String> {
        self.write_state_with_progress(write, &mut |_| {})
    }

    /// [`write_state`](Self::write_state), handing `progress` each line the
    /// daemon reports for the write before it replies.
    pub fn write_state_with_progress(
        &self,
        write: crate::state_write::StateWrite,
        progress: &mut dyn FnMut(&str),
    ) -> Result<(), String> {
        match &self.relay {
            None => crate::exec_daemon::write_state_with_progress(&self.key.name, write, progress)
                .map_err(|e| e.to_string()),
            Some(relay) => {
                relay.allows(crate::window_features::of_write(&write))?;
                Self::on_far_daemon(&**relay, &self.key.name, |client| {
                    crate::exec_daemon::write_state_over_with_progress(client, &self.key.name, write.clone(), &mut *progress)
                        .map_err(|e| e.with_host(relay.host()))
                })
                .map_err(|e| e.to_string())
            }
        }
    }
}

/// What a window owns for the project it shows: the key, the source its
/// views read through, and the link for everything else. Cheap to clone.
#[derive(Clone)]
pub struct ProjectHandle {
    pub source: Arc<dyn ProjectSource>,
    pub link: ProjectLink,
}

impl fmt::Debug for ProjectHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProjectHandle").field("key", self.key()).finish_non_exhaustive()
    }
}

impl ProjectHandle {
    /// A handle over `source` and `link`, which must name the same project.
    pub fn new(source: Arc<dyn ProjectSource>, link: ProjectLink) -> Self {
        assert_eq!(source.key(), link.key(), "a project's source and link name the same project");
        ProjectHandle { source, link }
    }

    pub fn key(&self) -> &ProjectKey {
        self.source.key()
    }

    /// The project's name.
    pub fn name(&self) -> &str {
        &self.key().name
    }
}

/// A source that knows nothing and a link that reaches nothing, for tests
/// that need a window's handle for a key (a remote one included) without
/// reading or connecting.
#[cfg(any(test, feature = "test-support"))]
pub mod null {
    use super::*;
    use crate::board::BoardOutcome;
    use crate::session::{ConnectFailure, Connected, SessionRef};

    const NOTHING: &str = "a null source has nothing to read";

    impl ProjectHandle {
        /// A handle on `key` over [`NullSource`] and a link whose panes never
        /// connect.
        pub fn null(key: ProjectKey) -> ProjectHandle {
            ProjectHandle::new(
                Arc::new(NullSource { key: key.clone() }),
                ProjectLink {
                    key,
                    sessions: Arc::new(NullSessions),
                    relay: None,
                },
            )
        }
    }

    pub struct NullSessions;

    impl Connector for NullSessions {
        fn connect(&self, _project: &str, _target: &SessionRef) -> Result<Connected, ConnectFailure> {
            Err(ConnectFailure::Message(NOTHING.into()))
        }
    }

    /// Answers every query with nothing: no model, an error, or the
    /// built-in defaults.
    pub struct NullSource {
        pub key: ProjectKey,
    }

    impl ProjectSource for NullSource {
        fn key(&self) -> &ProjectKey {
            &self.key
        }
        fn sidebar(&self) -> Option<SidebarModel> {
            None
        }
        fn config_skeleton(&self) -> Option<SidebarModel> {
            None
        }
        fn project_exists(&self) -> bool {
            false
        }
        fn project_summary(&self) -> Result<ProjectSummary, String> {
            Err(NOTHING.into())
        }
        fn edit_targets(&self) -> Vec<EditItem> {
            Vec::new()
        }
        fn open_board(&self) -> BoardRead {
            BoardRead {
                project: None,
                state_snapshot: None,
                workflows: Err(NOTHING.into()),
                project_statuses: Err(NOTHING.into()),
                board: BoardOutcome::Cold { banner: None },
                estimates: None,
                sessions: None,
                membership: None,
            }
        }
        fn closed_page(&self) -> Result<ClosedPage, String> {
            Err(NOTHING.into())
        }
        fn retry_closed_page(&self) -> Result<ClosedPage, String> {
            Err(NOTHING.into())
        }
        fn more_closed(&self, _cursor: &str) -> Result<ClosedPage, String> {
            Err(NOTHING.into())
        }
        fn search(&self, _query: &str, _page: u32) -> Result<SearchPage, SearchFailure> {
            Err(SearchFailure::Unsupported)
        }
        fn issue_state(&self, _id: &str) -> Option<ExpectedState> {
            None
        }
        fn activity_window(&self, _window: usize, _early: &mut dyn FnMut(ActivityWindow)) -> ActivityWindow {
            ActivityWindow::default()
        }
        fn changelog(&self, _unless: Option<&ChangelogStamp>) -> Option<ChangelogData> {
            None
        }
        fn errors(&self) -> Result<Vec<(ErrorLogEntry, bool)>, String> {
            Ok(Vec::new())
        }
        fn zen_state(&self) -> Result<ZenModeState, String> {
            Err(NOTHING.into())
        }
        fn workspace_details(&self, _ws: &str) -> Result<WorkspaceDetails, String> {
            Err(NOTHING.into())
        }
        fn review_open_target(&self, _task: &str) -> Result<ReviewOpenTarget, String> {
            Err(NOTHING.into())
        }
        fn review_slots(&self) -> Result<Vec<ReviewSlot>, String> {
            Ok(Vec::new())
        }
        fn machines(&self) -> Result<MachinesModel, String> {
            Err(NOTHING.into())
        }
        fn jobs(&self) -> crate::jobs::JobsRead {
            crate::jobs::JobsRead::Unavailable
        }
        fn open_job(&self, _row: &crate::jobs::JobRow) -> crate::jobs::SheetLoad {
            crate::jobs::SheetLoad::Message(crate::jobs::REMOTE_TEXT.to_string())
        }
        fn cancel_job(&self, _id: &str) -> Result<(), String> {
            Err(NOTHING.into())
        }
        fn reminders(&self) -> crate::reminders::RemindersRead {
            crate::reminders::RemindersRead::Unavailable
        }
        fn cancel_reminder(&self, _id: &str) -> Result<(), String> {
            Err(NOTHING.into())
        }
        fn machine_reachability(&self, _host: &str) -> Reachability {
            Reachability::Unknown
        }
        fn tailnet_peers(&self) -> Vec<TailnetPeer> {
            Vec::new()
        }
        fn workflow_config(&self) -> Result<WorkflowConfig, String> {
            Err(NOTHING.into())
        }
        fn project_git(&self) -> ProjectGit {
            ProjectGit::default()
        }
        fn code_host(&self) -> Option<CodeHost> {
            None
        }
        fn agents_config(&self) -> Result<AgentsConfig, String> {
            Err(NOTHING.into())
        }
        fn workspaces_config(&self) -> Result<PoolIndex, String> {
            Err(NOTHING.into())
        }
        fn project_keymap(&self) -> (Keymaps, Vec<KeymapDiagnostic>) {
            shelbi_state::keymap::validate_keymaps_yaml("", None)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_local_key_serializes_as_its_bare_name_and_a_remote_one_with_its_host() {
        let local = ProjectKey::local("shelbi");
        assert_eq!(serde_json::to_string(&local).unwrap(), r#""shelbi""#);
        assert_eq!(serde_json::from_str::<ProjectKey>(r#""shelbi""#).unwrap(), local);

        let remote = ProjectKey::remote("devbox", "shelbi");
        let json = serde_json::to_string(&remote).unwrap();
        assert_eq!(json, r#"{"host":"devbox","name":"shelbi"}"#);
        assert_eq!(serde_json::from_str::<ProjectKey>(&json).unwrap(), remote);
    }

    #[test]
    fn a_remote_project_named_like_a_local_one_is_another_key() {
        let local = ProjectKey::local("shelbi");
        let remote = ProjectKey::remote("devbox", "shelbi");
        assert_ne!(local, remote);
        let set: std::collections::HashSet<_> = [local.clone(), remote.clone(), local].into();
        assert_eq!(set.len(), 2);
        assert_eq!(remote.to_string(), "devbox:shelbi");
        assert_eq!(remote.host(), Some("devbox"));
        assert!(!remote.is_local());
    }

    #[test]
    fn a_remote_projects_state_dir_is_under_this_machines_remote_dir() {
        let _env = crate::test_env::ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let home = std::env::temp_dir().join(format!("shelbi-key-{}", std::process::id()));
        let prior = std::env::var_os("SHELBI_HOME");
        std::env::set_var("SHELBI_HOME", &home);
        let dir = ProjectKey::remote("me@devbox", "shelbi").state_dir().unwrap();
        let escaped = ProjectKey::remote("../x", "../y").state_dir().unwrap();
        match prior {
            Some(p) => std::env::set_var("SHELBI_HOME", p),
            None => std::env::remove_var("SHELBI_HOME"),
        }
        assert_eq!(dir, home.join("remote").join("me@devbox").join("shelbi"));
        assert_eq!(escaped, home.join("remote").join("_._x").join("_._y"));
    }

    /// A relay whose control service takes the request and never answers
    /// (`hang`), or refuses it at once.
    struct ScriptedRelay {
        hang: bool,
    }

    impl remote::RelayLink for ScriptedRelay {
        fn host(&self) -> &str {
            "devbox"
        }
        fn is_reachable(&self) -> bool {
            true
        }
        fn silent_for(&self) -> Option<std::time::Duration> {
            self.is_reachable().then_some(std::time::Duration::ZERO)
        }
        fn open_query(&self) -> Result<shelbi_client::QueryStream, shelbi_client::ClientError> {
            Err(shelbi_client::ClientError::UnexpectedEof)
        }
        fn open_service(
            &self,
            _service: shelbi_proto::RelayService,
        ) -> Result<shelbi_client::RelayStream, shelbi_client::ClientError> {
            if self.hang {
                loop {
                    std::thread::park();
                }
            }
            Err(shelbi_client::ClientError::UnexpectedEof)
        }
        fn list_sessions(&self) -> Result<Vec<shelbi_proto::RelaySession>, shelbi_client::ClientError> {
            Ok(Vec::new())
        }
        fn open_session(&self, _short_id: &str) -> Result<shelbi_client::RelayStream, shelbi_client::ClientError> {
            Err(shelbi_client::ClientError::UnexpectedEof)
        }
    }

    fn link(hang: bool) -> ProjectLink {
        ProjectLink::remote("demo", Arc::new(ScriptedRelay { hang }), Arc::new(null::NullSessions))
    }

    fn a_move() -> Mutation {
        Mutation::MoveIssue {
            project: "demo".into(),
            id: "A".into(),
            to_status: "review".into(),
        }
    }

    #[test]
    fn a_mutation_nothing_answers_fails_at_the_deadline() {
        let at = std::time::Instant::now();
        let deadline = Duration::from_millis(50);
        let result = link(true).mutate_within(deadline, &a_move(), None);
        assert!(matches!(result, Err(ExecError::NoAnswer)), "{result:?}");
        assert!(at.elapsed() >= deadline);
        assert_eq!(ExecError::NoAnswer.to_string(), "no answer from the daemon");
    }

    #[test]
    fn a_mutation_answered_in_time_keeps_its_answer() {
        let result = link(false).mutate_within(Duration::from_secs(30), &a_move(), None);
        assert!(matches!(result, Err(ExecError::Backend(ref m)) if m.starts_with("devbox:")), "{result:?}");
    }
}
