//! The single-process TUI shell (removing-tmux Phase 4b).
//!
//! With the `session_backend` dev flag on, `shelbi` runs this instead of
//! `exec tmux attach`: one ratatui program that owns the whole screen, a
//! sidebar on the left and a main area on the right. The main area shows a
//! session through a [`terminal_view::TerminalPane`] (the orchestrator chat and
//! each workspace agent), or a placeholder for the native views that land in
//! `rt-tui-native-views`.
//!
//! Everything runs in **one event loop**: local input, session output, model
//! snapshots, and timers. Anything that can block — here, connecting and
//! attaching to a session — runs off the UI thread (see [`session`]) and
//! reports back, because in one process a blocked call freezes every view.
//!
//! The sidebar is a renderer over shelbi-app's `SidebarModel` (built by a
//! background refresher); navigation state (selection, focus, sidebar width) is
//! shelbi-app's [`ClientState`]. This crate adds no model logic.

pub(crate) mod caps;
mod acknowledgements;
mod changelog;
mod changelog_storage;
pub(crate) mod clipboard;
mod diff_view;
mod overlays;
pub(crate) mod panes;
mod provider_chip;
mod refresh;
pub mod remote_session;
// The relaunchers moved to `shelbi_app::session::relaunch` (shared with the
// desktop app).
use shelbi_app::session::relaunch;
mod review;
mod keybindings;
mod onboarding;
pub(crate) mod session;
mod settings;
mod sidebar;
mod stray_output;
mod docs;
mod workspace;
pub(crate) mod terminal_view;

// Unix only: they assert a raw `cat` echoes key bytes verbatim, and ConPTY
// re-renders a child's output instead of passing it through.
#[cfg(all(test, unix))]
mod pty_input_tests;

use std::collections::HashMap;
use std::io::{self, Write};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use crossterm::cursor::Show;
use crossterm::event::{
    self, DisableBracketedPaste, DisableFocusChange, DisableMouseCapture, EnableBracketedPaste,
    EnableFocusChange, EnableMouseCapture, Event, KeyCode, KeyEvent, KeyModifiers,
    KeyboardEnhancementFlags, PopKeyboardEnhancementFlags, PushKeyboardEnhancementFlags,
};
use crossterm::execute;
use crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, BeginSynchronizedUpdate, EndSynchronizedUpdate,
    EnterAlternateScreen, LeaveAlternateScreen,
};
use ratatui::backend::CrosstermBackend;
use ratatui::layout::{Position, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Paragraph, Widget, Wrap};
use ratatui::Terminal;

use shelbi_app::changelog_files::Opening;
use shelbi_app::command::CommandRegistry;
use shelbi_app::exec::{Effect, Mutation};
use shelbi_app::review::{Decision, ReviewDecisions};
use shelbi_app::nav::{ClientState, Focus, View};
use shelbi_app::panes::Page;
use shelbi_app::view::SidebarModel;
use shelbi_app::CommandKind;
use shelbi_app::launch::remote::RemoteSession;
use shelbi_app::launch::SshRemote;

use shelbi_orchestrator::project_create;
use shelbi_state::keymap::{
    load_keymaps, DisplayStyle, GlobalAction, KeyChord, Keymaps, SidebarAction,
};
use shelbi_term::Size;

use crate::theme::palette;
use crate::activity::{ActivityApp, ActivityData, ActivityMetaCache};
use crate::kanban::{ClosedPageRead, ExecutorMovePersister, KanbanApp};
use crate::machines::MachinesApp;
use caps::Caps;
pub(crate) use clipboard::copy_to_clipboard;
use clipboard::OuterClipboard;
use overlays::{ActiveOverlay, OverlayEvent};
use refresh::ShellSnapshot;
use review::{ReviewAction, ReviewInterface};
use session::{gave_up_notice, LiveConnector, MainState, SessionManager, SessionRef};
use settings::workspaces::PoolReader;
use settings::{SettingsAction, SettingsShell};
use shelbi_app::settings::SettingsPage;
use shelbi_app::settings::keybindings::Change as KeysChange;
use shelbi_app::settings::workspace_form::{Outcome as PoolOutcome, PoolService};
use shelbi_app::settings::workspaces::PoolIndex;
use shelbi_core::pool::PoolError;
use shelbi_app::settings::summary::GeneralSummary;
use shelbi_app::settings::workflows::Committed;
use shelbi_app::settings::Ticket;
use shelbi_state::workflow_config::WorkflowConfig;
use sidebar::{FooterButton, RowTarget, SidebarView};
use workspace::{WorkspaceAction, WorkspaceInterface};

use std::path::PathBuf;
use std::sync::mpsc::{Receiver, Sender, TryRecvError};

/// Where Back returns to when Settings closes: the focus and the sidebar
/// selection it was opened over. (The view under it is `main_view`, which
/// Settings never changes: a review that closes meanwhile lands under it.)
#[derive(Debug, Clone, Copy)]
struct SettingsReturn {
    focus: Focus,
    selection: usize,
}

/// Where Acknowledgements' Done returns to: the view it covers, and About
/// over it again when About's link opened it (the desktop's About window
/// stays open under its Acknowledgements window).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct AckReturn {
    about: bool,
}

/// What a Settings background job sends back.
enum SettingsMsg {
    Loaded(Ticket, Box<GeneralSummary>),
    Saved(Ticket, Result<Option<shelbi_state::UserConfig>, String>),
    /// An immediate-save preference write landed (General's theme, editor
    /// or diff tool), with what the open panels' Edit / View Diff now are.
    Written(Result<shelbi_state::UserConfig, String>, Option<PanelTools>),
    /// The installed editors and diff tools, for General's pickers.
    ToolsDetected(shelbi_state::tools::DetectedTools),
    /// A look for Tailscale ended (`None`: it couldn't look).
    Tailscale(Option<shelbi_app::settings::tailscale::Reading>),
    /// What the user chose for a machine's Tailscale SSH was saved, or why not.
    SshChosen(Result<(), String>),
    /// The Workflows page's read of its project's workflow config.
    WorkflowsLoaded(Ticket, Box<Result<WorkflowConfig, String>>),
    /// One Workflows edit, applied and saved.
    WorkflowsCommitted(Ticket, Box<Committed>),
    /// A read of `keys.yaml`.
    KeysLoaded(Ticket, Result<String, String>),
    /// A save to `keys.yaml`: the file's new text, or why it failed.
    KeysSaved(Result<String, String>),
    /// The Agents page `id`'s read.
    AgentsLoaded(u64, Ticket, Box<Result<shelbi_state::agents_config::AgentsConfig, String>>),
    /// The Agents page `id`'s save.
    AgentsCommitted(u64, Box<shelbi_app::settings::agents::Committed>),
    /// The Workspaces page's read of a project's pool.
    PoolLoaded(Ticket, Result<PoolIndex, String>),
    /// A workspace request (create, save, remove) finished.
    PoolDone(Ticket, Box<Result<PoolOutcome, PoolError>>),
    /// A machine save landed.
    MachineDone(Ticket, Box<shelbi_app::settings::machine_form::Job>, Box<Result<shelbi_core::pool::MachineChange, PoolError>>),
    /// Machine form `u64`'s readiness request (check or install) finished.
    CheckDone(
        u64,
        Box<shelbi_app::settings::machine_check::ReadinessRequest>,
        Box<shelbi_app::settings::machine_check::CheckOutcome>,
    ),
    /// The workflow editor's read, save, duplicate or delete.
    Editor(Ticket, Box<settings::EditorDone>),
    /// The agent editor's read, save, duplicate or delete.
    AgentEditor(Ticket, Box<settings::AgentDone>),
    /// The Orchestrator page's read of its project's config.
    OrchestratorLoaded(Ticket, Box<Result<WorkflowConfig, String>>),
    /// The Orchestrator page's save: the config as now on disk.
    OrchestratorSaved(Ticket, Box<Result<WorkflowConfig, String>>),
    /// Restart orchestrator finished.
    OrchestratorRestarted(Ticket, Result<(), String>),
    /// The Navigation page's read of its project's config.
    NavigationLoaded(Ticket, Box<Result<WorkflowConfig, String>>),
    /// The Navigation page's save: the config as now on disk.
    NavigationSaved(Ticket, Box<Result<WorkflowConfig, String>>),
    /// The Properties page's read of its project's config.
    PropertiesLoaded(Ticket, Box<Result<WorkflowConfig, String>>),
    /// The Properties page's save: the config as now on disk.
    PropertiesSaved(Ticket, Box<Result<WorkflowConfig, String>>),
    /// What the Properties page's project has for Git and GitHub.
    CodeHostChecked(Ticket, Option<shelbi_app::settings::properties::CodeHost>),
    /// The Issues page's read of its project's config.
    IssuesLoaded(Ticket, Box<Result<WorkflowConfig, String>>),
    /// A piece of the Issues page's work, for a project.
    Tracker(String, Box<settings::issues::TrackerDone>),
    /// Workflows' Sync now, for a project.
    StatusesSynced(String, shelbi_app::tracker_connect::StatusSync),
    /// A piece of the Documentation page's work, for a project and the page's
    /// generation.
    Docs(String, u64, Box<shelbi_app::settings::docs::DocsDone>),
    /// A piece of Settings ▸ Changelog's work, for a project.
    Changelog(String, Box<shelbi_app::changelog_storage::StorageDone>),
    /// A piece of the Changelog page's set-up work, for a project.
    ChangelogSetup(String, Box<shelbi_app::changelog_storage::StorageDone>),
    /// A piece of Settings ▸ Phones' work.
    Phones(Box<shelbi_app::settings::phones::PhonesDone>),
}

/// Where Settings ▸ Phones works: this computer's phones and
/// `authorized_keys` in production, a refusal in tests (which must never
/// touch the user's `~/.ssh`).
pub(crate) type PhonesEnvFor =
    Arc<dyn Fn() -> Result<shelbi_app::settings::phones::PhonesEnv, String> + Send + Sync>;

/// How the Changelog's storage asks a project's hub: this machine's in
/// production, a refusal (or a test's fake) in tests.
pub(crate) type ChangelogAskFor = Arc<dyn Fn(&str) -> shelbi_app::changelog_storage::Ask + Send + Sync>;

/// The tracker service for a project (Settings ▸ Issues, Workflows' Sync
/// now): this machine's in production, a test's fake.
pub(crate) type TrackerServiceFor =
    Arc<dyn Fn(&str) -> shelbi_app::settings::tracker::TrackerService + Send + Sync>;

/// Where the Documentation page's work goes for a project (Settings ▸ Documentation): its
/// config store and its hub docs service. This machine's in production, a
/// test's fake.
pub(crate) type DocsPortsFor = Arc<
    dyn Fn(&str) -> (shelbi_app::settings::store::Store, shelbi_app::settings::docs::Ask) + Send + Sync,
>;

/// Looks for Tailscale (blocking; run off the UI thread). Production reads
/// the machine; a test's finds nothing unless it says so.
type TailscaleReader = Arc<dyn Fn() -> Option<shelbi_app::settings::tailscale::Reading> + Send + Sync>;

/// Reads the General summary for a project (blocking; run off the UI thread).
type SettingsReader = Arc<dyn Fn(Option<&str>) -> GeneralSummary + Send + Sync>;

/// Runs New task's create in `project` (the daemon's add, then the
/// orchestrator hand-off): [`shelbi_app::new_task::create_live`], or a
/// test's recorder. Called off the UI thread.
type NewTaskRunner = Arc<
    dyn Fn(&str, &shelbi_app::new_task::CreateRequest) -> Result<shelbi_app::new_task::Created, String>
        + Send
        + Sync,
>;

/// Reads a project's workflow config for Settings ▸ Workflows (blocking; run
/// off the UI thread).
type WorkflowsReader = Arc<dyn Fn(&str) -> Result<WorkflowConfig, String> + Send + Sync>;

/// Looks at a project's code host for Settings ▸ Project (blocking; run off
/// the UI thread): it starts `git` and `gh` in production, and answers
/// nothing under test unless a test says so.
type CodeHostReader = Arc<dyn Fn(&str) -> Option<shelbi_app::settings::properties::CodeHost> + Send + Sync>;

/// Restarts a project's orchestrator for Settings ▸ Orchestrator (blocking;
/// run off the UI thread): this machine's daemon in production, a recorder
/// under test (no test reaches a daemon).
type OrchestratorRestarter = Arc<dyn Fn(&str) -> Result<(), String> + Send + Sync>;

/// Detects the installed editors and diff tools (blocking; run off the UI
/// thread). `true` scans again rather than taking the cached scan.
type ToolsReader = Arc<dyn Fn(bool) -> shelbi_state::tools::DetectedTools + Send + Sync>;

/// What an open workspace or review panel's Edit and View Diff are under a
/// config: the editor's name ("Edit in Zed") and which open an app.
#[derive(Debug, Clone, PartialEq, Eq)]
struct PanelTools {
    editor_name: String,
    apps: shelbi_state::AppTools,
    /// The editor an Edit *pane* runs (`editor:` when a command, else
    /// `$EDITOR` / vim): a remote workspace's Edit, which can't open an app.
    pane_editor_name: String,
}

/// [`PanelTools`] for `project` under `cfg` (blocking: reads the project, for
/// its `review.diff_command`, which View Diff runs before `diff_tool:`).
type PanelToolsReader = Arc<dyn Fn(&str, &shelbi_state::UserConfig) -> PanelTools + Send + Sync>;

/// `keys.yaml` for the Keybindings page: the file on disk in production, an
/// in-memory one under test (no test touches the real `~/.shelbi`). Every
/// call blocks; the shell runs reads and saves off the UI thread.
pub(crate) trait KeysStore: Send + Sync {
    /// The file's text (missing: empty).
    fn read(&self, project: Option<&str>) -> Result<String, String>;
    /// Apply `change` to the file as it is now and write it; its new text.
    fn save(&self, change: &KeysChange, project: Option<&str>) -> Result<String, String>;
    /// The file's path for an editor, created as a comments-only stub when
    /// missing.
    fn ensure(&self) -> Result<PathBuf, String>;
}

/// The real `~/.shelbi/keys.yaml`.
#[cfg(not(test))]
struct DiskKeys;

#[cfg(not(test))]
impl KeysStore for DiskKeys {
    fn read(&self, project: Option<&str>) -> Result<String, String> {
        shelbi_app::settings::keybindings::read_keys(project)
    }

    fn save(&self, change: &KeysChange, project: Option<&str>) -> Result<String, String> {
        change.save(project)
    }

    fn ensure(&self) -> Result<PathBuf, String> {
        shelbi_app::settings::keybindings::ensure_keys_file()
    }
}

/// Reads a project's agents for Settings ▸ Agents (blocking; run off the UI
/// thread).
type AgentsReader =
    Arc<dyn Fn(&str) -> Result<shelbi_state::agents_config::AgentsConfig, String> + Send + Sync>;

/// Resolved inputs the shell needs to build a [`ReviewInterface`], read off the
/// UI thread (board + project config lookups).
struct ReviewOpenParams {
    task_id: String,
    slot: String,
    worktree: String,
    editor_name: String,
    /// Which of Edit and View Diff open an app.
    apps: shelbi_state::AppTools,
    has_review_url: bool,
    /// The reviewed task, for the panel's title / description preview and the
    /// full-description popover (`None` when the store couldn't produce it).
    /// Boxed — it's large — so [`ResolvedReview`]'s variants stay balanced.
    task: Option<Box<shelbi_state::IssueFile>>,
}

/// How a review-open resolve landed off the UI thread (`rt-tui-review-load-queued`):
/// the task is already on a slot (open the interface) or still queued (pick a
/// free slot to load it onto).
enum ResolvedReview {
    /// Already serving — build the native interface with these inputs.
    Serving(ReviewOpenParams),
    /// Queued — offer every review slot: a free one loads, an occupied one
    /// bumps its issue back to the queue (`bump-queued-review`). None means no
    /// review workspace is configured. `title` is the card title the picker
    /// shows.
    Queued {
        title: String,
        slots: Vec<crate::overlay::review_confirm::Slot>,
    },
    /// A result issue: the result card, with no slot to load.
    Result(Box<shelbi_app::review::result::ResultInfo>),
}

/// The daemon-facing review operations the shell runs off its UI thread, behind
/// a trait so the queued-load flow is testable with a stubbed daemon
/// (`rt-tui-review-load-queued`).
trait ReviewBackend: Send + Sync {
    /// Resolve how to open `task`: serving on a slot, or queued with the free
    /// slots to pick from. Blocking board/config reads.
    fn resolve(&self, project: &str, task: &str) -> Result<ResolvedReview, String>;
    /// Load a queued `task` onto the free review `workspace` through the daemon
    /// (checkout + boot + health-check + agent). Blocking.
    fn load(&self, project: &str, task: &str, workspace: &str) -> Result<(), String>;
    /// Bump a queued `task` onto the occupied review `workspace` through the
    /// daemon: at once when its agent is idle, else the hub waits for its turn
    /// to end (`bump-queued-review`). Blocking.
    fn bump(&self, project: &str, task: &str, workspace: &str) -> Result<shelbi_app::review::Bumped, String>;
    /// Stop `task`'s pending bump onto `workspace`, or dismiss its failure.
    /// Blocking.
    fn cancel_bump(&self, project: &str, task: &str, workspace: &str) -> Result<(), String>;
    /// Run a decision on a review through the daemon (the gated merge for an
    /// approve). Blocking.
    fn decide(&self, m: &Mutation) -> Result<(), String>;
    /// Ask the daemon to end a decided review's content sessions. Blocking.
    fn close(&self, project: &str, task: &str) -> Result<(), String>;
}

/// The production [`ReviewBackend`]: resolve through the orchestrator's
/// board-derived state and load through the daemon control socket.
struct DaemonReviewBackend;

impl ReviewBackend for DaemonReviewBackend {
    fn resolve(&self, project: &str, task: &str) -> Result<ResolvedReview, String> {
        use shelbi_orchestrator::review_session::ReviewOpenTarget;
        match shelbi_orchestrator::review_session::review_open_target(project, task)
            .map_err(|e| e.to_string())?
        {
            ReviewOpenTarget::Serving(info) => Ok(ResolvedReview::Serving(ReviewOpenParams {
                task_id: task.to_string(),
                slot: info.slot,
                worktree: info.worktree,
                editor_name: info.editor_name,
                apps: info.apps,
                has_review_url: info.has_review_url,
                task: info.task,
            })),
            ReviewOpenTarget::Result(info) => Ok(ResolvedReview::Result(Box::new(
                shelbi_app::review::result::ResultInfo::from_open(task, info),
            ))),
            ReviewOpenTarget::Queued { title } => {
                // Every review slot, with what it serves and whether its agent
                // is busy: a free one loads, an occupied one bumps.
                let all = shelbi_orchestrator::load::review_slots(project)
                    .map_err(|e| e.to_string())?;
                Ok(ResolvedReview::Queued {
                    title,
                    slots: shelbi_app::review::dialog_slots(task, &all),
                })
            }
        }
    }

    fn load(&self, project: &str, task: &str, workspace: &str) -> Result<(), String> {
        shelbi_app::review_session(
            project,
            task,
            shelbi_app::ReviewSessionOp::Load {
                workspace: workspace.to_string(),
            },
            &mut |_, _| {},
        )
        .map_err(|e| e.to_string())
    }

    fn bump(&self, project: &str, task: &str, workspace: &str) -> Result<shelbi_app::review::Bumped, String> {
        let mut waiting = false;
        shelbi_app::review_session(
            project,
            task,
            shelbi_app::ReviewSessionOp::Bump {
                workspace: workspace.to_string(),
            },
            &mut |_, line| waiting |= line.trim() == shelbi_proto::control::BUMP_WAITING_LINE,
        )
        .map_err(|e| e.to_string())?;
        Ok(if waiting {
            shelbi_app::review::Bumped::Waiting
        } else {
            shelbi_app::review::Bumped::Loaded
        })
    }

    fn cancel_bump(&self, project: &str, task: &str, workspace: &str) -> Result<(), String> {
        let op = shelbi_app::ReviewSessionOp::CancelBump {
            workspace: workspace.to_string(),
        };
        shelbi_app::review_session(project, task, op, &mut |_, _| {}).map_err(|e| e.to_string())
    }

    fn decide(&self, m: &Mutation) -> Result<(), String> {
        run_review_mutation(m)
    }

    fn close(&self, project: &str, task: &str) -> Result<(), String> {
        let op = shelbi_app::ReviewSessionOp::Close;
        shelbi_app::review_session(project, task, op, &mut |_, _| {}).map_err(|e| e.to_string())
    }
}

/// The slots the review picker was raised over (`bump-queued-review`).
struct AskedSlots {
    task: String,
    title: String,
    slots: Vec<crate::overlay::review_confirm::Slot>,
}

/// A message from a review background job (all run off the UI thread).
enum ReviewJobMsg {
    /// A review-open resolve finished: build the interface, open the slot
    /// picker, or show the error (`rt-tui-review-load-queued`).
    Resolved(Result<ResolvedReview, String>),
    /// A queued-review load onto a slot finished (`rt-tui-review-load-queued`).
    /// On success the daemon's `ReviewOpened` event opens the interface.
    LoadDone(Result<(), String>),
    /// A bump onto an occupied slot answered (`bump-queued-review`): the task,
    /// its title, the slot, and whether it loaded or waits.
    BumpDone {
        task: String,
        title: String,
        slot: String,
        result: Result<shelbi_app::review::Bumped, String>,
    },
    /// A daemon `Ensure` for the editor finished; bind the view on success. (The
    /// diff waits for itself: `ReviewInterface::show_diff`.)
    ContentReady(Result<(), String>),
}

/// A reject landed with `reason`: the comments it carried have been sent. Off
/// the UI thread, and only when the reason holds any.
fn mark_reject_sent(project: String, task: String, reason: String) {
    if !shelbi_app::diff::comments::reason_carries_threads(&reason) {
        return;
    }
    let mark = move || {
        if let Err(e) = shelbi_app::diff::comment_access(&project, &task, None).mark_sent_in(&reason) {
            tracing::warn!(task = %task, error = %e, "couldn't mark the rejected comments sent");
        }
    };
    if let Err(e) = std::thread::Builder::new().name("shelbi-reject-sent".into()).spawn(mark) {
        tracing::warn!(error = %e, "couldn't start marking the rejected comments sent");
    }
}

/// The daemon's answer to a review decision.
struct DecisionReply {
    /// The project it was on: the shell may have switched since.
    project: String,
    task: String,
    decision: Decision,
    result: Result<(), String>,
}

/// The result of the off-thread add-project job: the created project's slug (to
/// switch to on the UI thread), or a user-facing failure message.
enum CreateOutcome {
    Created(String),
    Failed(String),
}

/// The frame budget: redraws are capped at roughly 60 per second.
const FRAME: Duration = Duration::from_millis(16);
/// How often the background refresher is asked for fresh model data.
const REFRESH_INTERVAL: Duration = Duration::from_millis(750);
/// How long the one-time keyboard-protocol notice stays up.
const NOTICE_SECS: u64 = 6;
/// The status line shown while the off-thread startup (daemon + dashboard
/// bootstrap) runs, cleared when it succeeds (`rt-tui-headless-startup-block`).
const STARTUP_STATUS: &str = "starting orchestrator…";
const PHASE_DAEMON: &str = "starting daemon";
const PHASE_ORCHESTRATOR: &str = "starting orchestrator";

/// The startup job's current phase, shared with its thread, and the spinner
/// frame last drawn for it.
#[derive(Clone)]
struct StartupPhase {
    name: Arc<std::sync::Mutex<&'static str>>,
    since: Instant,
    drawn_frame: u64,
}

impl StartupPhase {
    const FRAME: Duration = Duration::from_millis(100);
    const GLYPHS: [char; 10] = ['⠋', '⠙', '⠹', '⠸', '⠼', '⠴', '⠦', '⠧', '⠇', '⠏'];

    fn new(name: &'static str) -> Self {
        Self {
            name: Arc::new(std::sync::Mutex::new(name)),
            since: Instant::now(),
            drawn_frame: 0,
        }
    }

    fn set(&self, name: &'static str) {
        *self.name.lock().unwrap_or_else(|e| e.into_inner()) = name;
    }

    fn frame(&self) -> u64 {
        (self.since.elapsed().as_millis() / Self::FRAME.as_millis()) as u64
    }

    fn text(&self) -> String {
        let name = *self.name.lock().unwrap_or_else(|e| e.into_inner());
        let glyph = Self::GLYPHS[(self.frame() % Self::GLYPHS.len() as u64) as usize];
        format!("{glyph} {name}…")
    }

    fn tick(&mut self) -> bool {
        let frame = self.frame();
        let advanced = frame != self.drawn_frame;
        self.drawn_frame = frame;
        advanced
    }
}

/// Ask the terminal for its colors and paint `auto` to match, for a
/// full-screen program that just drew its first frame and hasn't read any
/// input. Whether the look changed.
pub(crate) fn follow_terminal_colors() -> bool {
    let answered = caps::probe_terminal(caps::KITTY_PROBE_TIMEOUT, false).answered;
    crate::theme::set_host(if answered { caps::probe_colors() } else { None })
}

/// Run the single-process shell for `project` until the user quits.
pub fn run(project: &str) -> Result<()> {
    run_with(project, Arc::new(LiveConnector))
}

/// Run the shell against an injected connector (for tests that avoid a real
/// session). The terminal setup still happens, so this needs a TTY; the pure
/// routing is covered by unit tests instead.
fn run_with(project: &str, connector: Arc<dyn session::Connector>) -> Result<()> {
    // Capabilities split in two so the first frame never waits on a terminal
    // query (`rt-tui-headless-startup-block`): the env-derived signals
    // (truecolor, nesting) are instant and used to build the shell now; the
    // kitty round-trip is probed *after* the first draw, below.
    let caps = Caps::detect_fast();
    // The color theme, chosen once from `config.yaml::theme` before the first
    // frame (`auto` is dark until the terminal has said what it is, below).
    crate::theme::install_from_config();

    let _guard = RawGuard::enter().context("entering raw mode")?;
    let mut term =
        Terminal::new(CrosstermBackend::new(io::stdout())).context("initializing the terminal")?;

    // Build with the keyboard-protocol notice suppressed (a placeholder
    // `kitty: true`): the post-first-frame probe below establishes the real
    // value and arms the notice through `set_caps`, so a kitty-capable terminal
    // never flashes the banner on frame one. `kitty` drives only that notice, so
    // the placeholder doesn't affect the first frame's rendering.
    let mut state = ShellState::new(project, connector, Caps { kitty: true, ..caps });
    // The project's split panes as the last run left them: the layout reads
    // now, and each pane's session is looked for off the UI thread.
    state.panes.open();
    state.check_tools = Some(crate::prereqs::check_opened);
    // Start the daemon + dashboard off the UI thread, and show a status note
    // while it runs. The first frame draws immediately (below), before any of
    // this completes.
    state.status = Some(STARTUP_STATUS.to_string());
    // GitHub retry notices go to the status band and `tui.log`, not the
    // terminal under the frame (`tui-stderr-corrupts-screen`).
    state.retry_notices = Some(stray_output::install_retry_notices());
    state.spawn_startup();

    // React to the daemon poller's layout events (review opened/closed/agent
    // recovered), with this process's own change bus as the setting-off
    // fallback — the same two sources the tmux sidebar drains
    // (`rt-daemon-layout-split`), now driving the native review interface. The
    // bus is project-agnostic (filtered per tick); the hub-socket layout
    // subscriber is part of the per-project worker bundle below.
    state.layout_bus = Some(shelbi_state::subscribe_changes());

    // Spawn the per-project background workers (snapshot + activity refreshers +
    // the change and layout hub-socket subscribers) for the launch project, and
    // request an initial refresh. A project switch rebuilds this bundle for the new project
    // (`ShellState::switch_project`), so every native view follows the current
    // project rather than staying pinned to the launch one.
    state.start_project_workers();
    let mut last_refresh = Instant::now();

    // Daemon-push listener: a background subscription — registered as this
    // attached client — that flips `reexec` on a re-exec push (this client is out
    // of date after an upgrade, or `shelbi reload` signalled a re-exec) and the
    // detach signal on a detach push (`shelbi detach` / another window's "Detach
    // Other Clients"). The loop observes both flags and exits accordingly.
    let reexec = Arc::new(AtomicBool::new(false));
    let detach_signal = state.detach_signal.clone();
    let client_info = shelbi_proto::control::ClientInfo {
        client_id: state.client_id.clone(),
        kind: shelbi_proto::control::ClientKind::Tui,
        host: shelbi_client::hostname(),
        pid: Some(std::process::id()),
        project: Some(project.to_string()),
    };
    spawn_reexec_listener(reexec.clone(), detach_signal, client_info);

    // Attached-client count poller: keeps the "other clients attached" flag the
    // palette gates "Detach Other Clients" on fresh. Stopped on loop exit.
    let count_stop = Arc::new(AtomicBool::new(false));
    spawn_client_count_poller(
        state.other_clients.clone(),
        state.client_id.clone(),
        count_stop.clone(),
    );

    // Start on the restored view (set by a prior re-exec) or the orchestrator
    // chat, focused.
    match reexec_restored_view() {
        Some(view) => state.apply_restored_view(view),
        None => state.show(RowTarget::Session(SessionRef::Orchestrator)),
    }

    // Draw the first frame now — the sidebar shell with placeholders and the
    // "starting orchestrator…" note — *before* probing the terminal or waiting
    // on the daemon, so a headless PTY sees a frame within milliseconds instead
    // of a multi-second blank (`rt-tui-headless-startup-block`).
    draw(&mut term, &mut state)?;
    let mut last_draw = Instant::now();
    crate::startup::log_phase("first frame", crate::startup::since_launch());

    // Read every project's config-only sidebar skeleton in the background, so a
    // later cold Switch Project paints the target's workspace rows on its very
    // first frame without touching disk on the UI thread.
    state.spawn_skeleton_prefetch();

    // Now probe the kitty keyboard and graphics protocols with a short timeout
    // (the terminal is in raw mode and nothing else is draining stdin yet). A
    // headless PTY that never answers falls back to `kitty: false` and image
    // placeholders within the budget rather than blocking; the keyboard result
    // arms the one-time keyboard notice. Graphics aren't asked about inside
    // tmux or Screen (placeholders there; see `caps`).
    let ask_graphics = caps::graphics_wanted(
        caps.nested,
        std::env::var("TERM_PROGRAM").ok().as_deref(),
        std::env::var("TERM").ok().as_deref(),
    );
    let probe = caps::probe_terminal(caps::KITTY_PROBE_TIMEOUT, ask_graphics);
    state.set_caps(Caps { kitty: probe.keyboard, ..caps });
    // Inside tmux: does its root table take any pane keys?
    state.spawn_tmux_keys_check();
    if probe.graphics {
        state.images.enable(crate::kitty::Graphics::query());
        state.dirty = true;
    }
    // Then its colors, which `auto` and the sessions' agents follow.
    let colors = if probe.answered { caps::probe_colors() } else { None };
    if crate::theme::set_host(colors) {
        state.dirty = true;
    }
    let mut host = crate::theme::HostFollow::new(colors.is_some(), Instant::now());

    loop {
        if state.should_quit {
            break;
        }
        // A pushed re-exec ends the loop and re-execs on the way out.
        if reexec.load(Ordering::SeqCst) && !state.should_reexec {
            state.should_reexec = true;
            state.should_quit = true;
            continue;
        }
        // A pushed detach ends the loop cleanly (CloseUi semantics): sessions and
        // agents keep running, and the reason is printed after the terminal is
        // restored (below).
        if state.detach_signal.is_requested() && !state.should_quit {
            state.should_quit = true;
            continue;
        }

        // Pace the loop on local input; this bounds the redraw rate too.
        if event::poll(FRAME).unwrap_or(false) {
            while event::poll(Duration::ZERO).unwrap_or(false) {
                match event::read() {
                    Ok(ev) => {
                        host.saw(&ev, Instant::now());
                        state.handle_event(ev);
                    }
                    Err(_) => break,
                }
                if state.should_quit {
                    break;
                }
            }
        }

        // An `edit:*` command asked for the user's editor: hand it the terminal
        // and wait (the editor owns the screen meanwhile), then repaint.
        if let Some(path) = state.pending_editor.take() {
            let line = state.pending_editor_line.take();
            // The editor owns the screen; a toast never comes back over it.
            state.toast.dismiss();
            state.status = Some(run_editor(&mut term, &path, line));
            state.reported_main = None;
            // Opened from Settings: what it summarizes may have changed.
            if state.settings_open() {
                state.load_settings(true);
            }
            state.dirty = true;
        }

        // The project just switched to takes a tool that isn't installed: ask
        // for it on the requirements screen, then repaint.
        if let Some(needs) = state.take_tools_needed() {
            state.toast.dismiss();
            crate::prereqs::show_over_shell(&mut term, needs)?;
            let _ = clear_screen(&mut term);
            state.reported_main = None;
            state.dirty = true;
        }

        if std::mem::take(&mut state.pending_github_projects_grant) {
            state.toast.dismiss();
            restore_terminal();
            let result = shelbi_core::gh_cli::command()
                .args(["auth", "refresh", "-h", "github.com", "-s", "read:project"])
                .status();
            let _ = enter_terminal_modes();
            let _ = clear_screen(&mut term);
            state.status = Some(match result {
                Ok(status) if status.success() => "GitHub authorization finished. Select Check again.".into(),
                Ok(status) => format!("GitHub authorization exited with {status}"),
                Err(err) => format!("Couldn't start GitHub authorization: {err}"),
            });
            state.reported_main = None;
            state.dirty = true;
        }

        // A remote session was opened: hand the terminal to the other
        // machine's Shelbi until the user quits it, then repaint.
        if let Some(session) = state.pending_remote.take() {
            restore_terminal();
            let remote = state
                .remote
                .clone()
                .unwrap_or_else(|| Arc::new(SshRemote::new()));
            state.status = Some(remote_session::run(&session, remote.as_ref()));
            let _ = enter_terminal_modes();
            let _ = clear_screen(&mut term);
            state.reported_main = None;
            state.dirty = true;
        }

        // Background sources (all non-blocking). A daemon change notification
        // triggers an immediate refresh; the periodic request is the fallback.
        // These read the current project's worker bundle, which a project switch
        // replaces, so after a switch they follow the new project.
        let (changed, woke_workspaces) = state.drain_change_wakes();
        let reconnected = state.observe_link(Instant::now());
        if changed || reconnected || last_refresh.elapsed() >= REFRESH_INTERVAL {
            // Drives both the core snapshot refresher and the activity refresher
            // (on the same cadence, so the activity feed's incremental title
            // hydration keeps making progress without ever gating the core
            // snapshot). Both live in the current project's worker bundle, so
            // after a switch they follow the new project.
            state.request_refresh();
            last_refresh = Instant::now();
        }
        // Whether a board or Changelog read landed (the open palette then
        // searches it).
        let mut corpus_landed = state.apply_latest_snapshot();
        if let Some(activity) = state.latest_activity() {
            state.activity.apply_activity_data(activity);
            state.dirty = true;
        }
        // The terminal done/canceled history fills in on its own refresher, after
        // (and independent of) the open board, so a stale-cache GraphQL fetch
        // never delays the board's first paint.
        if let Some(closed) = state.latest_closed() {
            state.kanban.apply_closed_page(closed);
            state.dirty = true;
            corpus_landed = true;
        }
        // A "load more" page landed (fetched off the UI thread).
        if state.kanban.poll_load_more() {
            state.dirty = true;
            corpus_landed = true;
        }
        if state.poll_docs() {
            state.dirty = true;
        }
        // The Omarchy mode: Omarchy switched themes, so every surface
        // repaints in the new one from the next frame.
        if state.omarchy.poll(Instant::now()) {
            state.dirty = true;
        }
        // The terminal's own colors changed: `auto` follows them.
        if host.poll(Instant::now()) {
            state.dirty = true;
        }
        // An image finished decoding: draw it. One that couldn't be decoded
        // falls back to its placeholder, so the Changelog lays out again.
        let (landed, failed) = state.images.poll();
        if landed {
            state.dirty = true;
        }
        if failed {
            state.changelog.relayout_images();
        }
        // A Documentation `e`: hand the terminal to $EDITOR on the document's copy, and
        // save it through the hub when the editor exits.
        if let Some(edit) = state.docs.as_mut().and_then(|w| w.take_edit()) {
            state.toast.dismiss();
            let outcome = run_docs_editor(&mut term, &edit.file);
            state.reported_main = None;
            state.docs_edit_returned(edit, outcome);
        }
        if state.poll_changelog() {
            state.dirty = true;
            corpus_landed = true;
        }
        if corpus_landed {
            state.sync_palette_corpus();
        }
        if state.poll_palette_search() {
            state.dirty = true;
        }
        // A change arrived for the workspace the main area is showing: if its
        // attach was idle or failed (no session yet), retry so a session that
        // just started shows up without the user re-selecting the row
        // (`rt-tui-idle-workspace-open`). Scoped to the shown workspace so
        // unrelated board churn never flickers the placeholder.
        if state.retry_shown_workspace(&woke_workspaces) {
            state.dirty = true;
        }
        // Advance the board's background card-move persistence (settle a landed
        // hop, start the next queued one, or roll back on failure) so an optimistic
        // move resolves within a tick without ever blocking the loop — the same
        // call the standalone `__tasks` loop makes each tick. Keep redrawing while
        // a move is in flight so the settle / rollback shows.
        // The board's GitHub search: send the one due after a pause in typing
        // and fold in its answers (off the UI thread; never blocks).
        if state.kanban.poll_search() {
            state.dirty = true;
        }
        let had_moves = state.kanban.has_pending_moves();
        state.kanban.poll_pending_moves();
        if had_moves {
            state.dirty = true;
        }
        // Layout events (review opened/closed/agent recovered) from the daemon.
        if state.poll_layout_events() {
            state.dirty = true;
        }
        let mut ring = false;
        if state.sessions.pump_output(&mut ring) {
            state.dirty = true;
        }
        if state.sessions.poll() {
            state.dirty = true;
        }
        // The review interface's content terminal view runs its own connection.
        if let Some(r) = state.review.as_mut() {
            if r.pump_output(&mut ring) {
                state.dirty = true;
            }
            if r.poll() {
                state.dirty = true;
            }
            // Advance the merge spinner each tick while a gated merge runs.
            if r.is_merging() {
                r.tick_spinner();
                state.dirty = true;
            }
        }
        if state.poll_review() {
            state.dirty = true;
        }
        if state.poll_decisions() {
            state.dirty = true;
        }
        if state.poll_review_reconcile() {
            state.dirty = true;
        }
        // The workspace interface's content terminal view runs its own connection.
        if let Some(w) = state.workspace.as_mut() {
            if w.pump_output(&mut ring) {
                state.dirty = true;
            }
            if w.poll() {
                state.dirty = true;
            }
        }
        if state.poll_workspace() {
            state.dirty = true;
        }
        // The split panes' sessions.
        if state.poll_panes(&mut ring) {
            state.dirty = true;
        }
        // What the programs in any of them asked of the clipboard.
        if state.settle_clipboard(Instant::now()) {
            state.dirty = true;
        }
        if state.poll_job() {
            state.dirty = true;
        }
        if state.poll_tmux_keys() {
            state.dirty = true;
        }
        // An open job sheet's load and live terminal.
        if state.jobs.pump() {
            state.dirty = true;
        }
        if state.poll_create_job() {
            state.dirty = true;
        }
        if state.poll_feedback_job() {
            state.dirty = true;
        }
        if state.poll_close_others_job() {
            state.dirty = true;
        }
        if state.poll_new_task_job() {
            state.dirty = true;
        }
        if state.poll_launch() {
            state.dirty = true;
        }
        if state.poll_startup() {
            state.dirty = true;
        }
        if state.tick_startup_spinner() {
            state.dirty = true;
        }
        if state.tick_bump_spinner() {
            state.dirty = true;
        }
        if state.poll_onboarding() {
            state.dirty = true;
        }
        if state.poll_orchestrator_switch() {
            state.dirty = true;
        }
        if state.sync_provider_chip() {
            state.dirty = true;
        }
        if state.poll_settings() {
            state.dirty = true;
        }
        if state.tick_docs_setup() {
            state.dirty = true;
        }
        if state.tick_phones() {
            state.dirty = true;
        }
        if state.poll_retry_notices(Instant::now()) {
            state.dirty = true;
        }
        if state.poll_toast(Instant::now()) {
            state.dirty = true;
        }
        if ring {
            let mut out = io::stdout();
            let _ = out.write_all(b"\x07");
            let _ = out.flush();
        }

        // Redraw, capped and wrapped in synchronized output.
        let now = Instant::now();
        if state.dirty && now.duration_since(last_draw) >= FRAME {
            draw(&mut term, &mut state)?;
            last_draw = now;
            state.dirty = false;
        }
    }

    // Stop the background client-count poller (its thread exits on the next tick).
    count_stop.store(true, Ordering::SeqCst);
    // The panes' layout, as the TUI leaves it (their sessions keep running;
    // a quit about to run ends them, and the layout offers Relaunch All).
    state.panes.flush();
    // Anything retrying past here prints to the restored terminal as usual.
    stray_output::uninstall_retry_notices();

    // Decide the on-exit action(s) before touching the terminal: a daemon-asked
    // re-exec (carry the view forward and replace the process) and/or a daemon
    // detach (print why the TUI closed on the normal screen). They are mutually
    // exclusive in practice, but computing both keeps the one terminal teardown
    // below unconditional for the borrow checker.
    let reexec_view = state.should_reexec.then(|| state.client.view().clone());
    let detach_reason = state.detach_signal.take_reason();

    // Restore the terminal once if either path needs the normal screen. (The RAII
    // guard restores on drop anyway, but `exec` replaces the process so Drop never
    // runs, and a detach message must print after the restore.)
    if reexec_view.is_some() || detach_reason.is_some() || state.pending_quit.is_some() {
        drop(term);
        drop(_guard);
    }
    // A Quit Project / Quit Shelbi runs now, on the normal screen, where its
    // progress can show.
    state.run_pending_quit();

    if let Some(view) = reexec_view {
        reexec_into_current_binary(&view);
        // Only returns if exec failed; fall through to a clean exit so the shell
        // doesn't hang in a broken terminal.
    }

    // The daemon detached this client: sessions and agents keep running, and a
    // plain `shelbi` reattaches.
    if let Some(reason) = detach_reason {
        println!("{reason}");
    }

    Ok(())
}

/// Env var carrying the view to restore across a re-exec, so an out-of-date TUI
/// that re-execs lands back on the view it was showing (per-client state).
const REEXEC_VIEW_ENV: &str = "SHELBI_REEXEC_VIEW";

/// The palette's command model with the launch screen turned on, and
/// Connect to Remote Session when there's a connector to connect through
/// (`remote_connect`).
fn with_launch(mut model: shelbi_app::CommandModel, remote_connect: bool) -> shelbi_app::CommandModel {
    model.launch_screen = true;
    model.remote_connect = remote_connect;
    model
}

/// The view a prior re-exec asked to restore, consumed once. `None` on a normal
/// start.
fn reexec_restored_view() -> Option<View> {
    let raw = std::env::var(REEXEC_VIEW_ENV).ok()?;
    std::env::remove_var(REEXEC_VIEW_ENV);
    if raw.is_empty() {
        return None;
    }
    Some(View::from_view_id(&raw))
}

/// Re-exec the installed `shelbi` with this process's own arguments, carrying
/// `view` forward in [`REEXEC_VIEW_ENV`]. Repeating the original argv restores
/// the project (it was on the command line); the env var restores the view. On
/// a non-Unix target, or if `exec` fails, this returns and the caller exits.
fn reexec_into_current_binary(view: &View) {
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let args: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
    std::env::set_var(REEXEC_VIEW_ENV, view.as_view_id());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // `exec` only returns on failure.
        let _ = std::process::Command::new(exe).args(&args).exec();
    }
    #[cfg(not(unix))]
    {
        let _ = std::process::Command::new(exe).args(&args).status();
    }
}

/// A daemon-pushed request for this client to detach (`shelbi detach` / the
/// palette's "Detach Other Clients" from another window). The background listener
/// sets `requested` and records the one-line `reason` the shell prints on exit.
#[derive(Default)]
struct DetachSignal {
    requested: AtomicBool,
    reason: Mutex<Option<String>>,
}

impl DetachSignal {
    fn request(&self, reason: String) {
        *self.reason.lock().unwrap_or_else(|p| p.into_inner()) = Some(reason);
        self.requested.store(true, Ordering::SeqCst);
    }

    fn is_requested(&self) -> bool {
        self.requested.load(Ordering::SeqCst)
    }

    /// Take the recorded reason (consumed once, for the on-exit message).
    fn take_reason(&self) -> Option<String> {
        self.reason.lock().unwrap_or_else(|p| p.into_inner()).take()
    }
}

/// Spawn the background daemon-push listener: subscribe to the daemon's control
/// socket **as this attached client** (so `shelbi detach` can list and target
/// it) and react to the pushes — flip `reexec` on a [`Notice::Reexec`], flip
/// `detach` on a [`Notice::Detach`] (recording its reason). If the subscription
/// drops (the daemon restarted), re-probe the daemon version: a mismatch means
/// this client is now out of date, so flip the re-exec flag; otherwise reconnect
/// (re-registering under the same `client_id`). All best-effort — a daemon that
/// is simply absent leaves both flags clear, and the shell keeps running.
fn spawn_reexec_listener(
    reexec: Arc<AtomicBool>,
    detach: Arc<DetachSignal>,
    info: shelbi_proto::control::ClientInfo,
) {
    std::thread::Builder::new()
        .name("shelbi-shell-daemon-push".into())
        .spawn(move || loop {
            if reexec.load(Ordering::SeqCst) || detach.is_requested() {
                return;
            }
            match connect_control() {
                Some(client) => {
                    let Ok(mut sub) = client.subscribe_as(info.clone()) else {
                        std::thread::sleep(Duration::from_secs(2));
                        continue;
                    };
                    loop {
                        match sub.recv() {
                            Ok(Some(shelbi_client::Notice::Reexec { .. })) => {
                                reexec.store(true, Ordering::SeqCst);
                                return;
                            }
                            Ok(Some(shelbi_client::Notice::Detach { reason })) => {
                                detach.request(reason);
                                return;
                            }
                            Ok(Some(_)) => {} // a change note — ignored here
                            Ok(None) | Err(_) => break, // daemon closed / error
                        }
                    }
                    // The connection dropped. If the daemon came back on a new
                    // version, we are out of date → re-exec.
                    if matches!(
                        shelbi_state::daemon_version_status(),
                        shelbi_state::DaemonVersionStatus::Mismatch { .. }
                    ) {
                        reexec.store(true, Ordering::SeqCst);
                        return;
                    }
                }
                None => {
                    std::thread::sleep(Duration::from_secs(2));
                }
            }
        })
        .ok();
}

/// Spawn the background attached-client poller: every couple of seconds, list the
/// attached clients and store how many are *other* than this one in `others`, so
/// the palette can offer "Detach Other Clients" only when there is one. Purely
/// best-effort — an unreachable daemon leaves the count at zero.
fn spawn_client_count_poller(others: Arc<AtomicUsize>, my_id: String, stop: Arc<AtomicBool>) {
    std::thread::Builder::new()
        .name("shelbi-shell-client-count".into())
        .spawn(move || loop {
            if stop.load(Ordering::SeqCst) {
                return;
            }
            let count = match connect_control() {
                Some(mut client) => client
                    .list_clients()
                    .map(|clients| clients.iter().filter(|c| c.client_id != my_id).count())
                    .unwrap_or(0),
                None => 0,
            };
            others.store(count, Ordering::SeqCst);
            std::thread::sleep(Duration::from_secs(2));
        })
        .ok();
}

/// What the main area is currently showing.
#[derive(Clone)]
enum MainView {
    Session,
    Native(View),
    Review(String),
    /// The workspace interface (panel + content view) for the named dev
    /// workspace (the workspace-sidebar task). Like [`MainView::Review`] it is a
    /// transient interface, not a remembered view.
    Workspace(String),
}

/// Resolved inputs the shell needs to build a [`WorkspaceInterface`], read off
/// the UI thread (the workspace-sidebar task).
struct WorkspaceOpenParams {
    workspace: String,
    /// A remote worktree's `host:path` (`None` when local): its folder row
    /// copies this rather than revealing a local folder.
    remote_address: Option<String>,
    worktree: String,
    editor_name: String,
    /// Which of Edit and View Diff open an app.
    apps: shelbi_state::AppTools,
    /// The in-progress task on the workspace, when resolvable.
    task: Option<Box<shelbi_state::IssueFile>>,
    /// The branch: the task's, else the worktree's.
    branch: Option<String>,
}

/// A message from a workspace-open background job (all run off the UI thread).
enum WorkspaceJobMsg {
    /// A workspace-open resolve finished: build the interface or show the error.
    Opened(Result<WorkspaceOpenParams, String>),
    /// A content-session ensure finished: bind the role or fall back to the
    /// agent view with a status note.
    ContentReady(shelbi_app::ReviewRole, Result<(), String>),
}

/// One project Close All Other Projects quit, and how that went.
type ProjectClosed = (String, Result<(), String>);

/// The three ways to leave the TUI (plan, "Quit semantics"):
///
/// - [`QuitAction::CloseUi`] — the default for `q`. Agents keep running; the
///   shell just stops rendering and drops its (detaching, not killing) session
///   connections, so reopening `shelbi` reattaches.
/// - [`QuitAction::QuitProject`] — end this project's sessions and mark it
///   closed, through the daemon's quit barrier.
/// - [`QuitAction::QuitShelbi`] — end all sessions and stop the daemon.
///
/// `CloseUi` is bound to `q`; `QuitProject`/`QuitShelbi` are invoked from the
/// command palette (`dispatch_effect`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum QuitAction {
    CloseUi,
    QuitProject,
    QuitShelbi,
}

/// The project/shelbi quit operations the shell drives through the daemon's
/// control socket, behind a trait so the shell's quit routing is testable
/// without a daemon (and so a `CloseUi` can be proven to touch neither).
trait ShellLifecycle: Send + Sync {
    fn quit_project(&self, project: &str);
    fn quit_shelbi(&self);
    /// Quit `project` while this client keeps running (Close All Other
    /// Projects): the daemon's Quit Project, quietly. Blocking; the shell
    /// calls it off the UI thread.
    fn close_project(&self, project: &str) -> Result<(), String>;
}

/// The production [`ShellLifecycle`]: connect to the daemon's control socket and
/// send the lifecycle command, showing its progress on the restored terminal.
/// Best-effort — a daemon that is already gone means the sessions are already
/// down, which is the desired end state anyway.
struct DaemonLifecycle;

impl DaemonLifecycle {
    fn quit(target: crate::quit_progress::QuitTarget) {
        let Some(mut client) = connect_control() else {
            println!("shelbi: the hub daemon isn't running; nothing to quit.");
            return;
        };
        if let Err(e) = crate::quit_progress::quit_with_progress(&mut client, target) {
            eprintln!("shelbi: quit failed: {e}");
        }
    }
}

impl ShellLifecycle for DaemonLifecycle {
    fn quit_project(&self, project: &str) {
        Self::quit(crate::quit_progress::QuitTarget::Project(project));
    }
    fn quit_shelbi(&self) {
        Self::quit(crate::quit_progress::QuitTarget::Shelbi);
    }
    fn close_project(&self, project: &str) -> Result<(), String> {
        connect_control()
            .ok_or_else(|| "the hub daemon isn't running".to_string())?
            .quit_project(project)
            .map_err(|e| e.to_string())
    }
}

/// Connect to the daemon's control socket, or `None` if it isn't reachable.
fn connect_control() -> Option<shelbi_client::ControlClient> {
    let sock = shelbi_state::control_socket_path().ok()?;
    shelbi_client::ControlClient::connect(&sock, shelbi_state::CLIENT_VERSION).ok()
}

/// The blocking startup work the shell runs off its UI thread so the first frame
/// draws without waiting on it (`rt-tui-headless-startup-block`): starting the
/// on-demand hub daemon and bringing up the orchestrator dashboard session.
/// Behind a trait so the shell's "first frame before a slow daemon" guarantee is
/// testable with a stubbed (slow) bootstrap.
trait Bootstrap: Send + Sync {
    /// Start the daemon (if not already running) and bring up `project`'s
    /// orchestrator dashboard. Blocking; returns a user-facing message on
    /// failure.
    fn bootstrap(&self, project: &str) -> Result<(), String>;

    /// Whether `project`'s Orchestrator view shows the onboarding
    /// (`orch-onboarding`): then the startup brings the daemon up but not the
    /// orchestrator. A stub says no, so tests see today's startup.
    fn needs_onboarding(&self, _project: &str) -> bool {
        false
    }

    /// Start the daemon only (a project still onboarding). Blocking.
    fn start_daemon(&self) {}

    /// Record a project still onboarding as open, so the daemon doesn't
    /// idle-exit under it (`shelbi_app::onboarding::hold_open`). Blocking.
    fn hold_open(&self, _project: &str) {}
}

/// What the startup job did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Started {
    /// The orchestrator is up.
    Orchestrator,
    /// The project's orchestrator isn't set up: the Orchestrator view shows
    /// the onboarding, and nothing was launched.
    Onboarding,
}

/// The production [`Bootstrap`]: start the hub daemon, then bootstrap the
/// orchestrator session. These used to run synchronously in `run_main` before
/// the shell started — the `ensure_daemon_running` socket wait (up to 10 s on a
/// cold/slow daemon) and the cold `ensure_dashboard` agent launch were the bulk
/// of the headless startup block, drawn nothing until they finished.
struct DaemonBootstrap;

impl Bootstrap for DaemonBootstrap {
    fn bootstrap(&self, project: &str) -> Result<(), String> {
        // A daemon that won't start shouldn't wedge the UI: surface it as a
        // status note, not a hard failure (read-only session viewing still
        // works, and the mutation/version gate reports a genuinely broken daemon
        // on first use). The dashboard bootstrap is the one that must succeed for
        // the orchestrator session to attach, so its error propagates.
        if let Err(e) = shelbi_state::ensure_daemon_running() {
            tracing::warn!(error = %e, "could not start the hub daemon");
        }
        shelbi_orchestrator::ensure_dashboard(project)
            .map(|_status| ())
            .map_err(|e| format!("couldn't bring up the orchestrator: {e}"))
    }

    fn needs_onboarding(&self, project: &str) -> bool {
        shelbi_app::onboarding::needs_onboarding(project)
    }

    fn start_daemon(&self) {
        if let Err(e) = shelbi_state::ensure_daemon_running() {
            tracing::warn!(error = %e, "could not start the hub daemon");
        }
    }

    fn hold_open(&self, project: &str) {
        shelbi_app::onboarding::hold_open(project);
    }
}

/// What the palette reads from disk besides the sidebar model: the other
/// registered projects (switch targets and the Projects column) and the edit
/// targets that exist. Behind a trait so a test can open the palette over a
/// fixed project list without touching the real Shelbi root.
trait PaletteInputs: Send + Sync {
    /// The registered projects other than `project`, as switch targets.
    fn other_projects(&self, project: &str) -> Vec<shelbi_app::command::ProjectItem>;
    /// The open projects other than `project`: what Close All Other
    /// Projects closes.
    fn open_others(&self, project: &str) -> Vec<shelbi_app::command::ProjectItem>;
    /// The `edit:*` targets that exist on disk for `project`.
    fn edit_targets(&self, project: &str) -> Vec<shelbi_app::command::EditItem>;
    /// The palette's Projects column, `current` leading.
    fn projects_column(&self, current: &str) -> Vec<shelbi_app::overlay::palette::ProjectEntry>;
}

/// The production [`PaletteInputs`]: small local reads of the Shelbi root.
struct DiskPaletteInputs;

impl PaletteInputs for DiskPaletteInputs {
    fn other_projects(&self, project: &str) -> Vec<shelbi_app::command::ProjectItem> {
        shelbi_state::list_projects()
            .unwrap_or_default()
            .into_iter()
            .filter(|p| p.name != project)
            .map(|p| shelbi_app::command::ProjectItem {
                label: p.display_label().to_string(),
                slug: p.name,
            })
            .collect()
    }
    fn open_others(&self, project: &str) -> Vec<shelbi_app::command::ProjectItem> {
        let open = shelbi_state::list_open_projects().unwrap_or_default();
        let labels: HashMap<String, String> = shelbi_state::list_projects()
            .unwrap_or_default()
            .into_iter()
            .map(|p| (p.name.clone(), p.display_label().to_string()))
            .collect();
        open.into_iter()
            .filter(|p| p != project)
            .map(|slug| shelbi_app::command::ProjectItem {
                label: labels.get(&slug).cloned().unwrap_or_else(|| slug.clone()),
                slug,
            })
            .collect()
    }
    fn edit_targets(&self, project: &str) -> Vec<shelbi_app::command::EditItem> {
        shelbi_app::command_model::edit_targets(project)
    }
    fn projects_column(&self, current: &str) -> Vec<shelbi_app::overlay::palette::ProjectEntry> {
        overlays::build_projects_column(current)
    }
}

/// The background workers bound to one project: the core snapshot refresher that
/// feeds the sidebar / board / machines views, the activity refresher that feeds
/// the activity feed, plus the two hub-socket subscribers (daemon change
/// notifications and layout events). All are created for one project at spawn and
/// never re-target themselves, so
/// [`ShellState::switch_project`] rebuilds the whole bundle for the new project.
/// Dropping the old bundle stops and joins every thread (each handle's `Drop`
/// does so) and, crucially, drops the old refresher's snapshot receiver — any
/// snapshot still in flight from the previous project is discarded rather than
/// rendered over the new project's data.
struct ProjectWorkers {
    refresher: refresh::Refresher<ShellSnapshot>,
    /// The activity feed's own refresher (sidebar/board never wait on its live
    /// `gh` title hydration — #1631). It is part of the bundle, and carries a
    /// **per-project** metadata cache, so a switch rebuilds it for the new
    /// project with a fresh cache: one project's resolved titles can't leak into
    /// another's feed.
    activity_refresher: refresh::Refresher<ActivityData>,
    /// The terminal `done`/`canceled` history's own refresher. It is the one
    /// board read that can hit the backend (a live GraphQL fetch when the
    /// done-history cache has aged out), so — like the activity refresher — it is
    /// split off the core snapshot: the open board, sidebar and machines paint
    /// from their fast local caches and the done column fills in when this lands.
    closed_refresher: refresh::Refresher<Result<ClosedPageRead, String>>,
    /// The changelog's own refresher: on each request it checks the
    /// changelog directory's stamp ([`shelbi_app::changelog::ChangelogWatch`])
    /// and reads the entries only when it moved, so an entry `shelbi
    /// changelog add` (or the orchestrator) writes shows within a refresh,
    /// without a restart. `None` is "unchanged".
    changelog_refresher: refresh::Refresher<Option<shelbi_app::changelog::ChangelogData>>,
    /// Wakes from the daemon change subscriber, drained each tick.
    change_rx: Receiver<shelbi_app::changes::ChangeWake>,
    /// Whether that subscriber's stream to the daemon is open: what the
    /// shell's [`shelbi_app::daemon_link::LinkWatch`] follows. Tests that skip
    /// the real subscriber hold it `true`.
    connected: Arc<AtomicBool>,
    /// Pushed layout events from the daemon poller, drained by
    /// [`ShellState::poll_layout_events`].
    layout_rx: Receiver<shelbi_state::LayoutEvent>,
    /// RAII handles for the two subscriber threads; held only so their `Drop`
    /// stops and joins them when the bundle is replaced. `None` in tests, which
    /// skip the real hub-socket subscribers.
    _changes: Option<shelbi_app::changes::ChangeSubscription>,
    _layout_sub: Option<shelbi_app::layout_sub::LayoutSubscription>,
}

/// Builds the per-project [`ProjectWorkers`] for a project. Injected onto
/// [`ShellState`] so a test can record which project each (re)build was asked for
/// and substitute a reader that touches no disk / socket; production uses
/// [`production_workers`].
type WorkersFactory = Arc<dyn Fn(&str) -> ProjectWorkers + Send + Sync>;

/// The production [`WorkersFactory`]. Each project's activity-title cache lives
/// in the factory, keyed by project, so it outlives the worker bundle a switch
/// retires: switching back reuses the titles already resolved (no re-hydration),
/// and a retired bundle's still-running hydration pass and the new bundle's
/// first pass for the same project serialize on the one cache instead of both
/// fetching the same ids.
fn production_workers_factory() -> WorkersFactory {
    let caches: Mutex<HashMap<String, Arc<Mutex<ActivityMetaCache>>>> = Mutex::new(HashMap::new());
    Arc::new(move |project: &str| {
        let cache = caches
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .entry(project.to_string())
            .or_default()
            .clone();
        production_workers(project, cache)
    })
}

/// The production worker bundle for `project`: the snapshot and activity
/// refreshers reading real view data plus the two live hub-socket subscribers.
/// `activity_cache` is this project's own title cache (see
/// [`production_workers_factory`]).
fn production_workers(project: &str, activity_cache: Arc<Mutex<ActivityMetaCache>>) -> ProjectWorkers {
    let proj = project.to_string();
    let refresher = refresh::spawn(move |generation| read_snapshot(&proj, generation));
    // The activity feed resolves task titles, which on a remote (github) board is
    // live `gh` traffic that can take seconds on a large closed history. It runs
    // on its **own** refresher so a slow title-hydration pass never delays the
    // sidebar/board snapshot (#1631), and carries a persistent metadata cache so
    // resolution is incremental and terminates (closed-history titles resolve
    // once, then freeze) instead of re-sweeping done issues forever. The cache is
    // per project, so switching projects never carries one project's resolved
    // titles into another's feed.
    let proj_activity = project.to_string();
    let activity_refresher = refresh::spawn(move |_generation| {
        ActivityApp::read_activity_data(&proj_activity, &activity_cache)
    });
    // The terminal done/canceled history on its own refresher, so a stale-cache
    // GraphQL fetch never delays the open board's paint. Served from the
    // ten-minute done-history cache otherwise, so this adds no request volume.
    let proj_closed = project.to_string();
    let closed_refresher =
        refresh::spawn(move |_generation| KanbanApp::read_closed_page(&proj_closed));
    let watch = Mutex::new(shelbi_app::changelog::ChangelogWatch::new(project));
    let changelog_refresher = refresh::spawn(move |_generation| {
        let mut watch = watch.lock().unwrap_or_else(|p| p.into_inner());
        watch
            .changed()
            .then(|| shelbi_app::changelog::read_changelog(watch.project()))
    });
    let connected = Arc::new(AtomicBool::new(false));
    let (changes, change_rx) = shelbi_app::changes::spawn_observed(project, connected.clone());
    let (layout_sub, layout_rx) = shelbi_app::layout_sub::spawn(project);
    ProjectWorkers {
        refresher,
        activity_refresher,
        closed_refresher,
        changelog_refresher,
        change_rx,
        connected,
        layout_rx,
        _changes: Some(changes),
        _layout_sub: Some(layout_sub),
    }
}

/// Build a fresh set of the three embedded native-view apps for `project`, wired
/// exactly as the shell needs them (keymaps, the executor move-persister, the
/// machines reachability prober). Used at startup and rebuilt by
/// [`ShellState::switch_project`] so each app's `project_name` — which its card
/// moves, `load more`, and workspace-open actions target — follows the current
/// project rather than staying pinned to the launch one, and so a switch clears
/// the previous project's board/activity/machines data immediately.
fn build_embedded_apps(project: &str, keymaps: &Keymaps) -> (KanbanApp, ActivityApp, MachinesApp) {
    let mut kanban = KanbanApp::new(project);
    kanban.keymaps = keymaps.clone();
    kanban.show_new_issue = true;
    // Board moves go through the shelbi-app executor (daemon-backed when
    // `dev.daemon_mutations` is on); the standalone process keeps its direct path.
    kanban.move_persister = Some(Arc::new(ExecutorMovePersister));
    let mut activity = ActivityApp::new(project);
    // The feed's footer hints follow the shell's bindings, not a second read.
    activity.set_keymaps(keymaps.clone());
    // The machines view probes remote reachability in the background (off the UI
    // thread and the refresh worker); the prober winds down when the app drops.
    let mut machines = MachinesApp::new(project);
    machines.enable_reachability();
    (kanban, activity, machines)
}

/// Drop `old` on a background thread instead of the UI thread. A project switch
/// replaces per-project state whose `Drop` *joins* threads — the refreshers wait
/// out an in-flight read (the activity feed's cold title hydration measured
/// ~20s on a large remote board), the hub subscribers wait out a 500ms read
/// slice, the machines prober an SSH probe — and joining any of them inline
/// froze the switch frame on the previous project. Retired state is already
/// unreachable from the UI (its receivers go with it), so nothing it still
/// produces can be rendered; it only winds down. If the thread can't be
/// spawned, the value drops inline (the old, blocking behavior).
fn retire<T: Send + 'static>(old: T) {
    let _ = std::thread::Builder::new()
        .name("shelbi-shell-retire".into())
        .spawn(move || drop(old));
}

struct ShellState {
    client: ClientState,
    sessions: SessionManager,
    /// The connector, kept so a project switch can rebuild the session manager
    /// for the new project, and so a review interface can build its own content
    /// [`SessionManager`] (the main one is single-slot).
    connector: Arc<dyn session::Connector>,
    /// The project/shelbi quit operations (daemon control socket in production).
    lifecycle: Arc<dyn ShellLifecycle>,
    /// The off-thread startup work (daemon start + dashboard bootstrap), behind a
    /// seam so a slow bootstrap can be stubbed in tests
    /// (`rt-tui-headless-startup-block`).
    bootstrap: Arc<dyn Bootstrap>,
    /// The in-flight startup job and the project it bootstraps, drained by
    /// [`ShellState::poll_startup`]. `Some` from [`ShellState::spawn_startup`]
    /// until the daemon + dashboard bootstrap finishes; the first frame draws
    /// while it is still pending. A project switch replaces it (dropping the old
    /// project's receiver), so a late result for a project the user already left
    /// never lands in the new project's view or status.
    startup_rx: Option<(String, Receiver<Result<Started, String>>)>,
    /// The phase the in-flight startup job is in (`starting daemon`, then
    /// `starting orchestrator`), shown with a spinner in the status band while
    /// the status is [`STARTUP_STATUS`] (`cli-startup-speed`).
    startup_phase: Option<StartupPhase>,
    /// What a project the shell switches to takes and isn't installed
    /// ([`crate::prereqs::check_opened`]). `None` in a test, which never looks
    /// at the machine it runs on.
    check_tools: Option<fn(&str) -> Option<shelbi_app::prereqs::Needs>>,
    /// Its answer for the project last switched to.
    tools_rx: Option<Receiver<Option<shelbi_app::prereqs::Needs>>>,
    /// The Orchestrator view's onboarding for the current project, while its
    /// orchestrator isn't set up (`orch-onboarding`): shown in place of the
    /// orchestrator's terminal. Dropped when its Launch Orchestrator lands
    /// or the project switches.
    onboarding: Option<onboarding::OnboardingPage>,
    /// The open review interface (panel + content terminal view), when
    /// `main_view` is [`MainView::Review`]. `rt-tui-review`.
    review: Option<ReviewInterface>,
    /// The open workspace interface (panel + content terminal view), when
    /// `main_view` is [`MainView::Workspace`] (the workspace-sidebar task).
    workspace: Option<WorkspaceInterface>,
    /// In-flight workspace background work (open resolve, content ensure).
    /// Drained by [`ShellState::poll_workspace`].
    workspace_rx: Option<Receiver<WorkspaceJobMsg>>,
    /// The workspace an open-resolve is in flight for, so a resolve that lands
    /// after the user navigated away is dropped.
    workspace_opening: Option<String>,
    /// In-flight review background work (open resolution, content ensure,
    /// approve, reject). Drained by [`ShellState::poll_review`].
    review_rx: Option<Receiver<ReviewJobMsg>>,
    /// The review decisions on their way through the daemon, and the failures
    /// a reopened review will show: the shell leaves a review the moment it's
    /// decided. Replies come back through [`Self::decision_rx`].
    decisions: ReviewDecisions,
    decision_tx: Sender<DecisionReply>,
    decision_rx: Receiver<DecisionReply>,
    /// The reasons of rejects still running: when one lands, the comments its
    /// reason carried have been sent.
    reject_reasons: HashMap<String, String>,
    /// The daemon-facing review operations (resolve / load), behind a seam so the
    /// queued-load flow is testable with a stubbed daemon (`rt-tui-review-load-queued`).
    review_backend: Arc<dyn ReviewBackend>,
    /// The task a review-open resolve is in flight for, so a resolve that lands
    /// after the user navigated away (or started opening a different review) is
    /// dropped (`rt-tui-review-load-queued`).
    review_opening: Option<String>,
    /// A click opened the review or workspace being opened: once its interface
    /// is up, its content takes the keys (the keyboard's Enter leaves them on
    /// the panel). Any other open starts it over, as does a slot picker in
    /// between (the dialog's answer reopens it).
    content_on_open: bool,
    /// The task this client loaded onto a slot and is now waiting to see serve:
    /// the matching daemon `ReviewOpened` opens the interface, while a
    /// background `ReviewOpened` (another client's load, a poller resume) for
    /// any other task never steals this client's view
    /// (`rt-tui-review-load-queued`).
    review_open_pending: Option<String>,
    /// The slots the "Load for review" picker was last raised over, and for
    /// which task: what tells a load from a bump when one is chosen.
    review_asked: Option<AskedSlots>,
    /// The waiting bumps' spinner: its clock and the frame last drawn.
    bump_clock: Instant,
    bump_frame: usize,
    /// The background workers for the current project (snapshot refresher + the
    /// change and layout hub-socket subscribers). `None` until
    /// [`ShellState::start_project_workers`] runs at startup; rebuilt for the new
    /// project by [`ShellState::switch_project`] so every native view follows the
    /// current project.
    workers: Option<ProjectWorkers>,
    /// Follows the current project's change subscription: while the daemon
    /// is unreachable the sidebar's workspace rows draw their live state as
    /// unknown and opening one says why it can't (`shelbi_app::daemon_link`).
    link: shelbi_app::daemon_link::LinkWatch,
    /// Factory that builds [`ProjectWorkers`] for a project, injected so a test
    /// can record the project each build is asked for.
    make_workers: WorkersFactory,
    /// This process's own change bus, the setting-off fallback that feeds layout
    /// events when the producing poller lives in-process rather than the daemon
    /// (`rt-daemon-layout-split`). Unlike the hub-socket subscriber it is
    /// project-agnostic — [`ShellState::poll_layout_events`] filters it by the
    /// current project each tick — so a project switch needs no rebind.
    layout_bus: Option<shelbi_state::ChangeSubscription>,
    /// Throttle for the open-review close-reconcile (the board read runs off the
    /// UI thread, at most ~1 Hz, and only while a review is open).
    last_review_reconcile: Instant,
    /// In-flight close-reconcile read: delivers `(task, still_open)` so a review
    /// whose task has left the review column is dropped. Off-thread so a slow
    /// (remote) board read never blocks the UI.
    reconcile_rx: Option<Receiver<(String, bool)>>,
    caps: Caps,
    sidebar_model: Option<SidebarModel>,
    /// The provider chip of the session the main area shows
    /// (`agent-provider-switcher`).
    provider_chip: Option<provider_chip::ProviderChip>,
    /// The last sidebar model each visited project had, keyed by project name,
    /// stashed when switching *away*. A switch *back* re-applies the cached model
    /// at once so the sidebar is populated on the next frame (a warm switch is
    /// visually immediate) instead of flashing the skeleton while the first
    /// refresh runs; the fresh read replaces it within ~one refresh. Only ever
    /// read for the key that matches the project it was stored under, so it can
    /// never show another project's data.
    sidebar_cache: HashMap<String, SidebarModel>,
    /// Config-only sidebar skeletons (label + declared workspace rows with a
    /// loading badge) for every registered project, built off the UI thread by
    /// [`ShellState::spawn_skeleton_prefetch`]. A *cold* switch (no
    /// `sidebar_cache` entry yet) paints the target's entry so its workspace rows
    /// show on the next frame without any IO on the switch path; like
    /// `sidebar_cache`, only ever read for its own key.
    skeletons: Arc<Mutex<HashMap<String, SidebarModel>>>,
    /// The embedded native views. They share their rendering (`render_full`) and
    /// interaction with the standalone tmux-runtime processes; the shell drives
    /// them from off-thread snapshots rather than their own refresh loop.
    kanban: KanbanApp,
    activity: ActivityApp,
    machines: MachinesApp,
    /// The Jobs screen (palette-only), fed by the core snapshot.
    jobs: crate::jobs::JobsPage,
    /// The Reminders screen (palette-only, found by typing), fed by the core
    /// snapshot.
    reminders: crate::reminders::RemindersPage,
    /// The Changelog page (the sidebar's Changelog row), fed by the
    /// changelog refresher.
    changelog: changelog::ChangelogPage,
    /// An issue link's off-thread read (the issue wasn't on the board the
    /// shell holds): its detail opens when it lands.
    changelog_issue_rx: Option<Receiver<Result<shelbi_state::IssueFile, String>>>,
    /// The main view an off-board issue read was asked from
    /// ([`ShellState::main_view_key`]): it opens only if that still shows.
    issue_read_from: Option<String>,
    /// The user's keymaps (with this project's overrides), loaded once and
    /// shared by the embedded native-view key handlers, the palette's bindings,
    /// and resolving the palette-open chord.
    keymaps: Keymaps,
    /// Platform convention for rendering chord hints in the sidebar footer —
    /// detected once at construction so per-frame rendering never re-probes.
    display_style: DisplayStyle,
    /// Launch-time sidebar status line (first-run hint / startup-warning count),
    /// claimed once at construction and stamped onto each refreshed sidebar
    /// model. Empty when there is nothing to surface.
    startup_status: String,
    main_view: MainView,
    /// Rects from the last draw, for mouse hit-testing.
    sidebar_rect: Rect,
    main_rect: Rect,
    /// `true` while the user is dragging the sidebar/main divider. The drag
    /// captures all mouse motion until the button is released, regardless of
    /// where the pointer travels.
    sidebar_dragging: bool,
    /// `true` while the pointer hovers the divider column. Drives the drag
    /// handle's hover highlight; only flipped (and repainted) when the pointer
    /// crosses the column, so idle motion elsewhere stays cheap.
    divider_hover: bool,
    /// Where the pointer was last seen (any mouse event), or `None` once the
    /// terminal loses focus. The sidebar footer's hover is derived from it on
    /// every frame ([`ShellState::footer_hover`]), so a hover can't outlive
    /// what is under the pointer: Settings, an overlay or a panel over the
    /// sidebar hides it, and it shows again only where the pointer still is.
    pointer: Option<(u16, u16)>,
    /// The buttons an overlay drew last frame and the one lit under the
    /// pointer (an overlay's buttons lift as Settings' do).
    overlay_buttons: Vec<Rect>,
    overlay_lit: Option<Rect>,
    /// The main-area size last reported to the live session.
    reported_main: Option<Size>,
    /// The split panes right of the left column (`sp-tui-split`): the main
    /// pane shows everything above, and every other pane its own session.
    panes: panes::PaneHost,
    /// The split area (everything right of the left column), from the last
    /// layout: the status band and an overlay's dimming span it.
    split_rect: Rect,
    /// When `Some`, the user is typing a scrollback search query.
    search_input: Option<String>,
    /// Set when the shell should re-exec itself on exit (the daemon told it it
    /// is out of date, or a `shelbi reload` signalled a re-exec). Checked by
    /// [`run_with`] after the event loop ends.
    should_reexec: bool,
    /// This client's stable id for the attached-clients registry (generated once
    /// per process). The daemon-push listener registers under it, and "Detach
    /// Other Clients" detaches everyone *but* this id.
    client_id: String,
    /// How many *other* clients are attached right now (maintained by the
    /// background poller). Gates the "Detach Other Clients" palette command.
    other_clients: Arc<AtomicUsize>,
    /// Set (with a reason) when the daemon pushes a detach for this client
    /// (`shelbi detach` / another window's "Detach Other Clients"). The run loop
    /// observes it, quits, and prints the reason on exit.
    detach_signal: Arc<DetachSignal>,
    /// The one-time keyboard-protocol notice: shown from startup until its
    /// deadline, then cleared and never re-armed (see [`ShellState::notice_text`]).
    notice: Option<Notice>,
    /// One-time notices waiting for the one showing to go: the tmux
    /// root-table check's (`Plans/split-panes.md` 3.4).
    queued_notices: std::collections::VecDeque<String>,
    /// The tmux root-table read, off the UI thread, when nested in tmux.
    tmux_keys_rx: Option<Receiver<Option<String>>>,
    /// The open in-process overlay (removing-tmux Phase 4d), if any. Only one is
    /// open at a time; while open it captures input and draws over the main area.
    overlay: Option<ActiveOverlay>,
    /// The configured palette-open chord (`GlobalAction::OpenPalette`). The
    /// palette also always opens on Ctrl+Space (the plan's reserved key), so the
    /// opener is the union of this chord and Ctrl+Space.
    palette_chord: Option<KeyChord>,
    /// Acknowledgements (`tui-acknowledgements`): `Some` while it shows,
    /// full screen over everything (Settings included), with where Done
    /// returns to.
    acknowledgements: Option<(acknowledgements::Acknowledgements, AckReturn)>,
    /// Settings (`tui-settings-shell`): its pages' state, kept across visits.
    settings: SettingsShell,
    /// `Some` while Settings shows, standing in the sidebar's column and the
    /// main area over the view: what Back restores.
    settings_return: Option<SettingsReturn>,
    /// Settings' background loads and saves report here. One channel for all
    /// of them, so a superseded load still lands and its ticket drops it.
    settings_tx: Sender<SettingsMsg>,
    settings_rx: Receiver<SettingsMsg>,
    /// Reads Settings' General summary (disk in production; a fixture in tests).
    settings_reader: SettingsReader,
    /// Writes General's preferences to `config.yaml` (disk in production; the
    /// fixture in tests).
    settings_writer: settings::ConfigWriter,
    /// The config the test reader and writer share, in place of
    /// `~/.shelbi/config.yaml`.
    #[cfg(test)]
    settings_store: Arc<std::sync::Mutex<settings::FixtureConfig>>,
    /// Restarts a project's orchestrator (Settings ▸ Orchestrator): the
    /// daemon in production, a recorder in tests.
    orchestrator_restarter: OrchestratorRestarter,
    /// Reads Settings ▸ Workflows' config (disk in production; in tests a
    /// refusal unless a test points it at its own `SHELBI_HOME`).
    workflows_reader: WorkflowsReader,
    code_host_reader: CodeHostReader,
    /// The Issues page's and Sync now's service.
    tracker_service: TrackerServiceFor,
    /// The Documentation page's store and hub.
    docs_ports: DocsPortsFor,
    /// Where the Changelog is stored: Settings ▸ Changelog's and the
    /// Changelog page's set-up screen's hub.
    changelog_ask: ChangelogAskFor,
    /// Where Settings ▸ Phones works.
    phones_env: PhonesEnvFor,
    /// Detects General's installed tools (disk in production; a fixture in
    /// tests).
    tools_reader: ToolsReader,
    tailscale_reader: TailscaleReader,
    /// What the open panels' Edit / View Diff become after a General save.
    panel_tools: PanelToolsReader,
    /// `keys.yaml` for the Keybindings page (disk in production).
    keys_store: Arc<dyn KeysStore>,
    /// Reads Settings ▸ Agents' model (disk; in tests only a test's own
    /// `SHELBI_HOME`).
    agents_reader: AgentsReader,
    /// Reads Settings ▸ Workspaces' pool (disk in production; a fixture in
    /// tests).
    pool_reader: PoolReader,
    /// The shared workspace operations the Workspaces forms run
    /// (`pool_admin`'s in production; a test scripts them).
    pool_service: PoolService,
    /// Runs the machine form's saves (the shared service; scripted in tests).
    machine_service: shelbi_app::settings::machine_form::MachineService,
    /// Runs the machine form's readiness checks and setup, and records
    /// what they verify (`machine_readiness`'s in production; scripted in
    /// tests).
    readiness_service: shelbi_app::settings::machine_check::ReadinessService,
    /// How many refreshes were asked for (a test checks a committed pool
    /// change refreshes the sidebar, and a saved workflow the board).
    #[cfg(test)]
    refresh_requests: std::cell::Cell<usize>,
    /// A transient status line shown at the bottom of the main area (effect
    /// results, deferred-feature notes, background-job outcomes).
    status: Option<String>,
    /// GitHub retry notices from any thread (`stray_output`), installed by the
    /// run loop; `None` in tests that don't install the sink.
    retry_notices: Option<Receiver<stray_output::RetryNoticeMsg>>,
    /// The newest retry notice and when it stops showing. It takes the status
    /// band over [`Self::status`] while it shows, without replacing it.
    retry_notice: Option<(String, Instant)>,
    /// The floating toast over the main area (`Launching Zed…`): painted
    /// only, never focused; it expires on its own ([`Self::poll_toast`]).
    toast: shelbi_app::toast::ToastSlot,
    /// Where a program's copy goes, and the user's paste comes from.
    clipboard: OuterClipboard,
    /// The terminal window has the focus, as far as it says: one that doesn't
    /// report focus counts as having it.
    window_focused: bool,
    /// The page being opened was picked in the sidebar: its main pane takes
    /// the focus when it shows ([`Self::pick_row`]).
    arrive_on_main: bool,
    /// Editor app launches report a failure here (the error toast that
    /// replaces `Launching …`). Several may be in flight at once.
    toast_tx: std::sync::mpsc::Sender<shelbi_app::toast::Toast>,
    toast_rx: Receiver<shelbi_app::toast::Toast>,
    /// Clear the terminal and paint every cell on the next draw: Ctrl+L, a
    /// resize, focus regained. Recovers the screen from anything written over
    /// it outside ratatui.
    full_redraw: bool,
    /// The Changelog's and the Documentation's images, where the terminal
    /// draws kitty graphics: what's decoded, sent, and on screen.
    images: crate::kitty::Images,
    /// The image escapes the last frame produced, written after ratatui's
    /// flush inside the same synchronized update ([`draw`]).
    kitty_out: Vec<u8>,
    /// The Omarchy mode: Omarchy's active theme, polled from the loop.
    omarchy: crate::theme::OmarchyFollow,
    /// The cursor color last set on the terminal (a palette theme's), so it
    /// is sent only when it changes; `None`: the terminal's own.
    cursor_color: Option<shelbi_app::theme::Rgb>,
    /// A pending off-UI-thread job; its `Some` is the status to show when it
    /// finishes (`None`: show nothing). Blocking commands (e.g. the Zen toggle)
    /// run here so they never freeze the one event loop.
    job: Option<Receiver<Option<String>>>,
    /// A file (or directory) to open in the user's editor. The run loop takes it
    /// after handling input: it hands the terminal to the editor and waits, then
    /// restores the shell (the TUI's half of the palette's `edit:*` commands).
    pending_editor: Option<PathBuf>,
    /// The Documentation of the current project (the sidebar's Documentation row), built the
    /// first time it shows; a project switch drops it.
    docs: Option<docs::DocsPage>,
    /// The line to open [`Self::pending_editor`] at (the diff's `Ctrl-g`).
    pending_editor_line: Option<u32>,
    /// A remote session to open. The run loop takes it like
    /// [`Self::pending_editor`]: it hands the terminal to the other machine's
    /// Shelbi over `ssh` and waits (`remote_session`).
    pending_remote: Option<RemoteSession>,
    pending_github_projects_grant: bool,
    /// Where the palette's on-disk inputs come from (disk in production).
    palette_inputs: Arc<dyn PaletteInputs>,
    /// Test seam: when set, [`ShellState::dispatch_effect`] records each effect
    /// here instead of performing it, so a smoke test can assert what a UI path
    /// reached without running the effect.
    #[cfg(test)]
    effect_tap: Option<Vec<Effect>>,
    /// Test seam: the pages [`ShellState::open_url`] was asked to open, in
    /// order, instead of launching the browser.
    #[cfg(test)]
    opened_urls: Vec<String>,
    /// The changelog files opened or shown.
    #[cfg(test)]
    opened_files: Vec<Opening>,
    /// Test seam: what the branch rows copied, in order, instead of writing
    /// the clipboard.
    #[cfg(test)]
    copied: Vec<String>,
    /// The remote sessions opened, in a test (never opened for real).
    #[cfg(test)]
    opened_remotes: Vec<shelbi_app::launch::RemoteSession>,
    /// A pending off-UI-thread add-project scaffold. Separate from [`Self::job`]
    /// because on success the shell must switch to the new project on the UI
    /// thread, so the result is typed ([`CreateOutcome`]) rather than a bare
    /// status string.
    create_job: Option<Receiver<CreateOutcome>>,
    /// How Contact Us sends: the live endpoint, or a test's fake (never the
    /// network in a test).
    feedback_service: shelbi_app::feedback::FeedbackService,
    /// The Contact Us send that's out, off the UI thread.
    feedback_job: Option<Receiver<Result<(), shelbi_app::feedback::FeedbackError>>>,
    /// Close All Other Projects' quits, run off the UI thread: each project
    /// and how its quit went.
    close_others_job: Option<Receiver<Vec<ProjectClosed>>>,
    /// New task's create that's out, off the UI thread.
    new_task_job: Option<Receiver<Result<shelbi_app::new_task::Created, String>>>,
    /// Runs New task's create (the daemon's add, then the orchestrator
    /// hand-off): the live one, or a test's recorder.
    new_task_runner: NewTaskRunner,
    /// How the launch screen and Connect to Remote Session reach another
    /// machine (`None`: connecting isn't offered, so the palette doesn't
    /// list it), and start the daemon for a project they open: the live
    /// ones, or a test's fakes.
    remote: Option<Arc<dyn shelbi_app::launch::RemoteConnector>>,
    launch_daemon: Arc<dyn shelbi_app::launch::DaemonStarter>,
    should_quit: bool,
    /// A Quit Project / Quit Shelbi to run once the loop has ended and the
    /// terminal is restored ([`ShellState::run_pending_quit`]).
    pending_quit: Option<QuitAction>,
    dirty: bool,
}

/// A one-time notice (the keyboard protocol's, the tmux check's) and the
/// instant it auto-hides at.
struct Notice {
    text: String,
    until: Instant,
}

impl ShellState {
    fn new(project: &str, connector: Arc<dyn session::Connector>, caps: Caps) -> Self {
        Self::new_with(
            project,
            connector,
            caps,
            Arc::new(DaemonLifecycle),
            Arc::new(DaemonBootstrap),
        )
    }

    fn new_with(
        project: &str,
        connector: Arc<dyn session::Connector>,
        caps: Caps,
        lifecycle: Arc<dyn ShellLifecycle>,
        bootstrap: Arc<dyn Bootstrap>,
    ) -> Self {
        let notice = caps.keyboard_notice().map(|text| Notice {
            text: text.to_string(),
            until: Instant::now() + Duration::from_secs(NOTICE_SECS),
        });
        // Load the keymaps once: the palette's bindings and opener chord come
        // from here, and the embedded native-view handlers share them. A load
        // failure degrades to the embedded defaults; the sidebar surfaces the
        // diagnostic count.
        let (keymaps, diags) = load_keymaps(Some(project));
        #[cfg(not(test))]
        let keys_store: Arc<dyn KeysStore> = Arc::new(DiskKeys);
        #[cfg(test)]
        let keys_store: Arc<dyn KeysStore> = Arc::new(tests::MemKeys::default());
        let mut settings = SettingsShell::default();
        // The Keybindings page holds the bindings in effect: seed it from the
        // file the keymaps above came from, so what it lists is what runs.
        let keymaps = {
            let keys = settings.keys_mut();
            keys.set_project(Some(project.to_string()));
            keys.set_kitty(caps.kitty);
            let seeded = keys_store.read(Some(project)).is_ok_and(|text| keys.seed(text));
            if seeded {
                keys.keymaps().clone()
            } else {
                keymaps
            }
        };
        let palette_chord = keymaps
            .global
            .first_chord_for(GlobalAction::OpenPalette)
            .copied();
        let display_style = DisplayStyle::detect();
        // Claim the one-time first-run hint, else surface any keymap-diagnostic
        // count. Mirrors the former sidebar's launch status line.
        let startup_status = sidebar::sidebar_startup_status_line(diags.len());
        let (kanban, activity, machines) = build_embedded_apps(project, &keymaps);
        // Seed the sidebar width from the user's saved choice (if any). The
        // stored value is the raw user choice; `draw` clamps it to the live
        // window at render time without overwriting the saved value. A read
        // error (or a never-dragged divider) leaves the built-in default.
        let client = {
            let mut c = ClientState::new(project);
            if let Ok(Some(w)) = shelbi_state::sidebar_width() {
                c.set_sidebar_width(w);
            }
            c
        };
        let (settings_tx, settings_rx) = std::sync::mpsc::channel();
        let (decision_tx, decision_rx) = std::sync::mpsc::channel();
        let (toast_tx, toast_rx) = std::sync::mpsc::channel();
        // Tests never read the real `~/.shelbi` (and `load_project` may migrate).
        #[cfg(not(test))]
        let settings_reader: SettingsReader =
            Arc::new(shelbi_app::settings::summary::read);
        #[cfg(not(test))]
        let settings_writer: settings::ConfigWriter = Arc::new(|change| change.write());
        #[cfg(test)]
        let settings_store = Arc::new(std::sync::Mutex::new(settings::FixtureConfig::default()));
        #[cfg(test)]
        let (settings_reader, settings_writer) = settings::fixture_io(&settings_store);
        #[cfg(not(test))]
        let code_host_reader: CodeHostReader = Arc::new(shelbi_app::settings::properties::CodeHost::read);
        #[cfg(test)]
        let code_host_reader: CodeHostReader = Arc::new(|_: &str| None);
        #[cfg(not(test))]
        let workflows_reader: WorkflowsReader = Arc::new(shelbi_app::settings::workflows::load);
        #[cfg(test)]
        let workflows_reader: WorkflowsReader = Arc::new(|_: &str| Err("tests read no ~/.shelbi".to_string()));
        #[cfg(not(test))]
        let tracker_service: TrackerServiceFor = Arc::new(shelbi_orchestrator::tracker_connect::local_service);
        #[cfg(test)]
        let tracker_service: TrackerServiceFor = Arc::new(|_: &str| shelbi_app::settings::tracker::TrackerService {
            connect: Arc::new(|_| Err(shelbi_app::tracker_connect::ConnectError::Failed("tests connect nothing".into()))),
            linear: Arc::new(shelbi_app::linear_setup::fixture::answer),
            github: Arc::new(shelbi_app::github_setup::fixture::answer),
            sync_statuses: Arc::new(|| shelbi_app::tracker_connect::StatusSync::NotNeeded),
            preview: Arc::new(shelbi_app::tracker_connect::fixture::answer),
            local_issues: Arc::new(|| Ok(Default::default())),
            move_issues: Arc::new(shelbi_app::tracker_connect::fixture::moved),
            rules: Arc::new(shelbi_app::settings::board_rules::fixture::answer),
        });
        #[cfg(not(test))]
        let docs_ports: DocsPortsFor = Arc::new(|project: &str| {
            let name = project.to_string();
            let ask: shelbi_app::settings::docs::Ask =
                Arc::new(move |req| shelbi_app::docs::ask_local(&name, req));
            (shelbi_app::settings::store::Local::store(project), ask)
        });
        #[cfg(test)]
        let docs_ports: DocsPortsFor = Arc::new(|_: &str| tests::refusing_docs_ports());
        #[cfg(not(test))]
        let changelog_ask: ChangelogAskFor = Arc::new(|project: &str| {
            let name = project.to_string();
            Arc::new(move |req| shelbi_app::changelog_storage::ask_local(&name, req))
        });
        #[cfg(test)]
        let changelog_ask: ChangelogAskFor = Arc::new(|_: &str| {
            Arc::new(|_| shelbi_app::changelog_storage::StorageReply::Failed("tests reach no hub".into()))
        });
        #[cfg(not(test))]
        let phones_env: PhonesEnvFor = Arc::new(|| {
            shelbi_app::settings::phones::PhonesEnv::live(shelbi_app::phones::this_shelbi())
        });
        #[cfg(test)]
        let phones_env: PhonesEnvFor = Arc::new(|| Err("tests touch no authorized_keys".to_string()));
        #[cfg(not(test))]
        let orchestrator_restarter: OrchestratorRestarter =
            Arc::new(|project| shelbi_app::settings::orchestrator::restart(project, None));
        #[cfg(test)]
        let orchestrator_restarter: OrchestratorRestarter = Arc::new(|_: &str| Err("tests reach no daemon".to_string()));
        #[cfg(not(test))]
        let tools_reader: ToolsReader = Arc::new(|rescan| {
            if rescan {
                shelbi_state::tools::refresh_detected_tools()
            } else {
                shelbi_state::tools::detected_tools()
            }
        });
        #[cfg(test)]
        let tools_reader: ToolsReader = Arc::new(|_| settings::fixture_detected());
        #[cfg(not(test))]
        let tailscale_reader: TailscaleReader = {
            let ssh = crate::launch::ssh_actions();
            Arc::new(move || shelbi_app::settings::tailscale::read(&|host, name| ssh.busy(host, name)))
        };
        #[cfg(test)]
        let tailscale_reader: TailscaleReader = Arc::new(|| None);
        let panel_tools: PanelToolsReader = Arc::new(|project: &str, cfg: &shelbi_state::UserConfig| {
            // Tests never read a project from the real `~/.shelbi`.
            let diff_command = !cfg!(test)
                && shelbi_state::load_project(project).is_ok_and(|p| p.review_diff_command().is_some());
            let env = std::env::var("EDITOR").ok();
            let pane_editor = cfg.editor.clone().filter(|c| !c.is_app());
            PanelTools {
                editor_name: shelbi_state::resolve_editor_choice_from(cfg.editor.as_ref(), env.as_deref()).0.display_name(),
                apps: shelbi_orchestrator::tools::app_tools_for(cfg, diff_command),
                pane_editor_name: shelbi_state::resolve_editor_choice_from(pane_editor.as_ref(), env.as_deref())
                    .0
                    .display_name(),
            }
        });
        // The Agents page reads (and its saves write) a project's files; a
        // test that lands on it without its own `SHELBI_HOME` reads nothing.
        let agents_reader: AgentsReader = Arc::new(|project: &str| {
            if cfg!(test) && std::env::var_os("SHELBI_HOME").is_none() {
                return Err("tests read no ~/.shelbi".to_string());
            }
            shelbi_state::agents_config::AgentsConfig::load(project).map_err(|e| e.to_string())
        });
        #[cfg(not(test))]
        let (pool_reader, pool_service): (PoolReader, PoolService) = (
            Arc::new(shelbi_app::settings::workspaces::read),
            shelbi_orchestrator::pool_admin::workspace_service(),
        );
        #[cfg(test)]
        let (pool_reader, pool_service): (PoolReader, PoolService) =
            (Arc::new(settings::fixture_pool), settings::unavailable_pool_service());
        #[cfg(not(test))]
        let machine_service = shelbi_orchestrator::pool_admin::machine_service();
        #[cfg(test)]
        let machine_service = settings::unavailable_machine_service();
        #[cfg(not(test))]
        let readiness_service = shelbi_orchestrator::machine_readiness::service();
        #[cfg(test)]
        let readiness_service = settings::unavailable_readiness_service();
        #[cfg(not(test))]
        let feedback_service =
            shelbi_app::feedback::FeedbackService::live(shelbi_app::feedback::Client::Tui, env!("CARGO_PKG_VERSION"));
        #[cfg(test)]
        let feedback_service = shelbi_app::feedback::FeedbackService::offline(shelbi_app::feedback::Client::Tui);
        Self {
            client,
            sessions: SessionManager::new(project, connector.clone()).with_relauncher(
                std::sync::Arc::new(relaunch::PersistentRelauncher {
                    project: project.to_string(),
                    link: None,
                }),
            ),
            connector,
            lifecycle,
            bootstrap,
            startup_rx: None,
            startup_phase: None,
            check_tools: None,
            tools_rx: None,
            onboarding: None,
            review: None,
            review_rx: None,
            decisions: ReviewDecisions::default(),
            decision_tx,
            decision_rx,
            reject_reasons: HashMap::new(),
            review_backend: Arc::new(DaemonReviewBackend),
            review_opening: None,
            content_on_open: false,
            review_open_pending: None,
            review_asked: None,
            bump_clock: Instant::now(),
            bump_frame: 0,
            workspace: None,
            workspace_rx: None,
            workspace_opening: None,
            workers: None,
            link: Default::default(),
            make_workers: production_workers_factory(),
            skeletons: Arc::new(Mutex::new(HashMap::new())),
            layout_bus: None,
            last_review_reconcile: Instant::now(),
            reconcile_rx: None,
            caps,
            sidebar_model: None,
            provider_chip: None,
            sidebar_cache: HashMap::new(),
            kanban,
            activity,
            machines,
            jobs: crate::jobs::JobsPage::default(),
            reminders: crate::reminders::RemindersPage::default(),
            changelog: changelog::ChangelogPage::new(),
            changelog_issue_rx: None,
            issue_read_from: None,
            keymaps,
            display_style,
            startup_status,
            main_view: MainView::Session,
            sidebar_rect: Rect::default(),
            main_rect: Rect::default(),
            sidebar_dragging: false,
            divider_hover: false,
            pointer: None,
            overlay_buttons: Vec::new(),
            overlay_lit: None,
            reported_main: None,
            panes: panes::PaneHost::new(project, Arc::new(panes::LivePaneEnv)),
            split_rect: Rect::default(),
            search_input: None,
            should_reexec: false,
            client_id: shelbi_client::fresh_client_id(),
            other_clients: Arc::new(AtomicUsize::new(0)),
            detach_signal: Arc::new(DetachSignal::default()),
            notice,
            queued_notices: std::collections::VecDeque::new(),
            tmux_keys_rx: None,
            overlay: None,
            palette_chord,
            acknowledgements: None,
            settings,
            settings_return: None,
            settings_tx,
            settings_rx,
            settings_reader,
            settings_writer,
            #[cfg(test)]
            settings_store,
            orchestrator_restarter,
            workflows_reader,
            code_host_reader,
            tracker_service,
            docs_ports,
            changelog_ask,
            phones_env,
            tools_reader,
            tailscale_reader,
            panel_tools,
            keys_store,
            agents_reader,
            pool_reader,
            pool_service,
            machine_service,
            readiness_service,
            #[cfg(test)]
            refresh_requests: std::cell::Cell::new(0),
            status: None,
            retry_notices: None,
            retry_notice: None,
            toast: shelbi_app::toast::ToastSlot::default(),
            clipboard: OuterClipboard::detect(),
            window_focused: true,
            arrive_on_main: false,
            toast_tx,
            toast_rx,
            full_redraw: false,
            images: crate::kitty::Images::new(),
            kitty_out: Vec::new(),
            omarchy: crate::theme::OmarchyFollow::new(),
            cursor_color: None,
            job: None,
            pending_editor: None,
            docs: None,
            pending_editor_line: None,
            pending_remote: None,
            pending_github_projects_grant: false,
            palette_inputs: Arc::new(DiskPaletteInputs),
            #[cfg(test)]
            effect_tap: None,
            #[cfg(test)]
            opened_urls: Vec::new(),
            #[cfg(test)]
            opened_files: Vec::new(),
            #[cfg(test)]
            copied: Vec::new(),
            #[cfg(test)]
            opened_remotes: Vec::new(),
            create_job: None,
            feedback_service,
            feedback_job: None,
            close_others_job: None,
            new_task_job: None,
            new_task_runner: Arc::new(|project: &str, request: &shelbi_app::new_task::CreateRequest| {
                shelbi_app::new_task::create_live(project, request)
            }),
            remote: crate::launch::remote_connector(),
            launch_daemon: Arc::new(shelbi_app::launch::SharedDaemon),
            should_quit: false,
            pending_quit: None,
            dirty: true,
        }
    }

    /// The keyboard-protocol notice text to paint at `now`, or `None`. The
    /// notice shows from startup until its deadline; once the deadline passes it
    /// is cleared and this returns `None` forever after, so the banner is
    /// emitted exactly once per run and never re-armed. A queued notice
    /// takes over when the one showing goes.
    fn notice_text(&mut self, now: Instant) -> Option<String> {
        loop {
            match &self.notice {
                Some(n) if now < n.until => return Some(n.text.clone()),
                Some(_) => self.notice = None,
                None => {}
            }
            let text = self.queued_notices.pop_front()?;
            self.notice = Some(Notice { text, until: now + Duration::from_secs(NOTICE_SECS) });
        }
    }

    /// Show `text` once, for [`NOTICE_SECS`], after any notice showing now.
    fn arm_notice(&mut self, text: String) {
        if self.notice.is_some() {
            self.queued_notices.push_back(text);
        } else {
            self.notice = Some(Notice { text, until: Instant::now() + Duration::from_secs(NOTICE_SECS) });
        }
        self.dirty = true;
    }

    /// Inside tmux, read its root table off the UI thread: tmux takes those
    /// keys before Shelbi sees them, so a pane chord bound there never
    /// arrives (`Plans/split-panes.md` 3.4). [`Self::poll_tmux_keys`] says so.
    fn spawn_tmux_keys_check(&mut self) {
        if self.caps.nested != Some(caps::Nesting::Tmux) {
            return;
        }
        let (tx, rx) = std::sync::mpsc::channel();
        let spawned = std::thread::Builder::new()
            .name("shelbi-tmux-keys".into())
            .spawn(move || {
                let _ = tx.send(caps::read_tmux_root_table(caps::TMUX_KEYS_DEADLINE));
            });
        if spawned.is_ok() {
            self.tmux_keys_rx = Some(rx);
        }
    }

    /// Fold in the tmux root-table read when it lands.
    fn poll_tmux_keys(&mut self) -> bool {
        let Some(rx) = &self.tmux_keys_rx else { return false };
        match rx.try_recv() {
            Ok(table) => {
                self.tmux_keys_rx = None;
                table.is_some_and(|t| self.tmux_root_table_read(&t))
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => false,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                self.tmux_keys_rx = None;
                false
            }
        }
    }

    /// tmux's root table (`list-keys -T root`'s output) was read: name the
    /// pane chords in effect it takes, once. Whether it took any.
    fn tmux_root_table_read(&mut self, table: &str) -> bool {
        let hidden = caps::hidden_pane_chords(&caps::tmux_root_keys(table), &self.keymaps.pane);
        match caps::pane_keys_notice(&hidden, self.display_style) {
            Some(text) => {
                self.arm_notice(text);
                true
            }
            None => false,
        }
    }

    /// Take any GitHub retry notices that arrived, the newest showing for at
    /// least [`NOTICE_SECS`] (or the whole wait, if longer), and drop one whose
    /// time is up. Returns whether the status band changed.
    fn poll_retry_notices(&mut self, now: Instant) -> bool {
        let mut changed = false;
        if let Some(rx) = &self.retry_notices {
            while let Ok((line, wait)) = rx.try_recv() {
                let shown = wait.max(Duration::from_secs(NOTICE_SECS));
                self.retry_notice = Some((line, now + shown));
                changed = true;
            }
        }
        if matches!(&self.retry_notice, Some((_, until)) if now >= *until) {
            self.retry_notice = None;
            changed = true;
        }
        changed
    }

    /// Fold in an editor launch's failure (its error toast replaces
    /// `Launching …`) and drop a toast whose time is up. Returns whether the
    /// toast changed (the frame repaints).
    fn poll_toast(&mut self, now: Instant) -> bool {
        let mut changed = false;
        while let Ok(toast) = self.toast_rx.try_recv() {
            self.toast.show(toast, now);
            changed = true;
        }
        self.toast.expire(now) || changed
    }

    /// The branch row: copy the branch and say so with a toast.
    fn copy_branch(&mut self, branch: &str) {
        #[cfg(test)]
        self.copied.push(branch.to_string());
        #[cfg(not(test))]
        copy_to_clipboard(branch);
        self.toast.show(shelbi_app::task_rows::copied_branch(branch), Instant::now());
        self.dirty = true;
    }

    /// Edit in <editor> opens an app: say so with a `Launching <editor>…`
    /// toast at once, and run `launch` off the UI thread. A failure comes
    /// back as the error toast that replaces it ([`Self::poll_toast`]); a
    /// success shows nothing more (the app's window is the news).
    fn launch_editor_app(&mut self, editor_name: String, launch: impl FnOnce() -> Result<(), String> + Send + 'static) {
        use shelbi_app::toast::Toast;
        self.toast.show(Toast::launching_editor(&editor_name), Instant::now());
        self.dirty = true;
        let tx = self.toast_tx.clone();
        let name = editor_name.clone();
        let spawned = std::thread::Builder::new()
            .name("shelbi-editor-launch".into())
            .spawn(move || {
                if let Err(reason) = launch() {
                    let _ = tx.send(Toast::editor_launch_failed(&name, &reason));
                }
            });
        if let Err(e) = spawned {
            let _ = self.toast_tx.send(Toast::editor_launch_failed(&editor_name, &e.to_string()));
        }
    }

    /// The status band's text: a showing retry notice, else the status line.
    /// While the startup job runs, its note names the current phase behind a
    /// spinner, so a slow daemon or orchestrator never looks like a hang.
    fn status_text(&self) -> Option<String> {
        if let Some((line, _)) = &self.retry_notice {
            return Some(line.clone());
        }
        match (&self.status, &self.startup_phase) {
            (Some(s), Some(phase)) if s == STARTUP_STATUS => Some(phase.text()),
            _ => self.status.clone(),
        }
    }

    /// Whether a waiting review bump's spinner advanced a frame since the last
    /// draw (only while one waits, so an idle sidebar costs no redraws).
    fn tick_bump_spinner(&mut self) -> bool {
        let waiting = self
            .sidebar_model
            .as_ref()
            .is_some_and(|m| m.review_bumps.iter().any(|b| b.is_waiting()));
        if !waiting {
            return false;
        }
        let frame = (self.bump_clock.elapsed().as_millis() / sidebar::BUMP_FRAME_MS) as usize;
        if frame == self.bump_frame {
            return false;
        }
        self.bump_frame = frame;
        true
    }

    /// Whether the startup spinner advanced a frame since the last draw.
    fn tick_startup_spinner(&mut self) -> bool {
        match &mut self.startup_phase {
            Some(phase) if self.status.as_deref() == Some(STARTUP_STATUS) => phase.tick(),
            _ => false,
        }
    }

    /// Whether `k` is the redraw key: the `FocusMain` chord (Ctrl+L by
    /// default), which also repaints, as Ctrl+L conventionally does.
    fn is_redraw_key(&self, k: &KeyEvent) -> bool {
        crate::keymap::chord_from_event(*k)
            .is_some_and(|chord| self.keymaps.global.dispatch(chord) == Some(GlobalAction::FocusMain))
    }

    /// Leave the shown page when `sidebar` no longer has it and it has split
    /// panes, which are then seen to like any other gone page's
    /// ([`panes::PaneHost::sweep`]). A review otherwise closes by its own
    /// reconcile, and a removed workspace's empty view stays.
    fn leave_gone_page(&mut self, sidebar: &SidebarModel) {
        self.sync_page();
        if !self.panes.shown_page_is_gone(sidebar) {
            return;
        }
        if matches!(self.main_view, MainView::Review(_)) {
            self.leave_ended_review();
        } else {
            self.workspace = None;
            self.show(RowTarget::Session(SessionRef::Orchestrator));
        }
        self.sync_page();
    }

    fn apply_snapshot(&mut self, snap: ShellSnapshot) {
        if let Some(mut sidebar) = snap.sidebar {
            // The launch status line is startup state (claimed once), not a
            // per-refresh board read — stamp it onto the freshly-built model.
            sidebar.status_line = self.startup_status.clone();
            // Keep the selection in range as rows come and go.
            let view = SidebarView::build(&sidebar);
            self.client.clamp_selection(view.selectable_count());
            // Firm up an open workspace panel's header from the fresh model (the
            // same source the sidebar badge reads) so a late in-progress
            // assignment — or a handoff that idles the workspace — reflects in
            // the header within a poll tick, instead of freezing at the value it
            // held when the view opened. Only the header status and the built-in
            // diff follow; the panel's task title / description and content
            // sessions stay put.
            if let Some(ws) = self.workspace.as_mut() {
                let status = ws_status_from_model(&sidebar, ws.workspace());
                ws.set_header_status(status);
                let row = sidebar.workspaces.iter().find(|w| w.name == ws.workspace());
                let task = row.and_then(|w| w.current_task.clone());
                ws.follow_task(task.as_deref());
            }
            // An open review's server line follows its sidebar row, as the
            // desktop's Review view does.
            if let Some(review) = self.review.as_mut() {
                let row = sidebar.reviews.iter().find(|r| r.task_id == review.task_id());
                review.set_server(row);
            }
            self.leave_gone_page(&sidebar);
            self.panes.sweep(&sidebar);
            self.sidebar_model = Some(sidebar);
            // Keep an open palette's command list warm as the board refreshes.
            // Compute the entries first so the `&mut self.overlay` borrow doesn't
            // overlap the `&self` read in `palette_entries_from_model`.
            if self.overlay.is_some() {
                let entries = self.palette_entries_from_model();
                if let Some(ov) = &mut self.overlay {
                    ov.refresh_palette(entries);
                }
            }
            self.dirty = true;
        }
        // Fold the off-thread reads into the embedded native views (cheap, never
        // blocks). The apps keep their own interaction state (selection, scroll,
        // dropdowns, in-flight optimistic moves); this only swaps the data.
        if let Some(board) = snap.board {
            self.kanban.apply_board_data(board);
            self.dirty = true;
        }
        if let Some(activity) = snap.activity {
            self.activity.apply_activity_data(activity);
            self.dirty = true;
        }
        if let Some(machines) = snap.machines {
            self.machines.apply_data(machines);
            self.dirty = true;
        }
        if let Some(jobs) = snap.jobs {
            self.jobs.apply(jobs);
            // Repaint while it shows, so its "Started" ages tick over.
            if matches!(self.main_view, MainView::Native(View::Jobs)) {
                self.dirty = true;
            }
        }
        if let Some(reminders) = snap.reminders {
            self.reminders.apply(reminders);
            // Repaint while it shows, so its relative times tick over.
            if matches!(self.main_view, MainView::Native(View::Reminders)) {
                self.dirty = true;
            }
        }
    }

    /// Build the palette's entries from the current sidebar model via the
    /// shelbi-app command registry. Empty before the first snapshot lands.
    fn palette_entries_from_model(&self) -> Vec<shelbi_palette::Entry> {
        let (Some(project), Some(sidebar)) = (self.client.project(), self.sidebar_model.as_ref())
        else {
            return Vec::new();
        };
        let other_clients_attached = self.other_clients.load(Ordering::SeqCst) > 0;
        let mut model = shelbi_app::command_model::command_model_from(
            project,
            sidebar,
            other_clients_attached,
            self.palette_inputs.other_projects(project),
            self.palette_inputs.edit_targets(project),
        );
        model.open_others = self.palette_inputs.open_others(project);
        model.switch_session = self.shown_worker_session();
        // The split area's panes; not over Settings, where the pane keys
        // don't reach them either.
        model.panes = (!self.settings_open()).then(|| self.panes.layout().pane_model());
        let mut entries = CommandRegistry::new().entries(&with_launch(model, self.remote.is_some()));
        self.hint_pane_keys(&mut entries);
        entries
    }

    /// Show each pane row's key (Alt+\, Alt+h ...) as its shortcut, from the
    /// `pane` keymap in effect.
    fn hint_pane_keys(&self, entries: &mut [shelbi_palette::Entry]) {
        for entry in entries {
            let Some(command) = shelbi_app::panes::PaneCommand::from_id(&entry.id) else {
                continue;
            };
            let action = shelbi_state::keymap::PaneAction::from(command);
            entry.shortcut = self
                .keymaps
                .pane
                .first_chord_for(action)
                .map(|chord| shelbi_state::keymap::format_chord(chord, self.display_style));
        }
    }

    fn sidebar_view(&self) -> Option<SidebarView> {
        self.sidebar_model.as_ref().map(|m| {
            // With the daemon unreachable the rows claim no live state, and
            // the footer says why (the desktop's polling line).
            let unknown;
            let m = if self.link.statuses_unknown() {
                let mut model = m.with_statuses_unknown();
                if model.footer_status().is_empty() {
                    model.status_line = shelbi_app::daemon_link::UNREACHABLE_NOTE.to_string();
                }
                unknown = model;
                &unknown
            } else {
                m
            };
            SidebarView::build(m)
                .with_emoji(self.caps.emoji)
                .with_decisions(&self.decisions)
                .with_bump_frame(self.bump_frame)
        })
    }

    /// The per-frame sidebar inputs (the palette chord, the hovered footer
    /// button, whether the Search button or the project name is hovered),
    /// owned so the draw closure holds no borrow of the rest of the shell
    /// state.
    fn sidebar_chrome(&self) -> sidebar::SidebarChrome {
        sidebar::SidebarChrome::from_keymaps(&self.keymaps, self.display_style)
            .with_hover(self.footer_hover())
            .with_search_hover(self.search_hover())
            .with_name_hover(self.name_hover())
    }

    /// The pointer, while it is over the nav sidebar and that is what shows
    /// there: never under an overlay, Settings, or a review or workspace
    /// panel in the sidebar's column.
    fn sidebar_pointer(&self) -> Option<(u16, u16)> {
        let (x, y) = self.pointer?;
        let hidden = self.overlay.is_some()
            || self.settings_open()
            || self.acknowledgements_open()
            || matches!(self.main_view, MainView::Review(_) | MainView::Workspace(_))
            || self.docs_tree_shown();
        (!hidden && contains(self.sidebar_rect, x, y)).then_some((x, y))
    }

    /// The sidebar footer button under the pointer (see
    /// [`Self::sidebar_pointer`]).
    fn footer_hover(&self) -> Option<FooterButton> {
        let (x, y) = self.sidebar_pointer()?;
        self.sidebar_view()?
            .footer_button_at(self.sidebar_content_rect(), x, y)
    }

    /// Whether the pointer is over the header's Search button (see
    /// [`Self::sidebar_pointer`]).
    fn search_hover(&self) -> bool {
        self.sidebar_pointer().is_some_and(|(x, y)| {
            self.sidebar_view()
                .is_some_and(|v| v.search_button_hit(self.sidebar_content_rect(), x, y))
        })
    }

    /// Whether the pointer is over the header's project name (see
    /// [`Self::sidebar_pointer`]).
    fn name_hover(&self) -> bool {
        self.sidebar_pointer().is_some_and(|(x, y)| {
            self.sidebar_view()
                .is_some_and(|v| v.project_name_hit(self.sidebar_content_rect(), x, y))
        })
    }

    /// Record where the pointer is (`None`: the terminal lost focus, so it may
    /// be anywhere), repainting when that moves the sidebar's hover.
    fn track_pointer(&mut self, pointer: Option<(u16, u16)>) {
        let before = (self.footer_hover(), self.search_hover(), self.name_hover());
        self.pointer = pointer;
        if (self.footer_hover(), self.search_hover(), self.name_hover()) != before {
            self.dirty = true;
        }
        // A Settings table row under the pointer lights; one it left goes
        // dark (an overlay over Settings hides the hover).
        let under = pointer.filter(|_| self.overlay.is_none());
        if self.settings_open() && self.settings.hover_moved(under) {
            self.dirty = true;
        }
        // An overlay's button under the pointer lights; one it left goes back.
        if self.overlay.is_some() {
            let on = pointer.and_then(|(x, y)| self.overlay_buttons.iter().copied().find(|r| crate::panel::in_rect(*r, x, y)));
            if on != self.overlay_lit {
                self.dirty = true;
            }
        }
    }

    fn selection(&self) -> usize {
        self.client.sidebar_selection()
    }

    fn sidebar_width(&self) -> u16 {
        self.client.sidebar_width()
    }

    /// Open a sidebar target and move focus to the main area: a session attaches
    /// in the main area, a native view swaps it, and a review builds its
    /// interface there — every one of them takes main focus, so opening a row
    /// (click, Space, or Enter) lands the user on what they opened regardless of
    /// its kind. (Plain selection moves — arrows / j / k — never call this, so
    /// they leave focus on the sidebar and the main view unchanged.) Records the
    /// target as the current project's remembered view (via
    /// [`ClientState::set_view`]) so a later
    /// [`switch_project`](Self::switch_project) back to this project restores it
    /// — the per-client last-view-per-project memory the plan wants.
    fn show(&mut self, target: RowTarget) {
        self.arrive_on_main = false;
        // Opening any row — a session, a native view, a review, or a workspace
        // interface — moves keyboard focus to the main area immediately, up
        // front, before any off-thread open work. Owning the focus move here —
        // the one function every open path routes through (click, Enter/Space,
        // the palette) — rather than in each match arm or only when an async
        // open finally completes keeps focus and the focused-pane styling
        // uniform: a review / workspace open that is slow, fails to resolve, or
        // is already open never strands focus on the sidebar while the user
        // waits (the async builders below re-assert it on success, but the
        // failure and already-open paths never reach them). A machine group
        // header only toggles its collapse state — it is not an open — so it
        // leaves focus where it is.
        // A workspace's session is the daemon's: while it is unreachable,
        // say so rather than open nothing.
        if let RowTarget::Session(SessionRef::Workspace(name)) = &target {
            if self.link.statuses_unknown() {
                let note = shelbi_app::daemon_link::unreachable_open_note(name);
                self.toast.show(shelbi_app::toast::Toast::error(note), Instant::now());
                self.dirty = true;
                return;
            }
        }
        if !matches!(target, RowTarget::Machine(_)) {
            self.client.focus_main();
        }
        // A dev workspace that has a running task opens the *workspace sidebar* (a
        // transient interface like review, built off-thread) rather than
        // attaching its agent session in the main area under the nav sidebar. An
        // idle workspace keeps the nav sidebar and shows the idle placeholder (the
        // `RowTarget::Session` path below). Diverted before the view is recorded,
        // so a later Back restores the view that was active before the workspace
        // opened — the interface itself is never remembered.
        if let RowTarget::Session(SessionRef::Workspace(name)) = &target {
            if self.workspace_has_task(name) {
                let name = name.clone();
                self.begin_workspace(name);
                self.dirty = true;
                return;
            }
        }
        // Record the view first (a Review target has no `View` and is transient,
        // so it is deliberately not remembered).
        if let Some(view) = row_target_to_view(&target) {
            self.client.set_view(view);
        }
        match target {
            RowTarget::Session(r) => {
                // Leaving an open review / workspace for a session: drop the
                // interface so it stops rendering over the main area (it draws at
                // the frame level regardless of `main_view`). Dropping detaches
                // the content views; the daemon keeps the sessions, so reopening
                // reattaches (`rt-tui-idle-workspace-open`).
                self.review = None;
                self.workspace = None;
                self.main_view = MainView::Session;
                self.reported_main = None; // force a resize report for the new session
                // Record the view (orchestrator chat or a workspace session).
                let view = match &r {
                    SessionRef::Orchestrator => View::Session("orch".into()),
                    SessionRef::Workspace(w) => View::Session(w.clone()),
                    // Content sessions live inside the review / workspace
                    // interface's own manager, never the main one; these arms
                    // only keep the match exhaustive.
                    SessionRef::Review { slot, role } => {
                        View::Session(format!("review/{slot}/{role}"))
                    }
                    SessionRef::WorkspaceContent { workspace, role } => {
                        View::Session(format!("ws/{workspace}/{role}"))
                    }
                    // A split pane's session lives in its pane, never the
                    // main area.
                    SessionRef::Pane(id) | SessionRef::MachinePane { id, .. } => View::Session(format!("pane/{id}")),
                };
                self.client.set_view(view);
                self.sessions.show(r);
                // Focus moved to the main area up front, in `show`.
            }
            RowTarget::Native(v) => {
                // As above: a native view also replaces the main area, so drop
                // any open review / workspace interface drawn over it.
                self.review = None;
                self.workspace = None;
                self.client.set_view(v.clone());
                let docs = v == View::Docs;
                self.main_view = MainView::Native(v);
                // Focus moved to the main area up front, in `show` — so the
                // keyboard drives the board / feed / machines list immediately,
                // the same as opening a session. The Documentation's keys start in its
                // tree, which takes the sidebar's column.
                if docs {
                    self.open_docs();
                }
            }
            RowTarget::Review(id) => {
                // Review has no `View` variant (it is a transient interface, not a
                // remembered main view), so it is not recorded.
                self.begin_review(id);
            }
            RowTarget::Machine(name) => {
                // A machine group header toggles its collapse state (persisted to
                // `state.json`). Mirror the new state into the cached model so the
                // next render reflects it without waiting for a refresh tick; a
                // disk failure leaves the row reading what's on disk.
                match shelbi_state::toggle_sidebar_machine_collapsed(&name) {
                    Ok(now_collapsed) => {
                        if let Some(m) = self.sidebar_model.as_mut() {
                            if now_collapsed {
                                m.collapsed_machines.insert(name);
                            } else {
                                m.collapsed_machines.remove(&name);
                            }
                        }
                    }
                    Err(e) => self.status = Some(format!("collapse failed: {e}")),
                }
            }
        }
        self.dirty = true;
    }

    /// Switch this client to another open project, restoring the view it last
    /// had there (its default view the first time). The session manager is
    /// rebuilt for the new project and the restored view is applied to the main
    /// area. Agents in the old project keep running — switching is a view
    /// change, not a quit. Invoked from the command palette (`dispatch_effect`).
    /// Build (or rebuild) the background workers for the current project and ask
    /// the fresh refresher for a snapshot right away, so the new project's views
    /// render without waiting for the periodic tick. The previous bundle (if any)
    /// is [retired](retire): its threads wind down off the UI thread, and its
    /// receivers go with it, so any in-flight read from the old project is
    /// discarded rather than rendered.
    fn start_project_workers(&mut self) {
        let project = self.client.project().unwrap_or_default().to_string();
        let make = self.make_workers.clone();
        if let Some(old) = self.workers.replace(make(&project)) {
            retire(old);
        }
        // A new subscription: nothing known about its link yet.
        self.link = Default::default();
        self.request_refresh();
    }

    /// Build every registered project's config-only sidebar skeleton off the UI
    /// thread (see [`ShellState::skeletons`]), replacing the set in one swap when
    /// done. Run once after the first frame; a project added later just falls
    /// back to the bare skeleton on its first switch.
    fn spawn_skeleton_prefetch(&self) {
        let skeletons = self.skeletons.clone();
        let _ = std::thread::Builder::new()
            .name("shelbi-shell-skeletons".into())
            .spawn(move || {
                let built: HashMap<String, SidebarModel> = shelbi_state::list_projects()
                    .unwrap_or_default()
                    .into_iter()
                    .filter_map(|p| {
                        shelbi_orchestrator::sidebar_model::read_config_skeleton(&p.name)
                            .map(|m| (p.name, m))
                    })
                    .collect();
                *skeletons.lock().unwrap_or_else(|p| p.into_inner()) = built;
            });
    }

    /// The sidebar model a switch into `project` paints on its first frame, from
    /// memory only: the model it had when last left (warm — populated), else its
    /// prefetched config skeleton (cold — label + workspace rows with a loading
    /// badge), else the bare skeleton (nav rows + "Loading…"). Each source is
    /// read only for `project`'s own key.
    fn switch_frame_sidebar(&self, project: &str) -> SidebarModel {
        if let Some(cached) = self.sidebar_cache.get(project) {
            return cached.clone();
        }
        // `try_lock`: the prefetch holds the lock only for its final swap, but
        // the switch frame must never wait on it.
        let prefetched = self
            .skeletons
            .try_lock()
            .ok()
            .and_then(|m| m.get(project).cloned());
        prefetched.unwrap_or_else(|| SidebarModel::skeleton(project))
    }

    /// Ask the current project's refreshers (the core snapshot and the activity
    /// feed) for fresh data. No-op before the workers are started.
    fn request_refresh(&self) {
        #[cfg(test)]
        self.refresh_requests.set(self.refresh_requests.get() + 1);
        if let Some(w) = self.workers.as_ref() {
            w.refresher.request();
            w.activity_refresher.request();
            w.closed_refresher.request();
            w.changelog_refresher.request();
        }
    }

    /// Drain the current project's change subscriber, returning whether any change
    /// arrived and the names of the workspaces whose change carried one (so the
    /// shown-workspace idle attach can be retried). No-op before the workers are
    /// started.
    fn drain_change_wakes(&mut self) -> (bool, Vec<String>) {
        use shelbi_app::changes::ChangeWake;
        let mut changed = false;
        let mut woke = Vec::new();
        let mut docs = Vec::new();
        if let Some(w) = self.workers.as_ref() {
            while let Ok(wake) = w.change_rx.try_recv() {
                // Docs change refreshes the Documentation, not the board.
                changed |= !wake.is_docs();
                match wake {
                    ChangeWake::Workspace(ws) => woke.push(ws),
                    wake if wake.is_docs() => docs.push(wake),
                    _ => {}
                }
            }
        }
        for wake in docs {
            self.docs_woke(wake);
        }
        (changed, woke)
    }

    // --- Documentation (docs-tui) ----------------------------------------------------

    /// Whether the Documentation's tree stands in the sidebar's column.
    fn docs_tree_shown(&self) -> bool {
        matches!(self.main_view, MainView::Native(View::Docs))
            && self.docs.as_ref().is_some_and(|w| w.tree_open)
    }

    /// The current project's Documentation, built (over the project's hub) if it
    /// isn't yet.
    fn ensure_docs(&mut self) -> Option<&mut docs::DocsPage> {
        let project = self.client.project()?.to_string();
        if self.docs.as_ref().is_none_or(|w| w.project() != project) {
            let (store, ask) = (self.docs_ports)(&project);
            self.docs = Some(docs::DocsPage::new(project, store, ask));
        }
        self.docs.as_mut()
    }

    /// The Documentation row opened: its tree takes the sidebar's column, with the
    /// keys.
    fn open_docs(&mut self) {
        if let Some(page) = self.ensure_docs() {
            page.open();
        }
        self.client.focus_sidebar();
        self.dirty = true;
    }

    /// Carry out what a Documentation key or click asked for.
    fn apply_docs_step(&mut self, step: docs::DocsStep) {
        match step {
            docs::DocsStep::Stay => {}
            docs::DocsStep::Back => {
                // The nav comes back, on the Documentation row; the document stays.
                if let Some(page) = self.docs.as_mut() {
                    page.tree_open = false;
                }
                self.client.focus_sidebar();
                if let Some(view) = self.sidebar_view() {
                    let count = view.selectable_count();
                    let at = (0..count).find(|&i| view.target_at(i) == Some(RowTarget::Native(View::Docs)));
                    if let Some(i) = at {
                        self.client.select(i, count);
                    }
                }
            }
            docs::DocsStep::FocusDoc => self.client.focus_main(),
            docs::DocsStep::FocusTree => {
                if let Some(page) = self.docs.as_mut() {
                    page.tree_open = true;
                }
                self.client.focus_sidebar();
            }
        }
        self.dirty = true;
    }

    /// A `docs` or `docs-status` change from the hub.
    fn docs_woke(&mut self, wake: shelbi_app::changes::ChangeWake) {
        let Some(page) = self.docs.as_mut() else {
            return;
        };
        match wake {
            shelbi_app::changes::ChangeWake::Docs { paths, moves } => page.changed(&paths, &moves),
            shelbi_app::changes::ChangeWake::DocsStatus { status } => page.status_changed(&status),
            _ => {}
        }
    }

    /// Fold in the Documentation's finished hub work, and while it shows keep the
    /// hub pulling often. `true` when something landed.
    fn poll_docs(&mut self) -> bool {
        let shown = matches!(self.main_view, MainView::Native(View::Docs));
        let Some(page) = self.docs.as_mut() else {
            return false;
        };
        let mut moved = false;
        if shown {
            page.tick(Instant::now());
            moved = page.tick_setup(Instant::now());
        }
        page.poll() || moved
    }

    /// A Documentation edit the editor is done with.
    fn docs_edit_returned(&mut self, edit: docs::DocsEdit, editor: Result<(), String>) {
        match self.docs.as_mut() {
            Some(page) => page.finish_edit(edit, editor),
            None => self.status = Some(format!("The docs closed; your copy of {} is at {}", edit.path, edit.file.display())),
        }
        self.dirty = true;
    }

    /// Follow the current project's change subscription at `now`
    /// ([`shelbi_app::daemon_link::LinkWatch`]): the sidebar repaints when the
    /// link it shows changes. Whether a read must be requested now (the daemon
    /// came back: the link stays down until a read made since lands).
    fn observe_link(&mut self, now: Instant) -> bool {
        use shelbi_app::daemon_link::LinkStep;
        let Some(w) = self.workers.as_ref() else {
            return false;
        };
        let connected = w.connected.load(Ordering::Acquire);
        match self.link.observe(connected, now, w.refresher.reads()) {
            LinkStep::Same => false,
            LinkStep::Reconnected => true,
            LinkStep::Show(_) => {
                self.dirty = true;
                false
            }
        }
    }

    /// Take the freshest snapshot and apply it, then let the link follow: a
    /// read made since the daemon came back restores the rows' live state in
    /// the same frame that draws it. Whether one landed.
    fn apply_latest_snapshot(&mut self) -> bool {
        let Some(snap) = self.latest_snapshot() else {
            return false;
        };
        self.apply_snapshot(snap);
        if let Some(w) = self.workers.as_ref() {
            if let shelbi_app::daemon_link::LinkStep::Show(_) = self.link.read_landed(w.refresher.reads()) {
                self.dirty = true;
            }
        }
        true
    }

    /// The freshest snapshot from the current project's refresher, or `None`. A
    /// snapshot still queued from a just-replaced (old-project) refresher went out
    /// with that refresher's receiver, so this only ever yields the current
    /// project's data.
    fn latest_snapshot(&self) -> Option<ShellSnapshot> {
        self.workers.as_ref().and_then(|w| w.refresher.latest())
    }

    /// The freshest activity read from the current project's activity refresher,
    /// or `None`. Like [`Self::latest_snapshot`], a read still queued from a
    /// just-replaced (old-project) refresher went out with that refresher's
    /// receiver, so this only ever yields the current project's activity data.
    fn latest_activity(&self) -> Option<ActivityData> {
        self.workers
            .as_ref()
            .and_then(|w| w.activity_refresher.latest())
    }

    /// The freshest terminal `done`/`canceled` page from the current project's
    /// closed refresher, or `None`. Like [`Self::latest_snapshot`], a read still
    /// queued from a just-replaced (old-project) refresher went out with that
    /// refresher's receiver, so this only ever yields the current project's data.
    /// The outer `Option` is "a read landed"; the inner is the read's own result
    /// (`Err` when the store couldn't be built or the fetch failed).
    fn latest_closed(&self) -> Option<Result<ClosedPageRead, String>> {
        self.workers.as_ref().and_then(|w| w.closed_refresher.latest())
    }

    /// A changelog read that landed since the last tick, if the changelog
    /// changed (`None` when it didn't, or nothing landed). Like
    /// [`Self::latest_snapshot`], only ever the current project's.
    ///
    /// Each queued read is looked at, not just the newest: a read that found
    /// the changelog changed can be followed, before this tick, by one that
    /// found it unchanged since (two requests in a row, as starting the
    /// workers and the first tick make). Taking only the newest would drop
    /// the change, and the page would wait on it until the next one.
    fn latest_changelog(&self) -> Option<shelbi_app::changelog::ChangelogData> {
        let w = self.workers.as_ref()?;
        let mut newest = None;
        while let Some(read) = w.changelog_refresher.recv_timeout(Duration::ZERO) {
            if read.is_some() {
                newest = read;
            }
        }
        newest
    }

    fn switch_project(&mut self, project: &str) {
        // Switching to the already-current project (e.g. Enter on the current
        // row in the palette's Projects column) is a no-op; skip the session
        // rebuild so it doesn't needlessly detach and reconnect.
        if self.client.project() == Some(project) {
            return;
        }
        // Stash the project we're leaving so switching back is a warm, immediate
        // paint rather than a skeleton flash (keyed by name, applied only for its
        // own key below).
        let leaving = self.client.project().map(str::to_string);
        if let (Some(current), Some(model)) = (leaving, self.sidebar_model.clone()) {
            self.sidebar_cache.insert(current, model);
        }
        // `ClientState::switch_project` records the current project's view and
        // restores the new project's remembered (or default) view.
        self.client.switch_project(project);
        // Nothing below may block: the next frame must show the target project.
        // Every piece of the old project's state whose `Drop` joins a thread (the
        // worker bundle, the embedded apps' reachability prober, the sessions'
        // connections) is swapped out and retired off the UI thread in one batch.
        //
        // Rebuild the session manager for the new project (the old project's
        // connection detaches, never kills).
        let old_sessions = std::mem::replace(
            &mut self.sessions,
            SessionManager::new(project, self.connector.clone()).with_relauncher(
                std::sync::Arc::new(relaunch::PersistentRelauncher {
                    project: project.to_string(),
                    link: None,
                }),
            ),
        );
        // Rebuild the embedded native-view apps for the new project. This resets
        // their `project_name` — which card moves, `load more` and workspace-open
        // actions target, otherwise still the launch project after a switch — and
        // clears the previous project's board / activity / machines data so it is
        // never shown (the fresh reads refill them). Interaction state (selection,
        // scroll, in-flight optimistic moves) resetting is correct: it belonged to
        // the project we left.
        // The new project's bindings (its `projects.<name>` block over the
        // defaults), from the file already in effect: no read.
        self.settings.keys_mut().set_project(Some(project.to_string()));
        self.apply_keymaps();
        let (mut kanban, activity, machines) = build_embedded_apps(project, &self.keymaps);
        // Show the board's own "Loading…" overlay (not bare empty columns) until
        // the first off-thread read for the new project lands.
        kanban.input.loading = true;
        let old_apps = (
            std::mem::replace(&mut self.kanban, kanban),
            std::mem::replace(&mut self.activity, activity),
            std::mem::replace(&mut self.machines, machines),
        );
        self.jobs = crate::jobs::JobsPage::default();
        self.reminders = crate::reminders::RemindersPage::default();
        self.changelog = changelog::ChangelogPage::new();
        self.changelog_issue_rx = None;
        self.issue_read_from = None;
        self.docs = None;
        // An open review / workspace interface belongs to the project we left: it
        // renders over the sidebar column and main area regardless of
        // `main_view`, so drop it (detaching its content view) along with any
        // open/load still in flight for it, whose late result must not land in
        // the new project.
        let old_interfaces = (self.review.take(), self.workspace.take());
        // The onboarding belongs to the project we left too; the target's
        // startup brings its own up if it needs one.
        self.onboarding = None;
        self.review_rx = None;
        self.decisions.clear();
        self.review_opening = None;
        self.content_on_open = false;
        self.review_open_pending = None;
        self.reconcile_rx = None;
        self.workspace_rx = None;
        self.workspace_opening = None;
        retire((old_sessions, old_apps, old_interfaces));
        // The panes are the project's: the old project's detach (their
        // sessions keep running) and the new one's come back.
        self.panes.switch_project(project);
        // Paint the target project's sidebar chrome at once, from memory only
        // (cached model, else prefetched config skeleton, else bare skeleton).
        // Either way the previous project's rows are gone this frame, and the
        // fresh off-thread read below replaces it within ~one refresh.
        self.sidebar_model = Some(self.switch_frame_sidebar(project));
        // Rebuild the background workers (snapshot + activity + closed refreshers,
        // change / layout subscribers) for the new project, retiring the old
        // project's bundle off the UI thread. Without this the sidebar, board and review interface
        // keep reading the launch project. `layout_bus` needs no rebind (it is
        // project-agnostic and filtered per tick); the daemon-push client
        // registration keeps its launch-project tag, which is informational only
        // (re-exec and detach notices don't depend on the active project).
        self.start_project_workers();
        self.reported_main = None;
        // Apply the restored view to the main area.
        let restored = self.client.view().clone();
        self.apply_restored_view(restored);
        // Bring up the new project's orchestrator off the UI thread, exactly as a
        // fresh launch in it would: without this only the launch project's
        // orchestrator was ever started, so a project whose orchestrator crashed
        // (or was never opened this run) showed an empty orchestrator view.
        // `ensure_dashboard` is idempotent (a live session is left alone, and the
        // per-project dashboard lock serializes racing callers), so switching
        // into a running project or back and forth never double-launches. This
        // replaces any still-pending startup job, dropping its receiver.
        self.status = Some(STARTUP_STATUS.to_string());
        self.spawn_startup();
        self.spawn_tools_check(project);
        // Settings stays up on the same page, now for the new project: its
        // project data reloads, and a load still in flight for the old one is
        // dropped when it lands. Back lands on the new project's sidebar.
        if let Some(ret) = self.settings_return.as_mut() {
            ret.focus = Focus::Sidebar;
            ret.selection = 0;
            self.settings.project_changed();
            self.load_settings(false);
        }
        self.dirty = true;
    }

    /// Apply a [`View`] (as restored by a project switch) to the main area
    /// without re-recording it (it is already the client's current view).
    fn apply_restored_view(&mut self, view: View) {
        match view_to_row_target(&view) {
            RowTarget::Session(r) => {
                self.main_view = MainView::Session;
                self.sessions.show(r);
                // A restored session view keeps sidebar focus — a switch lands
                // the user on the sidebar (see `ClientState::switch_project`).
            }
            RowTarget::Native(v) => {
                let docs = v == View::Docs;
                self.main_view = MainView::Native(v);
                if docs {
                    if let Some(page) = self.ensure_docs() {
                        page.open();
                    }
                }
            }
            RowTarget::Review(id) => self.main_view = MainView::Review(id),
            // `view_to_row_target` never yields a machine-toggle target (it has
            // no `View`), so this arm is only for exhaustiveness.
            RowTarget::Machine(_) => {}
        }
    }

    /// Leave the TUI via `action`. All three stop the event loop. `CloseUi`
    /// touches no sessions (they outlive the client). `QuitProject`/`QuitShelbi`
    /// go through the daemon's control socket once the loop has ended and the
    /// terminal is restored ([`run_pending_quit`](Self::run_pending_quit)), so
    /// the quit's progress shows on the normal screen instead of the UI sitting
    /// frozen while the daemon works.
    fn quit(&mut self, action: QuitAction) {
        match action {
            // Nothing to do to the sessions: dropping the shell detaches (never
            // kills) its connections, so agents keep running and a reopen
            // reattaches.
            QuitAction::CloseUi => {}
            QuitAction::QuitProject | QuitAction::QuitShelbi => self.pending_quit = Some(action),
        }
        self.should_quit = true;
    }

    /// Run the quit [`quit`](Self::quit) deferred, if any. Called after the
    /// terminal is restored.
    fn run_pending_quit(&mut self) {
        match self.pending_quit.take() {
            Some(QuitAction::QuitProject) => {
                if let Some(project) = self.client.project() {
                    self.lifecycle.quit_project(project);
                }
            }
            Some(QuitAction::QuitShelbi) => self.lifecycle.quit_shelbi(),
            Some(QuitAction::CloseUi) | None => {}
        }
    }

    /// Detach every *other* client attached to this session, leaving this window
    /// running (the palette's "Detach Other Clients"). A best-effort control-socket
    /// round-trip; the outcome lands in the status line.
    fn detach_other_clients(&mut self) {
        let reason = format!("Detached by another window on {}.", shelbi_client::hostname());
        let selector = shelbi_proto::control::DetachSelector::AllExcept {
            client_id: self.client_id.clone(),
        };
        self.status = Some(match connect_control() {
            Some(mut client) => match client.detach_clients(selector, &reason) {
                Ok(0) => "No other windows are attached.".to_string(),
                Ok(n) => format!("Detached {n} other window{}.", if n == 1 { "" } else { "s" }),
                Err(e) => format!("Could not detach other windows: {e}"),
            },
            None => "Could not reach the daemon to detach other windows.".to_string(),
        });
        self.dirty = true;
    }

    fn activate_selection(&mut self) {
        if let Some(view) = self.sidebar_view() {
            if let Some(target) = view.target_at(self.selection()) {
                self.pick_row(target);
            }
        }
    }

    /// Retry the main-area attach when one of `changed_workspaces` is the
    /// workspace currently shown and its session was idle/failed — so a session
    /// that just started attaches without the user re-selecting the row
    /// (`rt-tui-idle-workspace-open`). Returns whether a retry was kicked.
    fn retry_shown_workspace(&mut self, changed_workspaces: &[String]) -> bool {
        if !matches!(self.main_view, MainView::Session) {
            return false;
        }
        let shown = match self.sessions.current_target() {
            Some(SessionRef::Workspace(name)) => name.clone(),
            _ => return false,
        };
        if changed_workspaces.contains(&shown) {
            self.sessions.retry_if_stale()
        } else {
            false
        }
    }

    // --- event handling ----------------------------------------------------

    fn handle_event(&mut self, ev: Event) {
        // What the event did to the page shows in the panes at once, so the
        // next event of the same batch lands on the right ones.
        self.sync_page();
        self.route_event(ev);
        self.sync_page();
    }

    /// The page the main area shows, whose split panes stand beside it.
    /// `None` over Settings, which has none.
    fn shown_page(&self) -> Option<Page> {
        if self.settings_open() {
            return None;
        }
        Some(match &self.main_view {
            MainView::Review(task) => Page::Review(task.clone()),
            MainView::Workspace(name) => Page::Workspace(name.clone()),
            MainView::Native(view) => Page::of(view),
            // The chat, or an idle workspace's session.
            MainView::Session => match self.client.view() {
                view @ View::Session(_) => Page::of(view),
                _ => Page::Orchestrator,
            },
        })
    }

    /// Bring the split panes in line with the page the main area shows.
    /// Every way of navigating ends in a new [`MainView`], so this follows
    /// them all: it runs around each event, on each tick and before a frame.
    fn sync_page(&mut self) {
        let page = self.shown_page();
        let menu_open = self.panes.menu_is_open();
        if !self.panes.show_page(page) {
            return;
        }
        // The load menu was for a pane of the page that was left: it closes
        // as if dismissed, its pane still choosing.
        if menu_open && matches!(self.overlay, Some(ActiveOverlay::Palette(_))) {
            self.overlay = None;
        }
        if std::mem::take(&mut self.arrive_on_main) {
            self.panes.focus_main();
        }
        self.dirty = true;
    }

    /// Open `target` as a pick in the sidebar does: its page's main pane
    /// takes the keyboard, whichever pane last had it there. (Any other way
    /// to a page comes back to the pane that last had it.)
    fn pick_row(&mut self, target: RowTarget) {
        self.show(target);
        self.arrive_on_main = true;
        self.sync_page();
        // The page was up already, unless it is still being opened.
        if self.arrive_on_main && self.review_opening.is_none() && self.workspace_opening.is_none() {
            self.arrive_on_main = false;
            if let Some((from, to)) = self.panes.focus_main() {
                self.pane_focus_moved(&from, &to);
            }
        }
    }

    fn route_event(&mut self, ev: Event) {
        // A full repaint on resize, focus regained, and Ctrl+L (wherever focus
        // is, overlay or not; the key still does its usual job below), so
        // anything written over the screen outside ratatui is wiped.
        let repaint = match &ev {
            Event::Resize(_, _) | Event::FocusGained => true,
            Event::Key(k) => terminal_view::is_actionable(k) && self.is_redraw_key(k),
            _ => false,
        };
        if repaint {
            self.full_redraw = true;
            self.dirty = true;
        }
        // A resize can come with a font-size change: images size from the
        // cell's pixels.
        if matches!(ev, Event::Resize(_, _)) {
            self.images.refresh_cell_size();
        }
        // The pointer, wherever input goes next (an overlay included), so the
        // footer's hover is right the moment the sidebar shows again.
        match &ev {
            Event::Mouse(m) => self.track_pointer(Some((m.column, m.row))),
            Event::FocusLost => self.track_pointer(None),
            _ => {}
        }
        match &ev {
            Event::FocusLost => self.window_focused = false,
            // Typing in it says so too.
            Event::FocusGained | Event::Key(_) | Event::Paste(_) => self.window_focused = true,
            _ => {}
        }
        // An open overlay captures input: keys and clicks drive it, not the
        // sidebar or the agent beneath it.
        if self.overlay.is_some() {
            match ev {
                Event::Key(k) if terminal_view::is_actionable(&k) => {
                    let outcome = self
                        .overlay
                        .as_mut()
                        .unwrap()
                        .handle_key(k, &self.keymaps);
                    self.apply_overlay_event(outcome);
                    self.dirty = true;
                }
                Event::Mouse(m) => {
                    // Overlays center on the full window (sidebar + main), so
                    // hit-test against that same rect — clicks land on the right
                    // row even where the overlay covers the sidebar.
                    let area = self.full_area();
                    let outcome = self.overlay.as_mut().unwrap().handle_mouse(m, area);
                    self.apply_overlay_event(outcome);
                    self.dirty = true;
                }
                Event::Resize(_, _) => self.dirty = true,
                // A paste goes into the overlay's text field (Contact Us),
                // never the session under it.
                Event::Paste(text) if self.overlay.as_mut().unwrap().paste(&text) => self.dirty = true,
                // Focus changes and key releases are ignored while an overlay
                // is up.
                _ => {}
            }
            return;
        }
        // Acknowledgements stands over everything like a window of its own:
        // it takes every key and click (none reaches Settings or a session
        // under it), and a paste types into its search.
        let area = self.full_area();
        if let Some((view, _)) = self.acknowledgements.as_mut() {
            let step = match ev {
                Event::Key(k) if terminal_view::is_actionable(&k) => view.handle_key(k),
                Event::Mouse(m) => view.handle_mouse(m, area),
                Event::Paste(s) => {
                    view.paste(&s);
                    acknowledgements::Step::Stay
                }
                Event::Resize(_, _) => acknowledgements::Step::Stay,
                _ => return,
            };
            self.apply_acknowledgements_step(step);
            return;
        }
        match ev {
            Event::Key(k) => self.handle_key(k),
            Event::Mouse(m) => self.handle_mouse(m),
            Event::Paste(s) => self.deliver_paste(&s),
            Event::FocusGained => self.forward_focus(true),
            Event::FocusLost => self.forward_focus(false),
            Event::Resize(_, _) => self.dirty = true,
        }
    }

    /// Settle what programs in the terminals asked of the clipboard. Only the
    /// terminal the keyboard goes to gets anything; the others are refused.
    fn settle_clipboard(&mut self, now: Instant) -> bool {
        let here = self.window_focused
            && self.overlay.is_none()
            && self.acknowledgements.is_none()
            && !self.settings_open()
            && self.focus_is_main();
        let main = here && self.panes.main_focused();
        let session = main && matches!(self.main_view, MainView::Session) && !self.onboarding_shown();
        let (outer, mut toasts) = (&self.clipboard, Vec::new());
        let mut settled = self.sessions.settle_clipboard(session, outer, &mut toasts);
        if let Some(r) = self.review.as_mut() {
            let shown = main && matches!(self.main_view, MainView::Review(_));
            settled |= r.settle_clipboard(shown, outer, &mut toasts);
        }
        if let Some(w) = self.workspace.as_mut() {
            let shown = main && matches!(self.main_view, MainView::Workspace(_));
            settled |= w.settle_clipboard(shown, outer, &mut toasts);
        }
        settled |= self.panes.settle_clipboard(here && !main, outer, &mut toasts);
        for toast in toasts {
            self.toast.show(toast, now);
        }
        settled
    }

    fn focus_is_main(&self) -> bool {
        self.client.focus() == Focus::Main
    }

    /// Deliver a bracketed paste to whatever session the main area currently
    /// shows — the orchestrator / workspace agent for a plain session, or the
    /// content session (review agent, workspace agent, diff, editor) owned by an
    /// open review or workspace interface — routing through that session's own
    /// manager so the inner program's bracketed-paste encoding is preserved.
    ///
    /// A terminal reports a drag-and-drop of a file as a bracketed paste of the
    /// dropped path, and Claude Code attaches an image from such a path. A drop
    /// targets the window, not whatever list holds keyboard focus, so it must
    /// reach the main-area session even when the nav sidebar or an interface
    /// panel is focused; focus follows the paste to the main area so the user
    /// can keep typing there afterward. Native board/activity/machines views
    /// have no terminal session, so a drop over one is a no-op.
    fn deliver_paste(&mut self, text: &str) {
        // Over Settings a paste goes into the Keybindings search or the
        // field being typed, if one has the keyboard; it (or a dropped file)
        // never reaches the session under it.
        if self.settings_open() {
            if self.settings.paste(text) {
                self.dirty = true;
            }
            return;
        }
        // A split pane with the focus takes it (a drop, too: it targets the
        // pane the user is in).
        if !self.panes.main_focused() {
            self.client.focus_main();
            self.panes.paste(text);
            self.dirty = true;
            return;
        }
        match self.main_view {
            MainView::Session if self.onboarding_shown() => {
                self.client.focus_main();
                if let Some(page) = self.onboarding.as_mut() {
                    page.paste(text);
                }
                self.dirty = true;
            }
            MainView::Session => {
                self.client.focus_main();
                self.sessions.send_paste(text);
                self.dirty = true;
            }
            MainView::Review(_) => {
                self.client.focus_main();
                if let Some(r) = self.review.as_mut() {
                    r.paste_into_content(text);
                }
                self.dirty = true;
            }
            MainView::Workspace(_) => {
                self.client.focus_main();
                if let Some(w) = self.workspace.as_mut() {
                    w.paste_into_content(text);
                }
                self.dirty = true;
            }
            // The Changelog's search takes a paste while it's typing.
            MainView::Native(View::Changelog) => {
                if self.changelog.paste(text) {
                    self.dirty = true;
                }
            }
            MainView::Native(_) => {}
        }
    }

    /// Carry out what the Changelog page asked: an issue link opens the
    /// issue's detail (the board's task popover), a PR or URL the browser,
    /// an attachment the system opener (a program, the file manager).
    fn apply_changelog_step(&mut self, step: changelog::Step) {
        match step {
            changelog::Step::Stay => {}
            changelog::Step::OpenUrl(url) => self.open_url(url),
            changelog::Step::OpenFile(opening) => self.open_attachment(opening),
            changelog::Step::Say(why) => self.status = Some(why),
            changelog::Step::OpenIssue(id) => self.open_issue(id),
            changelog::Step::StorageWork => self.start_changelog_setup_work(),
        }
    }

    /// Open issue `id`'s detail over the main area (a Changelog link, the
    /// palette's issue result): from the board the shell already holds, or (a
    /// closed issue past its first page, say) read off the UI thread and
    /// opened when it lands ([`Self::poll_changelog_issue`]).
    fn open_issue(&mut self, id: String) {
        if let Some(task) = self.kanban.tasks.iter().find(|t| t.task.id == id).cloned() {
            self.show_issue_detail(task);
            return;
        }
        let Some(project) = self.client.project().map(str::to_string) else {
            return;
        };
        let (tx, rx) = std::sync::mpsc::channel();
        let spawned = std::thread::Builder::new()
            .name("shelbi-changelog-issue".into())
            .spawn(move || {
                let read = shelbi_state::issue_store_for(&project)
                    .and_then(|store| store.get(&id))
                    .map_err(|e| format!("couldn't open {id}: {e}"))
                    .and_then(|found| found.ok_or_else(|| format!("no issue {id}")));
                let _ = tx.send(read);
            });
        if spawned.is_ok() {
            self.status = Some("opening issue…".to_string());
            self.changelog_issue_rx = Some(rx);
            self.issue_read_from = Some(self.main_view_key());
        }
    }

    /// Fold what the Changelog's background work delivered: a changed
    /// changelog (an entry added from anywhere, so it shows without a
    /// restart; the reader keeps their place) and an issue link's read.
    /// Returns whether anything landed.
    fn poll_changelog(&mut self) -> bool {
        let read = self.latest_changelog();
        let landed = read.is_some();
        if let Some(data) = read {
            self.changelog.set_data(data);
            // A set-up screen that just showed asks the hub where to start.
            if self.changelog.storage_work_due() {
                self.start_changelog_setup_work();
            }
        }
        self.poll_changelog_issue() || landed
    }

    /// Open a landed issue read's detail (or say why it couldn't). Returns
    /// whether one landed.
    fn poll_changelog_issue(&mut self) -> bool {
        let read = match self.changelog_issue_rx.as_ref().map(|rx| rx.try_recv()) {
            Some(Ok(read)) => read,
            Some(Err(TryRecvError::Empty)) | None => return false,
            Some(Err(TryRecvError::Disconnected)) => Err("couldn't open the issue".to_string()),
        };
        self.changelog_issue_rx = None;
        let from = self.issue_read_from.take();
        match read {
            Ok(task) => {
                self.status = None;
                // Only while the view it was opened from still shows: a late
                // read never lands over a view the user moved on to.
                if from.as_deref() == Some(self.main_view_key().as_str()) {
                    self.show_issue_detail(task);
                }
            }
            Err(e) => self.status = Some(e),
        }
        true
    }

    /// What the main area shows, as a key to compare later.
    fn main_view_key(&self) -> String {
        match &self.main_view {
            MainView::Session => format!("session:{:?}", self.client.view()),
            MainView::Native(v) => format!("native:{v:?}"),
            MainView::Review(id) => format!("review:{id}"),
            MainView::Workspace(ws) => format!("workspace:{ws}"),
        }
    }

    /// The palette's search corpus: the board and the Changelog this shell
    /// already holds (never a fresh read).
    fn palette_corpus(&self) -> shelbi_app::overlay::palette_search::SearchCorpus {
        use shelbi_app::board::BoardRules;
        use shelbi_app::overlay::palette_search::{issue_docs, SearchCorpus};
        let k = &self.kanban;
        let rules = BoardRules {
            workflows: &k.input.workflows,
            default_workflow_name: &k.input.default_workflow_name,
        };
        // The docs are asked as each query is searched (the hub greps it).
        let docs = self
            .client
            .project()
            .map(|project| shelbi_app::overlay::palette_search::DocsSearch::over((self.docs_ports)(project).1));
        SearchCorpus::new(issue_docs(&k.tasks, &k.input.project_statuses, rules), self.changelog.entries()).with_docs(docs)
    }

    /// Hand the open palette's search what the shell holds now (a board or
    /// Changelog read landed).
    fn sync_palette_corpus(&mut self) {
        if matches!(self.overlay, Some(ActiveOverlay::Palette(_))) {
            let corpus = self.palette_corpus();
            if let Some(ActiveOverlay::Palette(p)) = &mut self.overlay {
                p.set_corpus(corpus);
            }
        }
    }

    /// Take the open palette's search hits that landed; whether to redraw.
    fn poll_palette_search(&mut self) -> bool {
        match &mut self.overlay {
            Some(ActiveOverlay::Palette(p)) => p.poll_search(),
            _ => false,
        }
    }

    /// The board's task-detail popover over the main area, as the review
    /// panel's More opens it.
    fn show_issue_detail(&mut self, task: shelbi_state::IssueFile) {
        self.overlay = Some(ActiveOverlay::task_description(
            task,
            self.keymaps.clone(),
            self.display_style,
        ));
    }

    fn handle_key(&mut self, k: KeyEvent) {
        if !terminal_view::is_actionable(&k) {
            return;
        }
        // A Keybindings capture takes every key ahead of the shell's own (the
        // palette chord, the focus moves, Ctrl+C), and its search plain
        // typing: none of them acts, and none reaches a session.
        if self.settings_open() && self.settings.takes_key_first(&k) {
            let action = self.settings.handle_key(k, &self.keymaps);
            self.apply_settings_action(action);
            return;
        }
        // Shelbi's own diff, with the keyboard, takes the chords it binds ahead
        // of the shell's (`Ctrl-p` is its file palette; Ctrl+Space stays
        // Shelbi's palette) and every key while it's taking text.
        if !self.settings_open() && self.focus_is_main() && self.panes.main_focused() && self.diff_claims(&k) {
            self.handle_main_key(k);
            self.dirty = true;
            return;
        }
        // The palette-open chord opens the command palette from anywhere — a
        // focused terminal view or the sidebar. This replaces the interim
        // Ctrl+Space focus-toggle from rt-tui-shell.
        if self.is_palette_open(&k) {
            self.open_palette();
            self.dirty = true;
            return;
        }
        // Vim-style focus moves (`Ctrl+H` / `J` / `K` / `L` by default) are
        // global: they fire from a focused terminal session the same as from
        // the sidebar, so they're intercepted here before focus routing and
        // the key is never forwarded to the session. Routing them through the
        // keymap means they only match the unambiguous `Char('h')` + CONTROL
        // form: on a terminal without keyboard-enhancement, Ctrl+H arrives as
        // `Backspace` and so can't be confused for this action
        // (`chord_from_event` maps it to `Key::Backspace`, which `ctrl-h`
        // never matches), leaving plain Backspace to reach the session. Enter
        // arrives as `Enter` (CR), never as Ctrl+J (LF), with or without it.
        // Ctrl+J and Ctrl+K are taken only between stacked panes; otherwise
        // they go on to the program (`focus_keys::step`'s `Pass`).
        if let Some(dir) = self.focus_move_action(&k) {
            if self.move_focus(dir) {
                self.dirty = true;
                return;
            }
        }
        // The shown session's provider chip, from the keyboard: global like
        // the focus moves, so it fires from a focused session too. Where no
        // session shows (the board, Settings) the key goes on as any other.
        if self.is_switch_provider(&k) && self.open_shown_session_switch() {
            self.dirty = true;
            return;
        }
        // Settings holds every other key while it shows: none reaches the
        // session (or the board) under it.
        if self.settings_open() {
            let action = self.settings.handle_key(k, &self.keymaps);
            self.apply_settings_action(action);
            return;
        }
        // The pane keys (Alt chords by default) work from anywhere, ahead of
        // the view's and the session's own keys (`Plans/split-panes.md` 3.2).
        if let Some(action) = crate::keymap::chord_from_event(k).and_then(|c| self.keymaps.pane.dispatch(c)) {
            self.run_pane_action(action);
            self.dirty = true;
            return;
        }
        // Any other key drops a Close Pane that was waiting for its second
        // press.
        self.panes.forget_close();
        if self.focus_is_main() && !self.panes.main_focused() {
            self.handle_pane_key(k);
        } else if self.focus_is_main() {
            self.handle_main_key(k);
        } else {
            self.handle_sidebar_key(k);
        }
    }

    /// A key for the focused pane when it isn't the main one.
    fn handle_pane_key(&mut self, k: KeyEvent) {
        if let panes::KeyStep::OpenMenu(id) = self.panes.key(k) {
            self.open_load_menu(id);
        }
        self.dirty = true;
    }

    /// Carry out a pane key: the same command the palette's pane rows run.
    fn run_pane_action(&mut self, action: shelbi_state::keymap::PaneAction) {
        self.run_pane_command(action.into());
    }

    /// Carry out a pane command (a pane key, or the palette's
    /// [`Effect::Pane`]): the shared arrange, else a split or a close of
    /// the pane host's own.
    fn run_pane_command(&mut self, command: shelbi_app::panes::PaneCommand) {
        use shelbi_app::panes::Arranged;
        if !matches!(command, shelbi_app::panes::PaneCommand::Close) {
            self.client.focus_main();
        }
        match self.panes.arrange(command) {
            Arranged::Split(how) => self.split_pane(how),
            Arranged::Close => match self.panes.close_focused(Instant::now()) {
                panes::CloseStep::Closed { focus } => {
                    self.status = None;
                    self.pane_focus_landed(&focus);
                }
                panes::CloseStep::Confirm(text) | panes::CloseStep::Refused(text) => self.status = Some(text),
            },
            Arranged::Focused { from, to } => self.pane_focus_moved(&from, &to),
            Arranged::InPlace => {}
        }
    }

    /// Split the focused pane, and open the load menu for the new one.
    fn split_pane(&mut self, how: shelbi_app::panes::SplitDir) {
        let from = self.panes.focused().clone();
        let dir = self.split_dir();
        match self.panes.split(how, dir) {
            Ok(id) => {
                self.client.focus_main();
                self.pane_focus_moved(&from, &id);
                self.open_load_menu(id);
            }
            Err(reason) => self.status = Some(reason),
        }
    }

    /// Where a split from the focused pane starts (plan 4.2): a session
    /// pane's live directory; from the main pane, the workspace's or the
    /// review's worktree, else the project's checkout.
    fn split_dir(&self) -> PathBuf {
        if let Some(dir) = self.panes.focused_dir() {
            return dir;
        }
        let worktree = match self.main_view {
            MainView::Review(_) => self.review.as_ref().map(|r| r.worktree()),
            MainView::Workspace(_) => self.workspace.as_ref().map(|w| w.worktree()),
            _ => None,
        };
        panes::main_dir(worktree, self.panes.facts())
    }

    /// Open the palette on pane `id`'s load menu, now or once its facts land.
    fn open_load_menu(&mut self, id: shelbi_app::panes::PaneId) {
        if let Some(menu) = self.panes.menu(&id) {
            self.show_load_menu(id, menu);
        }
    }

    fn show_load_menu(&mut self, id: shelbi_app::panes::PaneId, menu: shelbi_app::overlay::palette_menu::Menu) {
        self.overlay = Some(ActiveOverlay::Palette(crate::overlay::palette::Palette::for_menu(menu)));
        self.panes.menu_opened(id);
        self.dirty = true;
    }

    /// Focus moved between panes `from` and `to`: the session panes hear it
    /// (focus events, and `to` takes its session's size), as does the main
    /// pane's session.
    fn pane_focus_moved(&mut self, from: &shelbi_app::panes::PaneId, to: &shelbi_app::panes::PaneId) {
        if from == to {
            return;
        }
        let main = self.panes.main_id();
        if *from == main {
            self.main_focus_event(false);
        }
        if *to == main {
            self.main_focus_event(true);
        }
        self.panes.focus_moved(from, to);
    }

    /// Focus landed on `to` after its pane closed.
    fn pane_focus_landed(&mut self, to: &shelbi_app::panes::PaneId) {
        if *to == self.panes.main_id() {
            self.main_focus_event(true);
        } else {
            self.panes.focus_moved(to, to);
        }
    }

    /// The main pane's session gained or lost the keyboard.
    fn main_focus_event(&mut self, focused: bool) {
        if !matches!(self.main_view, MainView::Session) {
            return;
        }
        if focused {
            self.sessions.claim_size();
        }
        if let Some(p) = self.sessions.live_pane_mut() {
            if let Some(bytes) = p.encode_focus(focused) {
                self.sessions.send_input(&bytes);
            }
        }
    }

    /// Advance the split panes: their output, connects and exits, and the
    /// load menu once its facts land.
    fn poll_panes(&mut self, ring: &mut bool) -> bool {
        let now = Instant::now();
        self.sync_page();
        let mut dirty = self.panes.pump(ring, now);
        let polled = self.panes.poll(now);
        dirty |= polled.dirty;
        if let Some(focus) = polled.closed {
            self.pane_focus_landed(&focus);
        }
        if let Some(notice) = polled.notice {
            self.toast.show(shelbi_app::toast::Toast::info(notice), now);
        }
        if let Some(note) = polled.moved {
            self.toast.show(shelbi_app::toast::Toast::info(note), now);
        }
        if let Some((id, menu)) = polled.menu {
            if self.overlay.is_none() {
                self.show_load_menu(id, menu);
            }
        }
        dirty
    }

    /// Whether the diff view on show takes `k` ahead of the shell's own keys.
    fn diff_claims(&self, k: &KeyEvent) -> bool {
        match self.main_view {
            MainView::Review(_) => self.review.as_ref().is_some_and(|r| r.diff_claims(k)),
            MainView::Workspace(_) => self.workspace.as_ref().is_some_and(|w| w.diff_claims(k)),
            _ => false,
        }
    }

    /// What Shelbi's own diff reads from the settings.
    fn diff_setup(&self) -> diff_view::DiffSetup {
        diff_view::DiffSetup { keymaps: self.keymaps.clone(), style: self.display_style }
    }

    /// Resolve `k` to a focus move (`FocusSidebar`, `FocusMain`,
    /// `FocusBelow` or `FocusAbove`'s direction) via the global keymap, or
    /// `None` for any other key. The keymap lookup is what keeps Ctrl+H
    /// distinct from Backspace (see [`ShellState::handle_key`]).
    fn focus_move_action(&self, k: &KeyEvent) -> Option<shelbi_app::panes::Direction> {
        let chord = crate::keymap::chord_from_event(*k)?;
        self.keymaps.global.dispatch(chord).and_then(shelbi_app::panes::focus_keys::direction)
    }

    /// Whether `k` is the global `switch_provider` chord.
    fn is_switch_provider(&self, k: &KeyEvent) -> bool {
        crate::keymap::chord_from_event(*k)
            .is_some_and(|chord| self.keymaps.global.dispatch(chord) == Some(GlobalAction::SwitchProvider))
    }

    /// Carry out a focus key (`focus_keys::step`): Ctrl+H to the pane on the
    /// left, else the left column (the nav sidebar, or the review's or
    /// workspace's panel standing in it); Ctrl+L to the pane on the right, or
    /// from the left column the pane that last had focus; Ctrl+J and Ctrl+K
    /// between stacked panes. Moving into the main pane while a review or
    /// workspace is open lands on its content view. False when the key isn't
    /// Shelbi's here, so it goes on to what has focus.
    fn move_focus(&mut self, dir: shelbi_app::panes::Direction) -> bool {
        use shelbi_app::panes::focus_keys::{self, FocusStep};
        use shelbi_app::panes::Direction;
        // Over Settings the moves step between its sidebar and its page.
        if self.settings_open() {
            match dir {
                Direction::Left => self.settings.set_region(settings::Region::Sidebar),
                Direction::Right => self.settings.set_region(settings::Region::Page),
                Direction::Up | Direction::Down => return false,
            }
            return true;
        }
        match focus_keys::step(self.panes.layout(), self.focus_in_column(), dir) {
            FocusStep::Pass => return false,
            FocusStep::Stay => {}
            FocusStep::Column => self.focus_column(),
            FocusStep::Pane(id) => self.focus_pane_by_key(&id, dir),
        }
        true
    }

    /// Whether the keyboard is in the left column: the nav sidebar, or while
    /// a review or workspace is open its panel (with the main pane focused in
    /// the layout, since a split pane's keys go to that pane).
    fn focus_in_column(&self) -> bool {
        if !self.focus_is_main() {
            return true;
        }
        let main = self.panes.main_focused();
        match self.main_view {
            MainView::Review(_) => main && self.review.as_ref().is_some_and(|r| !r.content_focused()),
            MainView::Workspace(_) => main && self.workspace.as_ref().is_some_and(|w| !w.content_focused()),
            _ => false,
        }
    }

    /// Ctrl+H with no pane to the left: the left column. A review's or
    /// workspace's panel is part of the main pane's interface, so the layout's
    /// focus moves to the main pane first. The nav sidebar leaves the
    /// layout's focus alone, so Ctrl+L comes back to the same pane.
    fn focus_column(&mut self) {
        if matches!(self.main_view, MainView::Review(_) | MainView::Workspace(_)) {
            if let Some((from, to)) = self.panes.focus_main() {
                self.pane_focus_moved(&from, &to);
            }
            // The interface owns the main area while open: keep that
            // invariant, then move within it.
            self.client.focus_main();
            match self.main_view {
                MainView::Review(_) => {
                    if let Some(r) = self.review.as_mut() {
                        r.focus_panel();
                    }
                }
                _ => {
                    if let Some(w) = self.workspace.as_mut() {
                        w.focus_panel();
                    }
                }
            }
            return;
        }
        self.client.focus_sidebar();
    }

    /// A focus key's move to pane `id` (a neighbor, or from the left column
    /// the pane last focused). The main pane of an open review or workspace
    /// hands the keys to its content view; when that can't take them yet (no
    /// live content), a move right carries on to the pane beside it, so
    /// Ctrl+L from the panel never sticks short of the split panes.
    fn focus_pane_by_key(&mut self, id: &shelbi_app::panes::PaneId, dir: shelbi_app::panes::Direction) {
        if let Some((from, to)) = self.panes.focus_pane(id) {
            self.pane_focus_moved(&from, &to);
        }
        self.client.focus_main();
        if *id != self.panes.main_id() {
            return;
        }
        let content = match self.main_view {
            MainView::Review(_) => self.review.as_mut().map(|r| {
                r.focus_content();
                r.content_focused()
            }),
            MainView::Workspace(_) => self.workspace.as_mut().map(|w| {
                w.focus_content();
                w.content_focused()
            }),
            _ => None,
        };
        if content == Some(false) && dir == shelbi_app::panes::Direction::Right {
            if let Some(next) = self.panes.layout().neighbour(dir) {
                if let Some((from, to)) = self.panes.focus_pane(&next) {
                    self.pane_focus_moved(&from, &to);
                }
            }
        }
    }

    /// Whether `k` opens the palette: the configured `OpenPalette` chord, or
    /// Ctrl+Space (the plan's permanent reserved key; also delivered as Ctrl+@
    /// by many terminals).
    fn is_palette_open(&self, k: &KeyEvent) -> bool {
        if terminal_view::is_focus_key(k) {
            return true;
        }
        match self.palette_chord {
            Some(chord) => crate::keymap::chord_from_event(*k) == Some(chord),
            None => false,
        }
    }

    /// Open the command palette over the current registry entries.
    fn open_palette(&mut self) {
        let entries = self.palette_entries_from_model();
        // The Projects column lists every registered project, the current one
        // leading, each with its status dot; Enter on a row switches to it.
        let projects = self
            .client
            .project()
            .map(|p| self.palette_inputs.projects_column(p))
            .unwrap_or_default();
        // Typing searches the board and the Changelog the shell holds too,
        // off the UI thread.
        let search = shelbi_app::overlay::palette_search::PaletteSearch::background(self.palette_corpus(), None);
        self.overlay = Some(ActiveOverlay::palette(entries, projects, search));
    }

    /// The bare "Switch Project": the palette with its Projects column focused,
    /// the TUI's project switcher.
    fn open_project_switcher(&mut self) {
        self.open_palette();
        if let Some(ActiveOverlay::Palette(p)) = &mut self.overlay {
            p.focus_projects();
        }
    }

    // --- Launch screen (launch-screen) --------------------------------------

    /// "Connect to Remote Session…": the Connect dialog
    /// ([`crate::launch::ConnectDialog`]) over the window, as the launch
    /// screen's Connect to remote opens it.
    fn open_connect_remote(&mut self) {
        // Listed only with a connector (`CommandModel::remote_connect`).
        let Some(remote) = self.remote.clone() else {
            self.overlay = None;
            return;
        };
        let recents = shelbi_app::launch::RecentRemotes::live();
        self.overlay = Some(ActiveOverlay::connect_remote(remote, recents, self.caps.emoji));
    }

    /// "Show Launch Screen": the launch screen over the whole window. Opening
    /// a project there switches to it; Add project and Connect to remote open
    /// their dialogs in its place; Esc goes back.
    fn show_launch_screen(&mut self) {
        let recents = shelbi_app::launch::RecentRemotes::live();
        match shelbi_app::launch::LaunchModel::load(&recents) {
            Ok(model) => {
                let screen = crate::launch::LaunchScreen::new(
                    model,
                    self.launch_daemon.clone(),
                    self.remote.clone(),
                    recents,
                    self.caps.emoji,
                );
                self.overlay = Some(ActiveOverlay::Launch(Box::new(screen)));
            }
            Err(e) => self.status = Some(format!("The launch screen couldn't read the projects: {e}")),
        }
    }

    /// What the launch screen asked for.
    fn apply_launch_step(&mut self, step: crate::launch::LaunchStep) {
        use crate::launch::LaunchStep;
        match step {
            LaunchStep::Stay => {}
            LaunchStep::Quit => {
                self.overlay = None;
                self.client.focus_main();
            }
            LaunchStep::Open(project) => {
                self.overlay = None;
                self.client.focus_main();
                if self.client.project() != Some(project.as_str()) {
                    self.switch_project(&project);
                }
            }
            LaunchStep::AddProject => {
                let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
                self.overlay = Some(ActiveOverlay::add_project(&cwd));
            }
            LaunchStep::ConnectDialog => self.open_connect_remote(),
            LaunchStep::OfferSetup(host, error) => {
                self.open_connect_remote();
                if let Some(ActiveOverlay::ConnectRemote(dialog)) = self.overlay.take() {
                    self.overlay = Some(ActiveOverlay::ConnectRemote(Box::new(dialog.for_failure(&host, &error))));
                }
            }
            LaunchStep::Connected(session) => self.remote_connected(&session),
        }
    }

    /// A remote session connected (from the dialog or a recent row): leave
    /// the launch screen or the dialog and open it. The run loop hands the
    /// terminal to that machine's Shelbi until the user quits it
    /// ([`Self::pending_remote`], `remote_session`), then comes back here.
    fn remote_connected(&mut self, session: &shelbi_app::launch::RemoteSession) {
        self.overlay = None;
        self.client.focus_main();
        #[cfg(test)]
        {
            self.opened_remotes.push(session.clone());
        }
        self.pending_remote = Some(session.clone());
    }

    /// Fold in the launch screen's or the Connect dialog's finished call.
    /// Returns `true` when one came back (so the caller redraws).
    fn poll_launch(&mut self) -> bool {
        match self.overlay.as_mut() {
            Some(ActiveOverlay::Launch(screen)) => match screen.poll() {
                Some(step) => {
                    self.apply_launch_step(step);
                    true
                }
                None => false,
            },
            Some(ActiveOverlay::ConnectRemote(dialog)) => match dialog.poll() {
                Some(step) => {
                    let event = overlays::connect_event(step);
                    self.apply_overlay_event(event);
                    true
                }
                None => false,
            },
            _ => false,
        }
    }

    // --- Acknowledgements (tui-acknowledgements) ---------------------------

    fn acknowledgements_open(&self) -> bool {
        self.acknowledgements.is_some()
    }

    /// Show Acknowledgements over everything, on the first entry. What's
    /// under it keeps running; `ret` says where Done goes back to.
    fn open_acknowledgements(&mut self, ret: AckReturn) {
        if !self.acknowledgements_open() {
            let view = acknowledgements::Acknowledgements::new(crate::licenses::browser());
            self.acknowledgements = Some((view, ret));
        }
        self.dirty = true;
    }

    /// Done / Esc: the view under it shows again, and About over it when
    /// About opened it (focused on its Acknowledgements link).
    fn leave_acknowledgements(&mut self) {
        let Some((_, ret)) = self.acknowledgements.take() else {
            return;
        };
        if ret.about {
            let link = crate::overlay::about::Target::Link(shelbi_app::about::AboutLink::Acknowledgements);
            self.overlay = Some(ActiveOverlay::About(
                crate::overlay::about::About::focused(self.caps.truecolor, link)
                    .with_icon(crate::overlay::about::configured_icon()),
            ));
        }
        self.dirty = true;
    }

    /// Carry out what an Acknowledgements key or click asked for.
    fn apply_acknowledgements_step(&mut self, step: acknowledgements::Step) {
        match step {
            acknowledgements::Step::Stay => {}
            acknowledgements::Step::Leave => self.leave_acknowledgements(),
            acknowledgements::Step::Open(url) => self.open_url(url.to_string()),
        }
        self.dirty = true;
    }

    // --- Settings (tui-settings-shell) -------------------------------------

    /// Whether Settings shows over the view.
    fn settings_open(&self) -> bool {
        self.settings_return.is_some()
    }

    /// Open Settings over the current view, on the page last shown: it takes
    /// the sidebar's column and the main area, and the keys. Nothing under it
    /// stops: the sessions stay attached and keep streaming, a review or
    /// workspace interface stays built, and Back returns to all of it.
    fn open_settings(&mut self) {
        self.open_settings_at(None);
    }

    /// Open Settings on `page` (else the page last shown). Already open, it
    /// moves to `page` the way the sidebar does (through the unsaved-edits
    /// prompt).
    fn open_settings_at(&mut self, page: Option<SettingsPage>) {
        if self.settings_open() {
            if let Some(page) = page {
                let action = self.settings.request(settings::Leave::Page(page));
                self.apply_settings_action(action);
            }
            return;
        }
        self.settings_return = Some(SettingsReturn {
            focus: self.client.focus(),
            selection: self.client.sidebar_selection(),
        });
        self.settings.open(page);
        self.settings.project_shown(self.client.project());
        // Read again on every visit: config.yaml may have changed outside.
        self.load_settings(true);
        self.dirty = true;
    }

    /// Change Theme…: Settings ▸ Appearance with the theme list open over
    /// it.
    fn change_theme(&mut self) {
        self.open_settings_at(Some(SettingsPage::Appearance));
        self.settings.open_theme_list();
        self.dirty = true;
    }

    /// Leave Settings (Back, Esc): the view under it shows again, with the
    /// focus and sidebar selection it was opened over.
    fn leave_settings(&mut self) {
        let Some(ret) = self.settings_return.take() else {
            return;
        };
        self.settings.close();
        match ret.focus {
            Focus::Main => self.client.focus_main(),
            Focus::Sidebar => self.client.focus_sidebar(),
        }
        let count = self
            .sidebar_view()
            .map(|v| v.selectable_count())
            .unwrap_or(0);
        self.client.select(ret.selection, count);
        self.dirty = true;
    }

    /// Load the shown Settings page's data off the UI thread (unless it is
    /// loaded for this project already and `force` is off). The result comes
    /// back through `settings_rx` under the load's ticket.
    fn load_settings(&mut self, force: bool) {
        let project = self.client.project().map(str::to_string);
        if force {
            // The workflow editor reads its files again too (back from the
            // user's editor): for its own project only.
            self.settings.reload_editor(project.as_deref());
            self.start_editor_work();
            self.start_agent_work();
        }
        let load = self.settings.begin_page_load(project.as_deref(), force);
        // The Documentation, Changelog and Phones pages read through their
        // own work.
        self.start_docs_work();
        self.start_changelog_work();
        self.start_phones_work();
        let Some(load) = load else {
            return;
        };
        let tx = self.settings_tx.clone();
        let spawned = match load.clone() {
            settings::Load::General(sent) => {
                let reader = self.settings_reader.clone();
                let tools = self.tools_reader.clone();
                std::thread::Builder::new()
                    .name("shelbi-shell-settings".into())
                    .spawn(move || {
                        let summary = reader(project.as_deref());
                        let _ = tx.send(SettingsMsg::Loaded(sent, Box::new(summary)));
                        // The pickers' tools after the page (the first scan
                        // captures the login PATH); a reload scans again.
                        let _ = tx.send(SettingsMsg::ToolsDetected(tools(force)));
                    })
            }
            settings::Load::Keys(sent) => {
                let store = self.keys_store.clone();
                std::thread::Builder::new()
                    .name("shelbi-shell-keys".into())
                    .spawn(move || {
                        let _ = tx.send(SettingsMsg::KeysLoaded(sent, store.read(project.as_deref())));
                    })
            }
            settings::Load::Workflows(sent, project) => {
                let reader = self.workflows_reader.clone();
                std::thread::Builder::new()
                    .name("shelbi-shell-settings".into())
                    .spawn(move || {
                        let config = reader(&project);
                        let _ = tx.send(SettingsMsg::WorkflowsLoaded(sent, Box::new(config)));
                    })
            }
            settings::Load::Agents { id, ticket: sent, project } => {
                let reader = self.agents_reader.clone();
                std::thread::Builder::new()
                    .name("shelbi-shell-settings-agents".into())
                    .spawn(move || {
                        let config = reader(&project);
                        let _ = tx.send(SettingsMsg::AgentsLoaded(id, sent, Box::new(config)));
                    })
            }
            settings::Load::Workspaces(sent, project) => {
                let reader = self.pool_reader.clone();
                std::thread::Builder::new()
                    .name("shelbi-shell-settings-pool".into())
                    .spawn(move || {
                        let _ = tx.send(SettingsMsg::PoolLoaded(sent, reader(&project)));
                    })
            }
            settings::Load::Orchestrator(sent, project) => {
                // The setting lives in the project YAML, which the workflow
                // config carries (its `default_workflow:` is there too).
                let reader = self.workflows_reader.clone();
                std::thread::Builder::new()
                    .name("shelbi-shell-settings-orch".into())
                    .spawn(move || {
                        let config = reader(&project);
                        let _ = tx.send(SettingsMsg::OrchestratorLoaded(sent, Box::new(config)));
                    })
            }
            settings::Load::Navigation(sent, project) => {
                // `nav:` lives in the project YAML, which the workflow
                // config carries.
                let reader = self.workflows_reader.clone();
                std::thread::Builder::new()
                    .name("shelbi-shell-settings-nav".into())
                    .spawn(move || {
                        let config = reader(&project);
                        let _ = tx.send(SettingsMsg::NavigationLoaded(sent, Box::new(config)));
                    })
            }
            settings::Load::Properties(sent, project) => {
                self.check_code_host();
                // The project YAML, as the workflow config carries it; then
                // this machine's editors for the Editor's choices.
                let reader = self.workflows_reader.clone();
                let tools = self.tools_reader.clone();
                std::thread::Builder::new()
                    .name("shelbi-shell-settings-props".into())
                    .spawn(move || {
                        let config = reader(&project);
                        let _ = tx.send(SettingsMsg::PropertiesLoaded(sent, Box::new(config)));
                        let _ = tx.send(SettingsMsg::ToolsDetected(tools(force)));
                    })
            }
            settings::Load::Issues(sent, project) => {
                // The project's `issue_tracker:`, as the workflow config
                // carries it.
                let reader = self.workflows_reader.clone();
                std::thread::Builder::new()
                    .name("shelbi-shell-settings-issues".into())
                    .spawn(move || {
                        let config = reader(&project);
                        let _ = tx.send(SettingsMsg::IssuesLoaded(sent, Box::new(config)));
                    })
            }
        };
        if let Err(e) = spawned {
            let why = format!("couldn't start the read: {e}");
            match load {
                settings::Load::General(ticket) => {
                    self.settings.loaded(&ticket, Err(why));
                }
                settings::Load::Keys(ticket) => {
                    let action = self.settings.keys_loaded(&ticket, Err(why));
                    self.apply_settings_action(action);
                }
                settings::Load::Workflows(ticket, _) => {
                    self.settings.workflows_loaded(&ticket, Err(why));
                }
                settings::Load::Agents { id, ticket, .. } => {
                    self.settings.agents_loaded(id, &ticket, Err(why));
                }
                settings::Load::Workspaces(ticket, _) => {
                    self.settings.pool_loaded(&ticket, Err(why));
                }
                settings::Load::Orchestrator(ticket, _) => {
                    self.settings.orchestrator_loaded(&ticket, Err(why));
                }
                settings::Load::Navigation(ticket, _) => {
                    self.settings.navigation_loaded(&ticket, Err(why));
                }
                settings::Load::Properties(ticket, _) => {
                    let action = self.settings.properties_loaded(&ticket, Err(why));
                    self.apply_settings_action(action);
                }
                settings::Load::Issues(ticket, _) => {
                    let action = self.settings.issues_loaded(&ticket, Err(why));
                    self.apply_settings_action(action);
                }
            }
        }
    }

    /// Save the Orchestrator page's choice off the UI thread, through this
    /// machine's daemon (the hash-checked project-YAML write the Workflows
    /// page's `default_workflow:` takes).
    fn save_orchestrator(&mut self, save: settings::OrchestratorSave) {
        let tx = self.settings_tx.clone();
        let settings::OrchestratorSave { ticket, project, config } = save;
        let sent = ticket.clone();
        let spawned = std::thread::Builder::new()
            .name("shelbi-shell-settings-orch-save".into())
            .spawn(move || {
                let store = shelbi_app::settings::store::Local { project };
                let saved = shelbi_app::settings::orchestrator::save(&store, &config);
                let _ = tx.send(SettingsMsg::OrchestratorSaved(sent, Box::new(saved)));
            });
        if let Err(e) = spawned {
            self.settings.orchestrator_saved(&ticket, Err(format!("Couldn't start the save: {e}")));
        }
    }

    /// Save the Navigation page's toggle off the UI thread, through this
    /// machine's daemon (the same hash-checked project-YAML write).
    fn save_navigation(&mut self, save: settings::NavigationSave) {
        let tx = self.settings_tx.clone();
        let settings::NavigationSave { ticket, project, config } = save;
        let sent = ticket.clone();
        let spawned = std::thread::Builder::new()
            .name("shelbi-shell-settings-nav-save".into())
            .spawn(move || {
                let store = shelbi_app::settings::store::Local { project };
                let saved = shelbi_app::settings::navigation::save(&store, &config);
                let _ = tx.send(SettingsMsg::NavigationSaved(sent, Box::new(saved)));
            });
        if let Err(e) = spawned {
            self.settings.navigation_saved(&ticket, Err(format!("Couldn't start the save: {e}")));
        }
    }

    /// The Navigation page saved `views` for the shown project: the sidebar
    /// lists them now, not at its next refresh (which reads the same file).
    fn apply_nav(&mut self, views: &[shelbi_core::NavView]) {
        if let Some(model) = self.sidebar_model.as_mut() {
            model.nav = shelbi_app::view::nav_items(views);
        }
        if self.overlay.is_some() {
            let entries = self.palette_entries_from_model();
            if let Some(ov) = &mut self.overlay {
                ov.refresh_palette(entries);
            }
        }
        self.request_refresh();
        self.dirty = true;
    }

    /// Look at the Properties page's code host off the UI thread. One that
    /// doesn't start leaves the page without a warning.
    fn check_code_host(&mut self) {
        let Some((ticket, project)) = self.settings.begin_code_host_check() else { return };
        let (tx, reader) = (self.settings_tx.clone(), self.code_host_reader.clone());
        let _ = std::thread::Builder::new()
            .name("shelbi-shell-settings-code-host".into())
            .spawn(move || {
                let _ = tx.send(SettingsMsg::CodeHostChecked(ticket, reader(&project)));
            });
    }

    /// Save the Properties page's changes off the UI thread, through this
    /// machine's daemon (the same hash-checked project-YAML write).
    fn save_properties(&mut self, save: settings::PropertiesSave) {
        let tx = self.settings_tx.clone();
        let settings::PropertiesSave { ticket, project, config } = save;
        let sent = ticket.clone();
        let spawned = std::thread::Builder::new()
            .name("shelbi-shell-settings-props-save".into())
            .spawn(move || {
                let store = shelbi_app::settings::store::Local { project };
                let saved = shelbi_app::settings::properties::save(&store, &config);
                let _ = tx.send(SettingsMsg::PropertiesSaved(sent, Box::new(saved)));
            });
        if let Err(e) = spawned {
            let action = self.settings.properties_saved(&ticket, Err(format!("Couldn't start the save: {e}")));
            self.apply_settings_action(action);
        }
    }

    /// Restart the project's orchestrator off the UI thread (the handoff can
    /// take a while); the page says so until it lands.
    fn restart_orchestrator(&mut self, ticket: Ticket, project: String) {
        let tx = self.settings_tx.clone();
        let restarter = self.orchestrator_restarter.clone();
        let sent = ticket.clone();
        let spawned = std::thread::Builder::new()
            .name("shelbi-shell-settings-orch-restart".into())
            .spawn(move || {
                let _ = tx.send(SettingsMsg::OrchestratorRestarted(sent, restarter(&project)));
            });
        if let Err(e) = spawned {
            self.settings.orchestrator_restarted(&ticket, Err(format!("couldn't start the restart: {e}")));
        }
    }

    /// Run one Agents page save off the UI thread; it comes back through
    /// `settings_rx` under its page's id, and the page's next queued save
    /// starts then.
    fn commit_agents(&mut self, job: settings::CommitJob) {
        let tx = self.settings_tx.clone();
        let settings::CommitJob { id, project, config, edit } = job;
        let spawned = std::thread::Builder::new()
            .name("shelbi-shell-settings-commit".into())
            .spawn(move || {
                let done = shelbi_app::settings::agents::commit(
                    &shelbi_app::settings::store::Local { project: project.clone() },
                    &config,
                    edit,
                );
                let _ = tx.send(SettingsMsg::AgentsCommitted(id, Box::new(done)));
            });
        if let Err(e) = spawned {
            self.status = Some(format!("couldn't start the save: {e}"));
        }
    }

    /// Run a Workspaces request (create, save, remove) off the UI thread
    /// through the shared service; the result comes back under `ticket`.
    fn run_pool(&mut self, ticket: Ticket, job: Box<shelbi_app::settings::workspace_form::Job>) {
        let service = self.pool_service.clone();
        let tx = self.settings_tx.clone();
        let sent = ticket.clone();
        let spawned = std::thread::Builder::new()
            .name("shelbi-shell-settings-pool-run".into())
            .spawn(move || {
                let result = service.run(&job);
                let _ = tx.send(SettingsMsg::PoolDone(sent, Box::new(result)));
            });
        if let Err(e) = spawned {
            let landed = self.settings.pool_finished(
                &ticket,
                Err(PoolError::Provisioning(format!("couldn't start the request: {e}"))),
            );
            self.pool_landed(landed);
        }
    }

    /// Run a machine form's save off the UI thread through the shared
    /// service; the result comes back under `ticket`.
    fn run_machine(&mut self, ticket: Ticket, job: Box<shelbi_app::settings::machine_form::Job>) {
        let service = self.machine_service.clone();
        let tx = self.settings_tx.clone();
        let (sent, sent_job) = (ticket.clone(), job.clone());
        let spawned = std::thread::Builder::new()
            .name("shelbi-shell-settings-machine-save".into())
            .spawn(move || {
                let result = service.run(&sent_job.project, &sent_job.request);
                let _ = tx.send(SettingsMsg::MachineDone(sent, sent_job, Box::new(result)));
            });
        if let Err(e) = spawned {
            let landed = self.settings.machine_finished(
                &ticket,
                &job,
                Err(PoolError::Provisioning(format!("couldn't start the save: {e}"))),
            );
            self.pool_landed(landed);
        }
    }

    /// Run a machine form's readiness request (a check, or an install then a
    /// check) off the UI thread through the shared service, which records
    /// what it verified of a machine the project has; the outcome comes back
    /// for the form that asked. A check stops when its flag trips (the form
    /// closed, or moved off it); an install only for Cancel.
    fn run_check(&mut self, job: settings::workspaces::CheckJob) {
        let service = self.readiness_service.clone();
        let tx = self.settings_tx.clone();
        let settings::workspaces::CheckJob { form, request, cancel } = job;
        let sent = request.clone();
        let spawned = std::thread::Builder::new()
            .name("shelbi-shell-settings-machine-check".into())
            .spawn(move || {
                let outcome = service.run(&sent, cancel);
                let _ = tx.send(SettingsMsg::CheckDone(form, Box::new(sent), Box::new(outcome)));
            });
        if let Err(e) = spawned {
            let outcome = shelbi_app::settings::machine_check::CheckOutcome::Checked(
                shelbi_app::settings::machine_check::Report::unreached(
                    shelbi_app::settings::machine_check::Reach::Unreachable,
                    "Didn’t start",
                    format!("Couldn’t start the check: {e}."),
                ),
            );
            let action = self.settings.check_finished(form, &request, outcome);
            self.apply_settings_action(action);
        }
    }

    /// A Workspaces request committed a change (or not): refresh what shows
    /// the project's pool when it's the shown project (the page, the
    /// sidebar's tree and the machines view, which the refresher rereads from
    /// the config; dispatch and routing read it on every use). A change to
    /// another project reads again when that project is next shown.
    fn pool_landed(&mut self, landed: settings::workspaces::Landed) {
        // The check that verified the saved machine: its binary is recorded
        // for dispatch and the machines views (hub state, off the UI thread).
        if let Some(record) = landed.record {
            let write = self.readiness_service.record.clone();
            let _ = std::thread::Builder::new()
                .name("shelbi-shell-settings-machine-record".into())
                .spawn(move || write(&record));
        }
        let Some(project) = landed.committed else {
            return;
        };
        if self.client.project() == Some(project.as_str()) {
            self.request_refresh();
            // The Workspaces page reads again now when it's shown, else when
            // it next is.
            self.settings.pool_stale();
            if self.settings_open() {
                self.load_settings(false);
            }
        }
    }

    /// Start Settings ▸ Workflows' next save off the UI thread, if one is
    /// waiting. Saves run one at a time: the next starts when this one
    /// lands ([`Self::poll_settings`]).
    fn start_workflows_commit(&mut self) {
        let Some((ticket, project, config, edit)) = self.settings.begin_commit() else {
            return;
        };
        let tx = self.settings_tx.clone();
        let sent = ticket.clone();
        let work = edit.clone();
        let spawned = std::thread::Builder::new()
            .name("shelbi-shell-settings-save".into())
            .spawn(move || {
                let done = shelbi_app::settings::workflows::commit(
                    &shelbi_app::settings::store::Local { project: project.clone() },
                    &config,
                    work,
                );
                let _ = tx.send(SettingsMsg::WorkflowsCommitted(sent, Box::new(done)));
            });
        if let Err(e) = spawned {
            let done = Committed {
                edit,
                config: None,
                error: Some(format!("Couldn't start the save: {e}")),
                dropped_comments: Vec::new(),
            };
            self.workflows_committed(&ticket, done);
        }
    }

    /// A Workflows save landed: take it, refresh the board when it saved
    /// (its columns are the catalog), and start the next queued save.
    fn workflows_committed(&mut self, ticket: &Ticket, done: Committed) {
        if self.settings.committed(ticket, done) {
            self.request_refresh();
        }
        self.start_workflows_commit();
    }

    /// Open `file` in the user's editor for Settings ▸ Workflows. The run
    /// loop hands the terminal to the editor on its next turn and the page
    /// reads its files again when the editor exits. `statuses.yaml` is
    /// written from the shipped catalog first when the project has none.
    fn edit_settings_file(&mut self, file: settings::EditFile) {
        let ready = match &file.statuses_of {
            Some(project) => shelbi_app::settings::workflows::prepare_statuses_yaml(project, &file.path),
            None => {
                let stem = file.path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
                shelbi_app::settings::workflows::prepare_workflow_yaml(&stem, &file.path)
            }
        };
        match ready {
            Ok(()) => self.pending_editor = Some(file.path),
            Err(e) => self.settings.workflows_error(file.target, e),
        }
    }

    /// Open workflow `name`'s editor in Settings (`tui-workflow-editor-form`),
    /// on status `status`'s row when given (an agent's assignment).
    fn edit_workflow(&mut self, name: &str, status: Option<String>) {
        let project = self.client.project().map(str::to_string);
        let action = self.settings.open_editor(project.as_deref(), name, status);
        self.apply_settings_action(action);
    }

    /// Start the workflow editor's waiting work (its read, save, duplicate
    /// or delete) off the UI thread. The result comes back through
    /// `settings_rx` under the work's ticket, so a result for an editor (or
    /// a project) no longer shown is dropped.
    fn start_editor_work(&mut self) {
        let Some((ticket, work)) = self.settings.take_editor_work() else {
            return;
        };
        let tx = self.settings_tx.clone();
        let reader = self.workflows_reader.clone();
        let sent = ticket.clone();
        let spawned = std::thread::Builder::new()
            .name("shelbi-shell-workflow-editor".into())
            .spawn(move || {
                let done = settings::run_work(work, &*reader);
                let _ = tx.send(SettingsMsg::Editor(sent, Box::new(done)));
            });
        if let Err(e) = spawned {
            // The thread took the work with it: report it as a failed read.
            let done = settings::EditorDone::Loaded(
                Err(format!("couldn't start the work: {e}")),
                shelbi_app::settings::workflow_editor::ProjectGit::default(),
                None,
            );
            self.editor_landed(&ticket, done);
        }
    }

    /// Start the Issues page's waiting work (Linear reads, a
    /// connection) off the UI thread, one thread each. Each result comes
    /// back under its project, so one for a project no longer shown is
    /// dropped.
    fn start_tracker_work(&mut self) {
        let Some((project, work)) = self.settings.take_tracker_work() else {
            return;
        };
        let service = (self.tracker_service)(&project);
        for item in work {
            let (tx, service, project) = (self.settings_tx.clone(), service.clone(), project.clone());
            let _ = std::thread::Builder::new().name("shelbi-shell-tracker".into()).spawn(move || {
                let done = item.run(&service);
                let _ = tx.send(SettingsMsg::Tracker(project, Box::new(done)));
            });
        }
    }

    /// Start the Documentation page's waiting work (its reads, a save, Sync now, Set
    /// up) off the UI thread, in order on one thread. Each result comes back
    /// under the page's project and generation, so one for a project no
    /// longer shown is dropped.
    fn start_docs_work(&mut self) {
        let Some((project, generation, work)) = self.settings.take_docs_work() else {
            return;
        };
        let (store, ask) = (self.docs_ports)(&project);
        let tx = self.settings_tx.clone();
        let spawned = std::thread::Builder::new().name("shelbi-shell-docs".into()).spawn(move || {
            for item in work {
                let done = item.run(store.as_ref(), &ask);
                let _ = tx.send(SettingsMsg::Docs(project.clone(), generation, Box::new(done)));
            }
        });
        if let Err(e) = spawned {
            self.status = Some(format!("Couldn't start the docs' work: {e}"));
        }
    }

    /// While Settings ▸ Documentation shows a setup of the docs: ask the hub
    /// where it is. `true` when its spinner moved on.
    fn tick_docs_setup(&mut self) -> bool {
        if !self.settings_open() {
            return false;
        }
        let (moved, work) = self.settings.tick_docs_setup(Instant::now());
        if work {
            self.start_docs_work();
        }
        moved
    }

    /// Start Settings ▸ Changelog's waiting work off the UI thread, in
    /// order on one thread; each result comes back under its project.
    fn start_changelog_work(&mut self) {
        let Some((project, work)) = self.settings.take_changelog_work() else {
            return;
        };
        self.spawn_changelog_work(project, work, false);
    }

    /// Start the Changelog page's set-up work off the UI thread.
    fn start_changelog_setup_work(&mut self) {
        let Some(project) = self.client.project().map(str::to_string) else {
            return;
        };
        let work = self.changelog.take_storage_work();
        if !work.is_empty() {
            self.spawn_changelog_work(project, work, true);
        }
    }

    fn spawn_changelog_work(&mut self, project: String, work: Vec<shelbi_app::changelog_storage::StorageWork>, setup: bool) {
        let ask = (self.changelog_ask)(&project);
        let tx = self.settings_tx.clone();
        let spawned = std::thread::Builder::new().name("shelbi-shell-changelog".into()).spawn(move || {
            for item in work {
                let done = Box::new(item.run(&ask));
                let msg = if setup {
                    SettingsMsg::ChangelogSetup(project.clone(), done)
                } else {
                    SettingsMsg::Changelog(project.clone(), done)
                };
                let _ = tx.send(msg);
            }
        });
        if let Err(e) = spawned {
            self.status = Some(format!("Couldn't start the changelog's work: {e}"));
        }
    }

    /// Start Settings ▸ Phones' waiting work off the UI thread, in order on
    /// one thread.
    fn start_phones_work(&mut self) {
        let work = self.settings.take_phones_work();
        if work.is_empty() {
            return;
        }
        let env = (self.phones_env)();
        let tx = self.settings_tx.clone();
        let spawned = std::thread::Builder::new().name("shelbi-shell-phones".into()).spawn(move || {
            use shelbi_app::settings::phones::{PhonesDone, PhonesWork};
            for item in work {
                let done = match &env {
                    Ok(env) => item.run(env),
                    Err(e) => match item {
                        PhonesWork::List => PhonesDone::Listed(Err(e.clone())),
                        PhonesWork::Start => PhonesDone::Started(Err(shelbi_app::phones::reach::ReachError {
                            message: e.clone(),
                            link: None,
                        })),
                        PhonesWork::Poll(id) => PhonesDone::Polled(id, None),
                        PhonesWork::Cancel(_) => PhonesDone::Cancelled(Err(e.clone())),
                        PhonesWork::Remove(_) => PhonesDone::Removed(Err(e.clone())),
                    },
                };
                let _ = tx.send(SettingsMsg::Phones(Box::new(done)));
            }
        });
        if let Err(e) = spawned {
            self.status = Some(format!("Couldn't start the phones' work: {e}"));
        }
    }

    /// Settings ▸ Phones' clock: a shown code is asked about once a second,
    /// and counts down. `true` to redraw.
    fn tick_phones(&mut self) -> bool {
        let (redraw, work) = self.settings.tick_phones(Instant::now());
        if work {
            self.start_phones_work();
        }
        redraw && self.settings_open()
    }

    /// Workflows' Sync now off the UI thread.
    fn sync_statuses(&mut self, project: String) {
        let service = (self.tracker_service)(&project);
        let tx = self.settings_tx.clone();
        let spawned = std::thread::Builder::new().name("shelbi-shell-status-sync".into()).spawn(move || {
            let sync = (service.sync_statuses)();
            let _ = tx.send(SettingsMsg::StatusesSynced(project.clone(), sync));
        });
        if let Err(e) = spawned {
            self.status = Some(format!("Couldn't start the sync: {e}"));
        }
    }

    /// Start the agent editor's waiting work (its read, save, duplicate or
    /// delete) off the UI thread, through the Agents page's reader. The
    /// result comes back under the work's ticket, so one for an editor (or
    /// a project) no longer shown is dropped.
    fn start_agent_work(&mut self) {
        let Some((ticket, work)) = self.settings.take_agent_work() else {
            return;
        };
        let tx = self.settings_tx.clone();
        let reader = self.agents_reader.clone();
        let sent = ticket.clone();
        let spawned = std::thread::Builder::new()
            .name("shelbi-shell-agent-editor".into())
            .spawn(move || {
                let done = settings::run_agent_work(work, &*reader);
                let _ = tx.send(SettingsMsg::AgentEditor(sent, Box::new(done)));
            });
        if let Err(e) = spawned {
            let done = settings::AgentDone::Loaded(Err(format!("couldn't start the work: {e}")));
            self.agent_landed(&ticket, done);
        }
    }

    /// The agent editor's work landed: carry on (an agent's files never
    /// change the board).
    fn agent_landed(&mut self, ticket: &Ticket, done: settings::AgentDone) {
        let (action, _wrote) = self.settings.agent_landed(ticket, done);
        self.apply_settings_action(action);
    }

    /// The editor's work landed: refresh the board when it wrote the files
    /// (its columns follow the workflows), and carry on.
    fn editor_landed(&mut self, ticket: &Ticket, done: settings::EditorDone) {
        let (action, wrote) = self.settings.editor_landed(ticket, done);
        if wrote {
            self.request_refresh();
        }
        self.apply_settings_action(action);
    }

    /// Write a Keybindings change to `keys.yaml` off the UI thread (the page
    /// starts no other until it lands).
    fn save_keys(&mut self, change: KeysChange) {
        let project = self.client.project().map(str::to_string);
        let store = self.keys_store.clone();
        let tx = self.settings_tx.clone();
        let spawned = std::thread::Builder::new()
            .name("shelbi-shell-keys-save".into())
            .spawn(move || {
                let _ = tx.send(SettingsMsg::KeysSaved(store.save(&change, project.as_deref())));
            });
        if let Err(e) = spawned {
            self.keys_saved(Err(format!("couldn't start the save: {e}")));
        }
    }

    /// A `keys.yaml` save landed: the shell takes the bindings it wrote.
    fn keys_saved(&mut self, result: Result<String, String>) {
        let (action, reload) = self.settings.keys_saved(result);
        self.apply_settings_action(action);
        if reload && self.settings_open() {
            self.load_settings(true);
        }
    }

    /// Open `keys.yaml` in the user's editor (a stub first when missing); the
    /// run loop hands it the terminal, and the page rereads the file after.
    fn open_keys_file(&mut self) {
        match self.keys_store.ensure() {
            Ok(path) => self.pending_editor = Some(path),
            Err(e) => self.settings.keys_mut().open_failed(e),
        }
    }

    /// Run with the bindings in effect: the Keybindings page's, after a save
    /// or a read of `keys.yaml` it took. Every consumer follows at once: the
    /// shell's key routing, the palette chord and its mode, the embedded
    /// board, activity feed and task popover (keys and footers), the sidebar
    /// footer, and Settings' own hints.
    fn apply_keymaps(&mut self) {
        let keymaps = self.settings.keymaps().clone();
        self.palette_chord = keymaps
            .global
            .first_chord_for(GlobalAction::OpenPalette)
            .copied();
        self.kanban.keymaps = keymaps.clone();
        self.activity.set_keymaps(keymaps.clone());
        if let Some(ActiveOverlay::TaskDescription { keymaps: k, .. }) = self.overlay.as_mut() {
            **k = keymaps.clone();
        }
        self.keymaps = keymaps;
        let setup = self.diff_setup();
        if let Some(r) = self.review.as_mut() {
            r.set_diff_setup(setup.clone());
        }
        if let Some(w) = self.workspace.as_mut() {
            w.set_diff_setup(setup);
        }
        self.dirty = true;
    }

    /// Start the shown page's save (the unsaved-edits prompt's Save) off the
    /// UI thread.
    fn save_settings(&mut self) {
        let project = self.client.project().map(str::to_string);
        let (ticket, work) = match self.settings.begin_save(project.as_deref(), &self.settings_writer) {
            None => return,
            Some(settings::SaveStart::Commit(job)) => return self.commit_agents(*job),
            Some(settings::SaveStart::Work(ticket, work)) => (ticket, work),
        };
        let tx = self.settings_tx.clone();
        let sent = ticket.clone();
        let spawned = std::thread::Builder::new()
            .name("shelbi-shell-settings-save".into())
            .spawn(move || {
                let _ = tx.send(SettingsMsg::Saved(sent, work()));
            });
        if let Err(e) = spawned {
            let action = self
                .settings
                .saved(&ticket, Err(format!("couldn't start the save: {e}")));
            self.apply_settings_action(action);
        }
    }

    /// Drain Settings' finished loads and saves. Returns whether any landed.
    fn poll_settings(&mut self) -> bool {
        let mut landed = false;
        while let Ok(msg) = self.settings_rx.try_recv() {
            landed = true;
            match msg {
                SettingsMsg::Loaded(ticket, summary) => {
                    self.settings.loaded(&ticket, Ok(*summary));
                }
                SettingsMsg::Saved(ticket, result) => {
                    let action = self.settings.saved(&ticket, result);
                    self.apply_settings_action(action);
                }
                SettingsMsg::Written(result, tools) => {
                    self.settings.config_written(result);
                    if let Some(tools) = tools {
                        self.apply_panel_tools(tools);
                    }
                }
                SettingsMsg::ToolsDetected(detected) => self.settings.tools_detected(detected),
                SettingsMsg::Tailscale(reading) => self.settings.tailscale_read(Instant::now(), reading),
                SettingsMsg::SshChosen(result) => self.settings.ssh_chosen(result),
                SettingsMsg::WorkflowsLoaded(ticket, config) => {
                    self.settings.workflows_loaded(&ticket, *config);
                }
                SettingsMsg::OrchestratorLoaded(ticket, config) => {
                    self.settings.orchestrator_loaded(&ticket, *config);
                }
                SettingsMsg::OrchestratorSaved(ticket, saved) => {
                    self.settings.orchestrator_saved(&ticket, *saved);
                }
                SettingsMsg::OrchestratorRestarted(ticket, result) => {
                    self.settings.orchestrator_restarted(&ticket, result);
                }
                SettingsMsg::NavigationLoaded(ticket, config) => {
                    self.settings.navigation_loaded(&ticket, *config);
                }
                SettingsMsg::NavigationSaved(ticket, saved) => {
                    if let Some(views) = self.settings.navigation_saved(&ticket, *saved) {
                        self.apply_nav(&views);
                    }
                }
                SettingsMsg::PropertiesLoaded(ticket, config) => {
                    let action = self.settings.properties_loaded(&ticket, *config);
                    self.apply_settings_action(action);
                }
                SettingsMsg::CodeHostChecked(ticket, found) => self.settings.code_host_checked(&ticket, found),
                SettingsMsg::IssuesLoaded(ticket, config) => {
                    let action = self.settings.issues_loaded(&ticket, *config);
                    self.apply_settings_action(action);
                }
                SettingsMsg::Tracker(project, done) => {
                    let (action, wrote) = self.settings.tracker_done(&project, *done);
                    if wrote {
                        // The board follows the new tracker.
                        self.request_refresh();
                    }
                    self.apply_settings_action(action);
                }
                SettingsMsg::Docs(project, generation, done) => {
                    let action = self.settings.docs_done(&project, generation, *done);
                    self.apply_settings_action(action);
                }
                SettingsMsg::Changelog(project, done) => {
                    let applied = matches!(
                        &*done,
                        shelbi_app::changelog_storage::StorageDone::Applied(
                            shelbi_app::changelog_storage::StorageReply::Status(_)
                        )
                    );
                    let action = self.settings.changelog_done(&project, *done);
                    if applied {
                        // The Changelog page follows it to its new place.
                        self.request_refresh();
                    }
                    self.apply_settings_action(action);
                }
                SettingsMsg::Phones(done) => {
                    let action = self.settings.phones_done(*done);
                    self.apply_settings_action(action);
                }
                SettingsMsg::ChangelogSetup(project, done) => {
                    if self.client.project() == Some(project.as_str()) && self.changelog.storage_done(*done) {
                        self.request_refresh();
                    }
                    self.start_changelog_setup_work();
                }
                SettingsMsg::StatusesSynced(project, sync) => {
                    let action = self.settings.statuses_synced(&project, sync);
                    self.request_refresh();
                    self.apply_settings_action(action);
                }
                SettingsMsg::PropertiesSaved(ticket, saved) => {
                    let landed = saved.is_ok();
                    let action = self.settings.properties_saved(&ticket, *saved);
                    self.apply_settings_action(action);
                    if landed {
                        self.check_code_host();
                        // A new name shows in the sidebar header once the
                        // snapshot reads the project again (the palette reads
                        // it each time it opens).
                        self.request_refresh();
                    }
                }
                SettingsMsg::WorkflowsCommitted(ticket, done) => {
                    self.workflows_committed(&ticket, *done);
                }
                SettingsMsg::KeysLoaded(ticket, result) => {
                    let action = self.settings.keys_loaded(&ticket, result);
                    self.apply_settings_action(action);
                }
                SettingsMsg::KeysSaved(result) => self.keys_saved(result),
                SettingsMsg::AgentsLoaded(id, ticket, config) => {
                    self.settings.agents_loaded(id, &ticket, *config);
                }
                SettingsMsg::AgentsCommitted(id, done) => {
                    let (next, action) = self.settings.agents_committed(id, *done);
                    if let Some(job) = next {
                        self.commit_agents(job);
                    }
                    self.apply_settings_action(action);
                }
                SettingsMsg::PoolLoaded(ticket, read) => {
                    // An edit made elsewhere: the sidebar follows the page.
                    if self.settings.pool_loaded(&ticket, read) {
                        self.request_refresh();
                    }
                }
                SettingsMsg::PoolDone(ticket, result) => {
                    let landed = self.settings.pool_finished(&ticket, *result);
                    self.pool_landed(landed);
                }
                SettingsMsg::MachineDone(ticket, job, result) => {
                    let landed = self.settings.machine_finished(&ticket, &job, *result);
                    self.pool_landed(landed);
                }
                SettingsMsg::CheckDone(form, request, outcome) => {
                    let action = self.settings.check_finished(form, &request, *outcome);
                    self.apply_settings_action(action);
                }
                SettingsMsg::Editor(ticket, done) => self.editor_landed(&ticket, *done),
                SettingsMsg::AgentEditor(ticket, done) => self.agent_landed(&ticket, *done),
            }
        }
        if self.settings_open() {
            let (probed, due) = self.settings.tick(Instant::now());
            landed |= probed;
            landed |= self.settings.poll_ssh();
            if due {
                self.load_settings(true);
            }
            if self.settings.begin_tailscale(Instant::now()) {
                self.look_for_tailscale();
            }
            let look = self.settings.poll_machine(Instant::now());
            self.apply_settings_action(look);
        }
        // A theme config.yaml now holds (read on entering Settings or after
        // an outside edit, or just saved): every surface paints in it from
        // the next frame, and the open sessions are told their new colors.
        if let Some(theme) = self.settings.take_theme() {
            crate::theme::install(theme);
            self.dirty = true;
        }
        landed
    }

    /// Look for Tailscale off the UI thread, for General's group and
    /// Workspaces' line.
    fn look_for_tailscale(&mut self) {
        let reader = self.tailscale_reader.clone();
        let tx = self.settings_tx.clone();
        let spawned = std::thread::Builder::new().name("shelbi-shell-tailscale".into()).spawn(move || {
            let _ = tx.send(SettingsMsg::Tailscale(reader()));
        });
        if spawned.is_err() {
            self.settings.tailscale_read(Instant::now(), None);
        }
    }

    /// Save what the user chose for a machine's Tailscale SSH, off the UI
    /// thread: it may wait for a connection to close.
    fn choose_ssh(&mut self, choice: shelbi_app::settings::tailscale_ssh::Choice) {
        let ssh = self.settings.ssh_actions();
        let tx = self.settings_tx.clone();
        let spawned = std::thread::Builder::new().name("shelbi-shell-ssh-choice".into()).spawn(move || {
            let _ = tx.send(SettingsMsg::SshChosen(ssh.choose(&choice)));
        });
        if let Err(e) = spawned {
            self.settings.ssh_chosen(Err(format!("couldn't start the save: {e}")));
        }
    }

    /// Write one preference off the UI thread (General's immediate-save
    /// controls). The form shows it pending until the result lands.
    fn write_setting(&mut self, change: shelbi_app::settings::general::Change) {
        let writer = self.settings_writer.clone();
        let panel_tools = self.panel_tools.clone();
        // An open panel's Edit / View Diff follow the new setting.
        let project = self.client.project().map(str::to_string).filter(|_| self.review.is_some() || self.workspace.is_some());
        let ssh = self.settings.ssh_actions();
        let tx = self.settings_tx.clone();
        let spawned = std::thread::Builder::new()
            .name("shelbi-shell-settings-write".into())
            .spawn(move || {
                let written = writer(&change);
                if written.is_ok() && change.is_tailscale_switch() {
                    ssh.settle();
                }
                let tools = match (&written, project) {
                    (Ok(cfg), Some(project)) => Some(panel_tools(&project, cfg)),
                    _ => None,
                };
                let _ = tx.send(SettingsMsg::Written(written, tools));
            });
        if let Err(e) = spawned {
            self.settings
                .config_written(Err(format!("Couldn't start the save: {e}")));
        }
    }

    /// The open workspace and review panels take the editor's name and
    /// which of Edit / View Diff open an app, after a General save.
    fn apply_panel_tools(&mut self, tools: PanelTools) {
        if let Some(r) = self.review.as_mut() {
            r.set_tools(tools.editor_name.clone(), tools.apps);
        }
        if let Some(w) = self.workspace.as_mut() {
            // A remote workspace's Edit and View Diff are always panes on its
            // machine (an app opens local worktrees only).
            if w.remote_address().is_some() {
                w.set_tools(tools.pane_editor_name, shelbi_state::AppTools::default());
            } else {
                w.set_tools(tools.editor_name, tools.apps);
            }
        }
    }

    /// Carry out what a Settings key or click asked for.
    fn apply_settings_action(&mut self, action: SettingsAction) {
        match action {
            SettingsAction::Stay => {}
            SettingsAction::Leave => self.leave_settings(),
            SettingsAction::SwitchProject(project) => self.switch_project(&project),
            SettingsAction::OpenSwitcher => self.open_project_switcher(),
            SettingsAction::Run(effect) => self.dispatch_effect(effect),
            SettingsAction::Load => self.load_settings(false),
            SettingsAction::Reload => self.load_settings(true),
            SettingsAction::Save => self.save_settings(),
            SettingsAction::Write(change) => self.write_setting(change),
            SettingsAction::ChooseSsh(choice) => self.choose_ssh(choice),
            SettingsAction::LookForTailscale => self.settings.ask_for_tailscale(),
            SettingsAction::OpenUrl(url) => self.open_url(url),
            SettingsAction::Copy(text) => copy_to_clipboard(&text),
            SettingsAction::EditFile(path) => self.pending_editor = Some(path),
            SettingsAction::Commit => self.start_workflows_commit(),
            SettingsAction::EditWorkflow { name, status } => self.edit_workflow(&name, status),
            SettingsAction::EditorWork => self.start_editor_work(),
            SettingsAction::TrackerWork => self.start_tracker_work(),
            SettingsAction::GrantGithubProjects => self.pending_github_projects_grant = true,
            SettingsAction::SyncStatuses(project) => self.sync_statuses(project),
            SettingsAction::AgentWork => self.start_agent_work(),
            SettingsAction::EditYaml(file) => self.edit_settings_file(file),
            SettingsAction::SaveKeys(change) => self.save_keys(change),
            SettingsAction::OpenKeys => self.open_keys_file(),
            SettingsAction::ApplyKeymaps => self.apply_keymaps(),
                        SettingsAction::CommitAgents(job) => self.commit_agents(*job),
            SettingsAction::Status(text) => self.status = Some(text),
            SettingsAction::RunPool(ticket, job) => self.run_pool(ticket, job),
            SettingsAction::RunMachine(ticket, job) => self.run_machine(ticket, job),
            SettingsAction::RunCheck(job) => self.run_check(*job),
            SettingsAction::SaveOrchestrator(save) => self.save_orchestrator(*save),
            SettingsAction::SaveNavigation(save) => self.save_navigation(*save),
            SettingsAction::RestartOrchestrator(ticket, project) => self.restart_orchestrator(ticket, project),
            SettingsAction::SaveProperties(save) => self.save_properties(*save),
            SettingsAction::DocsWork => self.start_docs_work(),
            SettingsAction::ChangelogWork => self.start_changelog_work(),
            SettingsAction::PhonesWork => self.start_phones_work(),
        }
        self.dirty = true;
    }

    /// Act on what the active overlay yielded.
    fn apply_overlay_event(&mut self, event: OverlayEvent) {
        // A load menu that closes without a pick leaves its pane choosing:
        // the pane's placeholder offers the menu again.
        if !matches!(event, OverlayEvent::Stay | OverlayEvent::LoadPane(_)) {
            self.panes.menu_dismissed();
        }
        match event {
            OverlayEvent::Stay => {}
            OverlayEvent::LoadPane(kind) => {
                self.overlay = None;
                self.client.focus_main();
                if let Some(id) = self.panes.pick(kind) {
                    self.panes.focus_pane(&id);
                }
            }
            OverlayEvent::Close => {
                self.overlay = None;
                self.client.focus_main();
            }
            // Marking it is quick; its host lets the device go by itself.
            // One on another machine is asked of it through its relay, off
            // the UI thread: the answer comes back as a toast.
            OverlayEvent::StopSimulator(sim) => {
                self.overlay = None;
                self.client.focus_main();
                self.stop_simulator(sim);
            }
            // The chat under it reattaches to the new session by itself.
            OverlayEvent::OrchestratorSwitched(line) => {
                self.overlay = None;
                self.client.focus_main();
                self.status = Some(line);
                // The chip names what runs now.
                if let Some(chip) = &self.provider_chip {
                    chip.reload();
                }
            }
            OverlayEvent::FocusSidebar => {
                self.overlay = None;
                self.client.focus_sidebar();
            }
            OverlayEvent::RunEntry(entry) => {
                // Close the palette first; the command's effect may open a
                // different overlay (error log / Zen intro) in its place.
                self.overlay = None;
                self.client.focus_main();
                self.run_entry(&entry);
            }
            OverlayEvent::ReviewConfirmed { task_id, slot } => {
                self.overlay = None;
                self.client.focus_main();
                // Load the queued task onto the chosen slot through the daemon,
                // off the UI thread; the daemon's `ReviewOpened` event opens the
                // interface once the slot is serving. An occupied slot is a
                // bump: it may wait for the slot's agent instead.
                match self.review_asked.take().filter(|a| a.task == task_id) {
                    Some(asked) if asked.slots.iter().any(|s| s.name == slot && s.is_bump()) => {
                        self.start_review_bump(task_id, asked.title, slot)
                    }
                    _ => self.start_review_load(task_id, slot),
                }
            }
            OverlayEvent::ReviewStopWaiting { task_id } => {
                self.overlay = None;
                self.client.focus_main();
                self.stop_bump(&task_id);
            }
            OverlayEvent::ReviewPickAgain { task_id } => {
                self.overlay = None;
                self.client.focus_main();
                // Dismiss the failure, then ask again, past the bump check (the
                // sidebar still shows the failure until its next read).
                self.stop_bump(&task_id);
                self.resolve_review(task_id);
            }
            OverlayEvent::ReviewCancelled => {
                self.overlay = None;
                self.client.focus_main();
            }
            OverlayEvent::Rejected { task_id, reason } => {
                self.overlay = None;
                self.client.focus_main();
                self.submit_reject(task_id, reason);
            }
            OverlayEvent::ZenResult {
                project,
                confirmed,
                dont_show_again,
            } => {
                self.overlay = None;
                self.client.focus_main();
                self.apply_zen_intro(project, confirmed, dont_show_again);
            }
            OverlayEvent::AddProjectCancel => {
                self.overlay = None;
                self.client.focus_main();
            }
            OverlayEvent::AddProjectSubmit(plan) => self.submit_add_project(*plan),
            OverlayEvent::OpenUrl(url) => self.open_url(url),
            OverlayEvent::FeedbackSend(submission) => self.send_feedback(submission),
            OverlayEvent::NewTaskCreate(request) => self.create_new_task(request),
            OverlayEvent::OpenAcknowledgements => {
                self.overlay = None;
                self.open_acknowledgements(AckReturn { about: true });
            }
            OverlayEvent::Launch(step) => self.apply_launch_step(step),
            OverlayEvent::RemoteConnected(session) => self.remote_connected(&session),
            OverlayEvent::CloseOthersConfirmed(closing) => {
                self.overlay = None;
                self.client.focus_main();
                self.close_projects(closing);
            }
            // A result review decides like any review: off the UI thread, the
            // row and the status line carrying it from here.
            OverlayEvent::ResultAccept { task_id } => {
                self.overlay = None;
                self.client.focus_main();
                if let Some(project) = self.client.project().map(str::to_string) {
                    let m = shelbi_app::Mutation::ApproveReview {
                        project,
                        id: task_id.clone(),
                    };
                    self.start_decision(task_id, Decision::Approve, m);
                }
            }
            // The reject prompt takes the card's place.
            OverlayEvent::ResultSendBack { task_id } => {
                self.overlay = None;
                self.client.focus_main();
                self.ask_reject_reason(task_id);
            }
            OverlayEvent::ResultOpenWorkspace(name) => {
                self.overlay = None;
                self.show(RowTarget::Session(SessionRef::Workspace(name)));
            }
            // The card stays: the folder opens in another app.
            OverlayEvent::ResultOpenFolder(path) => self.open_folder(path),
            OverlayEvent::OpenDocPath(path) => {
                self.overlay = None;
                self.open_doc_path(&path);
            }
            OverlayEvent::CopyText(text) => {
                #[cfg(test)]
                self.copied.push(text.clone());
                #[cfg(not(test))]
                copy_to_clipboard(&text);
                self.toast.show(shelbi_app::toast::Toast::info(format!("Copied {text}")), Instant::now());
            }
            // The board's description popover takes the card's place.
            OverlayEvent::ResultShowDescription => {
                let task = match self.overlay.as_mut().and_then(|o| o.result_card_mut()) {
                    Some(card) => card.review().info().task.clone(),
                    None => None,
                };
                if let Some(tf) = task {
                    self.overlay = Some(ActiveOverlay::task_description(*tf, self.keymaps.clone(), self.display_style));
                }
            }
        }
    }

    /// Close All Other Projects: ask once for every open project but `keep`
    /// (read now, so the dialog names what will close). With none open,
    /// the status line says so.
    fn ask_close_others(&mut self, keep: &str) {
        let closing: Vec<(String, String)> = self
            .palette_inputs
            .open_others(keep)
            .into_iter()
            .map(|p| (p.slug, p.label))
            .collect();
        if closing.is_empty() {
            self.status = Some("No other project is open.".to_string());
            return;
        }
        let label = self
            .sidebar_model
            .as_ref()
            .map(|m| m.project_label.clone())
            .filter(|l| !l.is_empty())
            .unwrap_or_else(|| keep.to_string());
        self.overlay = Some(ActiveOverlay::close_others(&label, closing));
    }

    /// Quit each of `projects` through the daemon, off the UI thread, one
    /// after another; [`Self::poll_close_others_job`] reports the outcome on
    /// the status line. This client and its project keep running.
    fn close_projects(&mut self, projects: Vec<String>) {
        let n = projects.len();
        let (tx, rx) = std::sync::mpsc::channel();
        let lifecycle = self.lifecycle.clone();
        let spawned = std::thread::Builder::new()
            .name("shelbi-close-others".into())
            .spawn(move || {
                let results = projects
                    .into_iter()
                    .map(|p| {
                        let result = lifecycle.close_project(&p);
                        (p, result)
                    })
                    .collect();
                let _ = tx.send(results);
            });
        match spawned {
            Ok(_) => {
                self.close_others_job = Some(rx);
                self.status = Some(format!(
                    "Closing {n} other project{}…",
                    if n == 1 { "" } else { "s" }
                ));
            }
            Err(e) => self.status = Some(format!("Couldn't close the other projects: {e}")),
        }
        self.dirty = true;
    }

    /// The other projects' quits came back: say how it went. Returns `true`
    /// when they did (so the caller redraws).
    fn poll_close_others_job(&mut self) -> bool {
        let results = match &self.close_others_job {
            Some(rx) => match rx.try_recv() {
                Ok(results) => results,
                Err(TryRecvError::Empty) => return false,
                Err(TryRecvError::Disconnected) => Vec::new(),
            },
            None => return false,
        };
        self.close_others_job = None;
        let failed: Vec<String> = results
            .iter()
            .filter_map(|(p, r)| r.as_ref().err().map(|e| format!("{p}: {e}")))
            .collect();
        let closed = results.len() - failed.len();
        self.status = Some(if failed.is_empty() {
            format!("Closed {closed} other project{}.", if closed == 1 { "" } else { "s" })
        } else {
            format!("Couldn't close {}", failed.join("; "))
        });
        self.dirty = true;
        true
    }

    /// Open `url` in the system browser with the platform opener (`open`,
    /// `xdg-open`), off the UI thread, as the review's Open in browser does.
    fn open_url(&mut self, url: String) {
        #[cfg(test)]
        {
            self.opened_urls.push(url);
        }
        #[cfg(not(test))]
        self.spawn_job(move || {
            let (prog, args) = crate::panel::open_url_command(crate::panel::current_os(), &url);
            match crate::panel::spawn_opener(&prog, &args) {
                Ok(()) => format!("opened {url}"),
                Err(e) => format!("open browser failed: {e}"),
            }
        });
    }

    /// Open a changelog's file with the system opener, or show it in the file
    /// manager, off the UI thread.
    fn open_attachment(&mut self, opening: Opening) {
        #[cfg(test)]
        {
            self.opened_files.push(opening);
        }
        #[cfg(not(test))]
        self.spawn_job(move || {
            use shelbi_app::changelog_files::{file_manager, shown_name};
            let name = shown_name(&opening.path().file_name().unwrap_or_default().to_string_lossy());
            let os = crate::panel::current_os();
            let ((prog, args), done) = match &opening {
                // The browser's opener takes a path too.
                Opening::Open(path) => {
                    (crate::panel::open_url_command(os, &path.display().to_string()), format!("opened {name}"))
                }
                Opening::Reveal(path) => {
                    (crate::panel::show_file_command(os, path), format!("showing {name} in {}", file_manager()))
                }
            };
            match crate::panel::spawn_opener(&prog, &args) {
                Ok(()) => done,
                Err(e) => format!("couldn't open {name}: {e}"),
            }
        });
    }

    /// Show the folder at `path` in the system's file manager, off the UI
    /// thread.
    fn open_folder(&mut self, path: String) {
        #[cfg(test)]
        {
            self.opened_urls.push(path);
        }
        #[cfg(not(test))]
        self.spawn_job(move || {
            let (prog, args) = crate::panel::reveal_command(crate::panel::current_os(), &path);
            match crate::panel::spawn_opener(&prog, &args) {
                Ok(()) => format!("opened {path}"),
                Err(e) => format!("couldn't open the folder: {e}"),
            }
        });
    }

    /// Post Contact Us's `submission` off the UI thread (it remembers the
    /// name and email, then waits on the endpoint); [`Self::poll_feedback_job`]
    /// hands the answer back to the dialog. The dialog stays up and sending
    /// meanwhile: it can't send again or close.
    fn send_feedback(&mut self, submission: shelbi_app::feedback::Submission) {
        let (tx, rx) = std::sync::mpsc::channel();
        let service = self.feedback_service.clone();
        let spawned = std::thread::Builder::new()
            .name("shelbi-feedback".into())
            .spawn(move || {
                let _ = tx.send(service.send(&submission));
            });
        match spawned {
            Ok(_) => self.feedback_job = Some(rx),
            Err(e) => self.feedback_landed(Err(shelbi_app::feedback::FeedbackError::Network(e.to_string()))),
        }
    }

    /// Open New task for `project` over the current view, its pickers from
    /// the board's loaded workflows.
    fn open_new_task(&mut self, project: &str) {
        let dialog = ActiveOverlay::new_task(
            project,
            &self.kanban.input.workflows,
            &self.kanban.input.default_workflow_name,
            self.kanban.input.new_issue.clone(),
        );
        self.overlay = Some(dialog);
        self.dirty = true;
    }

    /// Run New task's create off the UI thread; [`Self::poll_new_task_job`]
    /// hands the answer back. The dialog stays up meanwhile, "Creating…".
    fn create_new_task(&mut self, request: shelbi_app::new_task::CreateRequest) {
        let Some(ActiveOverlay::NewTask(dialog)) = self.overlay.as_ref() else {
            return;
        };
        let project = dialog.project().to_string();
        let runner = self.new_task_runner.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        let spawned = std::thread::Builder::new()
            .name("shelbi-new-task".into())
            .spawn(move || {
                let _ = tx.send(runner(&project, &request));
            });
        match spawned {
            Ok(_) => self.new_task_job = Some(rx),
            Err(e) => self.new_task_landed(Err(e.to_string())),
        }
    }

    /// New task's create came back: hand it to the dialog. Returns `true`
    /// when it did (so the caller redraws).
    fn poll_new_task_job(&mut self) -> bool {
        let result = match &self.new_task_job {
            Some(rx) => match rx.try_recv() {
                Ok(result) => result,
                Err(TryRecvError::Empty) => return false,
                Err(TryRecvError::Disconnected) => Err("the create stopped unexpectedly".to_string()),
            },
            None => return false,
        };
        self.new_task_job = None;
        self.new_task_landed(result);
        true
    }

    /// Created: close the dialog and say so (and what became of the
    /// write-up) on the status line; failed: the error under the form.
    fn new_task_landed(&mut self, result: Result<shelbi_app::new_task::Created, String>) {
        let message = result.as_ref().ok().map(|c| c.message());
        let Some(ActiveOverlay::NewTask(dialog)) = self.overlay.as_mut() else {
            self.status = message;
            return;
        };
        let step = dialog.finished(result.map(|_| ()));
        if step == crate::overlay::new_task::Step::Close {
            self.overlay = None;
            self.client.focus_main();
        }
        if message.is_some() {
            self.status = message;
        }
        self.dirty = true;
    }

    /// The Contact Us send came back: hand it to the dialog. Returns `true`
    /// when it did (so the caller redraws).
    fn poll_feedback_job(&mut self) -> bool {
        let result = match &self.feedback_job {
            Some(rx) => match rx.try_recv() {
                Ok(result) => result,
                Err(TryRecvError::Empty) => return false,
                Err(TryRecvError::Disconnected) => {
                    Err(shelbi_app::feedback::FeedbackError::Network("the send stopped unexpectedly".to_string()))
                }
            },
            None => return false,
        };
        self.feedback_job = None;
        self.feedback_landed(result);
        true
    }

    fn feedback_landed(&mut self, result: Result<(), shelbi_app::feedback::FeedbackError>) {
        if let Err(e) = &result {
            tracing::warn!("feedback wasn't sent: {e}");
        }
        if let Some(ActiveOverlay::Feedback(dialog)) = self.overlay.as_mut() {
            dialog.finished(result);
        }
        self.dirty = true;
    }

    /// Create the add-project form's answers off the UI thread (file IO and
    /// git can block) through the one creation engine. Bad input (a name
    /// taken since the form checked it) reopens nothing: the form already
    /// closed, so the status line says what's wrong. On success
    /// [`Self::poll_create_job`] switches to the new project on the UI thread.
    fn submit_add_project(&mut self, plan: shelbi_app::new_project::NewProject) {
        self.overlay = None;
        self.client.focus_main();
        let (tx, rx) = std::sync::mpsc::channel();
        if std::thread::Builder::new()
            .name("shelbi-add-project".into())
            .spawn(move || {
                let outcome = match project_create::create_project(
                    &plan,
                    project_create::Attempt::New,
                    &mut project_create::NullReporter,
                ) {
                    Ok(slug) => CreateOutcome::Created(slug),
                    Err(project_create::AddProjectError::Invalid(msg)) => {
                        CreateOutcome::Failed(format!("Add project failed: {msg}"))
                    }
                    Err(project_create::AddProjectError::Failed(msg)) => CreateOutcome::Failed(msg),
                };
                let _ = tx.send(outcome);
            })
            .is_ok()
        {
            self.status = Some("Creating project…".to_string());
            self.create_job = Some(rx);
        }
    }

    /// Poll the pending add-project scaffold without blocking. On success,
    /// switch to the freshly created project; on failure, surface the error.
    /// Returns `true` when the job finished (so the caller redraws).
    fn poll_create_job(&mut self) -> bool {
        let outcome = match &self.create_job {
            Some(rx) => match rx.try_recv() {
                Ok(o) => o,
                Err(TryRecvError::Empty) => return false,
                Err(TryRecvError::Disconnected) => {
                    CreateOutcome::Failed("add project stopped unexpectedly".to_string())
                }
            },
            None => return false,
        };
        self.create_job = None;
        match outcome {
            CreateOutcome::Created(slug) => {
                self.switch_project(&slug);
                self.status = Some(format!("Created project {slug} — switched to it"));
            }
            CreateOutcome::Failed(msg) => self.status = Some(msg),
        }
        true
    }

    /// Fold the real terminal capabilities in once the post-first-frame kitty
    /// probe has run, arming the one-time keyboard-protocol notice if warranted.
    /// Construction starts from [`Caps::detect_fast`] (no notice), so this is
    /// where the notice is first armed (`rt-tui-headless-startup-block`).
    fn set_caps(&mut self, caps: Caps) {
        self.caps = caps;
        self.settings.keys_mut().set_kitty(caps.kitty);
        self.notice = caps.keyboard_notice().map(|text| Notice {
            text: text.to_string(),
            until: Instant::now() + Duration::from_secs(NOTICE_SECS),
        });
        self.dirty = true;
    }

    /// Spawn the off-thread startup job (daemon start + dashboard bootstrap). The
    /// event loop draws its first frame and stays interactive while this runs;
    /// [`ShellState::poll_startup`] folds the result in (`rt-tui-headless-startup-block`).
    fn spawn_startup(&mut self) {
        let Some(project) = self.client.project().map(str::to_string) else {
            return;
        };
        let (tx, rx) = std::sync::mpsc::channel();
        let bootstrap = self.bootstrap.clone();
        let job_project = project.clone();
        let phase = StartupPhase::new(PHASE_DAEMON);
        let job_phase = phase.clone();
        if std::thread::Builder::new()
            .name("shelbi-shell-startup".into())
            .spawn(move || {
                // The daemon first, on its own, so the status band (and
                // `tui.log`) can tell a slow daemon from a slow orchestrator.
                let t = Instant::now();
                bootstrap.start_daemon();
                crate::startup::log_phase("daemon", t.elapsed());
                let started = if bootstrap.needs_onboarding(&job_project) {
                    bootstrap.hold_open(&job_project);
                    Ok(Started::Onboarding)
                } else {
                    job_phase.set(PHASE_ORCHESTRATOR);
                    let t = Instant::now();
                    let r = bootstrap.bootstrap(&job_project).map(|()| Started::Orchestrator);
                    crate::startup::log_phase("orchestrator", t.elapsed());
                    r
                };
                let _ = tx.send(started);
            })
            .is_ok()
        {
            self.startup_rx = Some((project, rx));
            self.startup_phase = Some(phase);
        }
    }

    /// Check, off the UI thread, that what opening `project` takes is
    /// installed. A check still running for the project left is dropped.
    fn spawn_tools_check(&mut self, project: &str) {
        let Some(check) = self.check_tools else {
            return;
        };
        let (tx, rx) = std::sync::mpsc::channel();
        let project = project.to_string();
        self.tools_rx = std::thread::Builder::new()
            .name("shelbi-tools-check".into())
            .spawn(move || {
                let _ = tx.send(check(&project));
            })
            .is_ok()
            .then_some(rx);
    }

    /// The tools check's answer, once, when it found something to ask for.
    fn take_tools_needed(&mut self) -> Option<shelbi_app::prereqs::Needs> {
        match self.tools_rx.as_ref()?.try_recv() {
            Err(TryRecvError::Empty) => None,
            Ok(needs) => {
                self.tools_rx = None;
                needs
            }
            Err(TryRecvError::Disconnected) => {
                self.tools_rx = None;
                None
            }
        }
    }

    /// Poll the off-thread startup job without blocking. On success, re-attach
    /// the orchestrator/workspace session now that the dashboard is up (an attach
    /// that failed before bootstrap retries); on failure, surface the message.
    /// Returns `true` when the job finished (so the caller redraws).
    fn poll_startup(&mut self) -> bool {
        let result = match &self.startup_rx {
            // A job for a project the user has since left is stale: drop it
            // without touching the current project's view or status. (A switch
            // already replaces the job; this guards any other path.)
            Some((project, _)) if self.client.project() != Some(project.as_str()) => {
                self.startup_rx = None;
                self.startup_phase = None;
                return false;
            }
            Some((_, rx)) => match rx.try_recv() {
                Ok(r) => r,
                Err(TryRecvError::Empty) => return false,
                Err(TryRecvError::Disconnected) => {
                    Err("startup stopped unexpectedly".to_string())
                }
            },
            None => return false,
        };
        self.startup_rx = None;
        self.startup_phase = None;
        crate::startup::log_phase("ready", crate::startup::since_launch());
        match result {
            Ok(Started::Onboarding) => {
                // Nothing launched: the Orchestrator view shows the onboarding
                // until its Launch Orchestrator.
                if let Some(project) = self.client.project() {
                    if self.onboarding.as_ref().map(|o| o.project()) != Some(project) {
                        self.onboarding = Some(onboarding::OnboardingPage::new(project));
                    }
                }
                if self.status.as_deref() == Some(STARTUP_STATUS) {
                    self.status = None;
                }
            }
            Ok(Started::Orchestrator) => {
                self.onboarding = None;
                // The orchestrator session exists now; re-attach if the main area
                // is showing a session (a native view doesn't need it).
                if matches!(self.main_view, MainView::Session) {
                    self.sessions.reconnect();
                }
                if self.status.as_deref() == Some(STARTUP_STATUS) {
                    self.status = None;
                }
            }
            Err(msg) => self.status = Some(msg),
        }
        true
    }

    /// Whether the main area shows the onboarding: the Orchestrator view of
    /// a project whose orchestrator isn't set up (`orch-onboarding`).
    fn onboarding_shown(&self) -> bool {
        self.onboarding.is_some()
            && matches!(self.main_view, MainView::Session)
            && self.sessions.current_target() == Some(&SessionRef::Orchestrator)
    }

    /// The session the main area shows, as a provider switch names it: the
    /// orchestrator on the Orchestrator view, a working workspace's agent on
    /// its issue, a review's Review agent on its slot. `None` elsewhere.
    fn shown_switch_target(&self) -> Option<shelbi_app::orchestrator_switch::Target> {
        use shelbi_app::orchestrator_switch::Target;
        if self.settings_open() {
            return None;
        }
        let model = self.sidebar_model.as_ref();
        match &self.main_view {
            MainView::Session
                if self.sessions.current_target() == Some(&SessionRef::Orchestrator) && !self.onboarding_shown() =>
            {
                Some(Target::Orchestrator)
            }
            MainView::Workspace(name) => {
                let row = model?.workspaces.iter().find(|w| &w.name == name)?;
                Some(Target::Workspace {
                    workspace: name.clone(),
                    agent: row.agent.clone().unwrap_or_else(|| "developer".into()),
                    task: row.current_task.clone()?,
                })
            }
            MainView::Review(task) => {
                let row = model?.reviews.iter().find(|r| &r.task_id == task)?;
                Some(Target::Workspace {
                    workspace: row.workspace.clone()?,
                    agent: shelbi_state::REVIEW_AGENT.into(),
                    task: task.clone(),
                })
            }
            _ => None,
        }
    }

    /// Keep the provider chip on the shown session: built for its project
    /// and session (another's is dropped, never reused), following the
    /// workspace's issue and agent, its reads folded in. Whether to redraw.
    fn sync_provider_chip(&mut self) -> bool {
        let Some(project) = self.client.project().map(str::to_string) else {
            return self.provider_chip.take().is_some();
        };
        let Some(target) = self.shown_switch_target() else {
            return self.provider_chip.take().is_some_and(|c| c.rect.is_some());
        };
        match self.provider_chip.as_mut() {
            Some(chip) if chip.is_for(&project, &target) => chip.set_target(target),
            _ => {
                let worker = self.provider_chip_worker();
                self.provider_chip = Some(provider_chip::ProviderChip::new(&project, target, worker));
            }
        }
        self.provider_chip.as_mut().is_some_and(|c| c.poll())
    }

    fn provider_chip_worker(&self) -> Box<dyn crate::overlay::orchestrator_switch::Worker> {
        crate::overlay::orchestrator_switch::threads()
    }

    /// The worker session the main area shows, as the palette's Switch
    /// Provider names it. `None` over the Orchestrator view (its switch is
    /// Switch Orchestrator Provider) and wherever no session shows.
    fn shown_worker_session(&self) -> Option<shelbi_app::command::SessionSwitchItem> {
        match self.shown_switch_target()? {
            shelbi_app::orchestrator_switch::Target::Orchestrator => None,
            shelbi_app::orchestrator_switch::Target::Workspace { workspace, agent, .. } => {
                Some(shelbi_app::command::SessionSwitchItem { workspace, agent })
            }
        }
    }

    /// Switch provider for the session the main area shows (the global
    /// `switch_provider` key, Alt+S by default): the chip's dialog without
    /// the mouse. Whether a session showed to switch.
    fn open_shown_session_switch(&mut self) -> bool {
        let (Some(project), Some(target)) = (self.client.project().map(str::to_string), self.shown_switch_target())
        else {
            return false;
        };
        self.overlay = Some(ActiveOverlay::session_switch(&project, target));
        true
    }

    /// The palette's Switch Provider · <workspace> (<Agent>): the dialog for
    /// the worker session `workspace` shows, as its chip opens it. The
    /// palette lists it only while that session shows; if the main area
    /// moved on since, it says so rather than switch another session.
    fn open_worker_session_switch(&mut self, project: &str, workspace: &str) {
        match self.shown_switch_target() {
            Some(target) if target.workspace() == Some(workspace) => {
                self.overlay = Some(ActiveOverlay::session_switch(project, target));
            }
            _ => self.status = Some(format!("{workspace}'s session isn't shown")),
        }
    }

    /// A click on the provider chip: Switch provider for its session.
    fn open_provider_switch(&mut self) {
        let Some(chip) = self.provider_chip.as_ref() else {
            return;
        };
        let (project, target) = (chip.project().to_string(), chip.target().clone());
        self.overlay = Some(ActiveOverlay::session_switch(&project, target));
    }

    /// Fold in Switch orchestrator provider's read, progress and result:
    /// a landed switch closes the dialog and says so.
    fn poll_orchestrator_switch(&mut self) -> bool {
        let Some(ActiveOverlay::OrchestratorSwitch(dialog)) = self.overlay.as_mut() else {
            return false;
        };
        let (changed, step) = dialog.poll();
        if let crate::overlay::orchestrator_switch::Step::Switched(line) = step {
            self.apply_overlay_event(OverlayEvent::OrchestratorSwitched(line));
            return true;
        }
        changed
    }

    /// Fold in the onboarding's finished reads and saves. Launch
    /// Orchestrator's landing starts the orchestrator through the usual
    /// startup (the project counts as set up now, so it launches) and the
    /// view attaches its terminal once it is up.
    fn poll_onboarding(&mut self) -> bool {
        let Some(page) = self.onboarding.as_mut() else {
            return false;
        };
        let (changed, action) = page.poll();
        self.apply_onboarding_action(action);
        changed
    }

    fn apply_onboarding_action(&mut self, action: onboarding::PageAction) {
        match action {
            onboarding::PageAction::Stay => {}
            onboarding::PageAction::Launch => {
                self.status = Some(STARTUP_STATUS.to_string());
                self.spawn_startup();
            }
        }
        self.dirty = true;
    }

    /// Resolve a palette entry to its command effect and dispatch it.
    fn run_entry(&mut self, entry: &shelbi_palette::Entry) {
        match CommandKind::from_id(&entry.id) {
            Some(kind) => self.run_command(kind),
            None => self.status = Some(format!("unknown command: {}", entry.id)),
        }
    }

    /// Run a registry command against the current project (the palette's
    /// entries and the sidebar footer's buttons).
    fn run_command(&mut self, kind: CommandKind) {
        let Some(project) = self.client.project().map(str::to_string) else {
            return;
        };
        self.dispatch_effect(kind.effect_with_project(&project));
    }

    /// Carry out a command [`Effect`]. Navigation effects change the main view
    /// directly; the error log, the add-project form, the reject prompt and the
    /// Zen intro open as overlays; an `edit:*` target opens in the user's
    /// editor; mutations run off the UI thread. Every effect and every
    /// mutation has its own arm (no catch-all), so a new one fails to compile
    /// until the TUI handles it.
    fn dispatch_effect(&mut self, effect: Effect) {
        #[cfg(test)]
        if let Some(tap) = self.effect_tap.as_mut() {
            tap.push(effect);
            return;
        }
        // A view the user picked elsewhere (the palette over Settings) takes
        // the main area: Settings closes for it.
        if self.settings_open()
            && matches!(
                effect,
                Effect::ShowView(_) | Effect::FocusWorkspace { .. } | Effect::LoadReview { .. }
            )
        {
            self.settings_return = None;
            self.settings.close();
        }
        match effect {
            Effect::ShowView(v) => self.show_view_effect(v),
            Effect::FocusWorkspace { workspace, .. } => {
                self.show(RowTarget::Session(SessionRef::Workspace(workspace)))
            }
            Effect::LoadReview { task_id, .. } => self.begin_review(task_id),
            Effect::OpenErrorLog { project } => {
                self.overlay = Some(ActiveOverlay::error_log(project));
            }
            // The palette's issue result: its detail, as a card click opens it.
            Effect::OpenIssue { id, .. } => self.open_issue(id),
            // The palette's Changelog result: the page, at that entry.
            Effect::OpenChangelogEntry { id, .. } => {
                self.show_view_effect(View::Changelog);
                self.changelog.reveal(&id);
            }
            // The palette's docs result: the Documentation, that document open (its
            // row selected) and the keys on it.
            Effect::OpenDoc { path, .. } => self.open_doc_path(&path),
            Effect::OpenEditor { target } => self.open_editor(&target),
            Effect::OpenSettings => self.open_settings(),
            // Contact Us, over everything, from the name and email given last.
            Effect::SendFeedback => {
                let remembered = self.feedback_service.remembered();
                self.overlay = Some(ActiveOverlay::feedback(remembered, self.caps.emoji));
            }
            // Over whatever is showing, Settings included.
            Effect::OpenAbout => self.overlay = Some(ActiveOverlay::about(self.caps.truecolor)),
            // Full screen over whatever is showing, Settings included.
            Effect::OpenAcknowledgements => self.open_acknowledgements(AckReturn { about: false }),
            Effect::ChangeTheme => self.change_theme(),
            // A bare switch (the palette's "Switch Project") picks the target in
            // the Projects column; a named one switches.
            Effect::SwitchProject { project } if project.is_empty() => self.open_project_switcher(),
            // Over Settings, a switch asks the shown page first (it may hold
            // unsaved edits); Settings then stays up for the new project.
            Effect::SwitchProject { project } if self.settings_open() => {
                let action = self.settings.request(settings::Leave::Project(project));
                self.apply_settings_action(action);
            }
            Effect::SwitchProject { project } => self.switch_project(&project),
            Effect::AddProject => {
                // Open the in-process add-project form over the main area. On
                // submit the shell validates + scaffolds through the shared
                // `project_create` engine (the same path `shelbi init` uses),
                // off the UI thread, then switches to the new project.
                let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
                self.overlay = Some(ActiveOverlay::add_project(&cwd));
            }
            Effect::ConnectRemote => self.open_connect_remote(),
            Effect::ShowLaunchScreen => self.show_launch_screen(),
            // The registry lists New Window only for a multi-window client
            // (`CommandModel::multi_window`, the desktop app); this terminal
            // is one window, so say where another one comes from.
            Effect::NewWindow { .. } => {
                self.status = Some(
                    "New Window is a desktop command: run shelbi in another terminal".to_string(),
                )
            }
            // The registry lists Switch Machine… only for a client that
            // switches a window between machines
            // (`CommandModel::switch_machine`, the desktop's): this terminal
            // is on one machine, so say how to reach another.
            Effect::SwitchMachine => {
                self.status = Some(
                    "The terminal client runs on one machine; connect to another with `shelbi remote connect`."
                        .to_string(),
                )
            }
            // The registry lists Print only for a client that prints
            // (`CommandModel::print`, the desktop app's): a terminal has no
            // print dialog, so say where one is.
            Effect::Print => {
                self.status = Some("Print is a desktop command: open the document in the Shelbi app".to_string())
            }
            // The machine's simulators, in the palette, to stop one. The
            // desktop app draws them; this one lists them.
            Effect::ListSimulators => match shelbi_orchestrator::simulators::list() {
                Ok(sims) => {
                    let far = shelbi_state::simulators::all_far_simulators();
                    let project = self.client.project().unwrap_or_default();
                    let menu = shelbi_app::panes::sim_menu::list_menu(project, None, &sims, &far, false);
                    self.overlay = Some(ActiveOverlay::Palette(crate::overlay::palette::Palette::for_menu(menu)));
                }
                Err(e) => self.status = Some(format!("Can't list the simulators: {e}")),
            },
            // The palette's pane rows (Split Right, Focus Pane Left ...): the
            // split area's pane host runs them, as it runs the pane keys.
            Effect::Pane(command) => self.run_pane_command(command),
            // The registry lists Open in Terminal View only in a native
            // remote window (`CommandModel::remote_host`, the desktop's): this
            // client is already the project's terminal view, and a remote
            // project opens here over `ssh -t` (`remote_connected`).
            Effect::OpenTerminalView { .. } => {
                self.client.focus_main();
                self.status = Some("You're in Shelbi's terminal view.".to_string());
            }
            // The registry lists Open shell only for a client that draws
            // shell tabs (`CommandModel::shell_tabs`, the desktop's): this
            // client runs in a terminal, so say where a shell comes from.
            Effect::OpenShell { .. } => {
                self.status = Some("Open shell is a desktop command: open a shell in another terminal".to_string())
            }
            Effect::Detach => self.quit(QuitAction::CloseUi),
            Effect::DetachOtherClients => self.detach_other_clients(),
            Effect::QuitProject { .. } => self.quit(QuitAction::QuitProject),
            Effect::CloseOtherProjects { keep } => self.ask_close_others(&keep),
            Effect::QuitShelbi => self.quit(QuitAction::QuitShelbi),
            Effect::Mutate(Mutation::ToggleZen { project }) => self.toggle_zen(project),
            // The palette's review decisions, the panel's own path. Reject asks
            // for the reason first unless one came with it.
            Effect::Mutate(Mutation::ApproveReview { project, id }) => {
                let m = Mutation::ApproveReview {
                    project,
                    id: id.clone(),
                };
                self.start_decision(id, Decision::Approve, m);
            }
            Effect::Mutate(Mutation::RejectReview { id, reason, .. }) if reason.trim().is_empty() => {
                self.ask_reject_reason(id);
            }
            Effect::Mutate(Mutation::RejectReview { project, id, reason }) => {
                let m = Mutation::RejectReview {
                    project,
                    id: id.clone(),
                    reason,
                };
                self.start_decision(id, Decision::Reject, m);
            }
            // The form's submit, wherever it came from: validate, scaffold, switch.
            Effect::Mutate(Mutation::AddProject { plan }) => self.submit_add_project(*plan),
            // The board's card mutations. The embedded board sends its own
            // through its move persister; one arriving here (no palette entry
            // produces them) goes straight to the daemon.
            Effect::Mutate(m @ Mutation::MoveIssue { .. }) => self.spawn_mutation(m, "moved", "move failed"),
            Effect::Mutate(m @ Mutation::StartIssue { .. }) => {
                self.spawn_mutation(m, "started", "start failed")
            }
            Effect::Mutate(m @ Mutation::AssignIssue { .. }) => {
                self.spawn_mutation(m, "assigned", "assign failed")
            }
            Effect::Mutate(m @ Mutation::EditIssue { .. }) => self.spawn_mutation(m, "edited", "edit failed"),
            Effect::Mutate(m @ Mutation::AddIssue { .. }) => self.spawn_mutation(m, "added", "add failed"),
            // New task, over whatever is showing, on the board's workflows.
            Effect::NewIssue { project } => self.open_new_task(&project),
            // The desktop's guided flow is a dialog; here Settings ▸ Issues
            // connects GitHub or Linear.
            Effect::ConnectTracker { .. } => self.open_settings_at(Some(SettingsPage::Issues)),
            // Over the Orchestrator view, whose terminal reattaches to the new
            // session once the switch lands.
            Effect::SwitchOrchestrator { project } => {
                self.show(RowTarget::Session(SessionRef::Orchestrator));
                self.overlay = Some(ActiveOverlay::orchestrator_switch(&project));
            }
            // Over the worker session shown, as its chip opens it.
            Effect::SwitchSession { project, workspace } => self.open_worker_session_switch(&project, &workspace),
            Effect::Mutate(m @ Mutation::PrioritizeIssue { .. }) => {
                self.spawn_mutation(m, "reordered", "reorder failed")
            }
            Effect::Mutate(Mutation::DeleteIssue { project, id }) => {
                // What it does follows the card's home: a local issue is
                // deleted even on a tracker project, a tracker issue closed or
                // canceled there.
                let effect = shelbi_app::issue_delete::effect(&self.kanban.input, &id);
                let done = effect.done_line(&id);
                self.spawn_mutation(Mutation::DeleteIssue { project, id }, done, effect.failed_line())
            }
            // The issue popover's `t`: Move to Linear / Make local.
            Effect::Mutate(Mutation::MoveIssueHome { project, id, to }) => {
                let done = shelbi_app::issue_home::done_line(&id, to, self.kanban.input.tracker);
                let failed = shelbi_app::issue_home::failed_line(to);
                self.spawn_mutation(Mutation::MoveIssueHome { project, id, to }, done, failed)
            }
        }
    }

    /// Send `m` to the daemon off the UI thread; the status line reports `done`
    /// or `failed: <why>`.
    fn spawn_mutation(&mut self, m: Mutation, done: impl Into<String>, failed: &'static str) {
        let done = done.into();
        self.spawn_job(move || match run_review_mutation(&m) {
            Ok(()) => done,
            Err(e) => format!("{failed}: {e}"),
        });
    }

    /// Open an `edit:*` target in the user's editor: the run loop hands the
    /// terminal over on its next turn ([`run_editor`]).
    fn open_editor(&mut self, target: &shelbi_app::EditTarget) {
        let Some(project) = self.client.project() else {
            return;
        };
        match shelbi_app::command_model::edit_target_path(project, target) {
            Some(path) => self.pending_editor = Some(path),
            None => self.status = Some("couldn't find that file to edit".to_string()),
        }
    }

    /// Navigate to a view. Native views swap the main area; the orchestrator
    /// "chat" and workspace session views bind a terminal view.
    fn show_view_effect(&mut self, v: View) {
        match v {
            View::Issues
            | View::Changelog
            | View::Docs
            | View::Activity
            | View::Machines
            | View::Jobs
            | View::Reminders => self.show(RowTarget::Native(v)),
            View::Session(name) if name == "orch" => {
                self.show(RowTarget::Session(SessionRef::Orchestrator))
            }
            View::Session(name) => self.show(RowTarget::Session(SessionRef::Workspace(name))),
        }
    }

    /// Toggle Zen Mode. On a first off→on transition the intro overlay shows
    /// first (and performs the toggle on confirm); otherwise the toggle runs off
    /// the UI thread.
    fn toggle_zen(&mut self, project: String) {
        if overlays::should_show_zen_intro(&project) {
            self.overlay = Some(ActiveOverlay::zen_intro(project));
            return;
        }
        self.spawn_quiet_job(move || {
            shelbi_app::zen::report(&project, None, shelbi_app::zen::toggle(&project, None))
        });
    }

    /// Apply the Zen-intro result off the UI thread: persist the "don't show
    /// again" flag, and toggle Zen on confirm. Mirrors the tmux palette's
    /// `apply_zen_intro_result`.
    fn apply_zen_intro(&mut self, project: String, confirmed: bool, dont_show_again: bool) {
        self.spawn_quiet_job(move || {
            let result = shelbi_app::zen::apply_intro(&project, None, confirmed, dont_show_again);
            shelbi_app::zen::report(&project, None, result)
        });
    }

    /// Spawn `f` on a worker thread; its returned string becomes the status line
    /// when it finishes. Blocking commands run here so they never freeze the one
    /// event loop (plan: "commands that can block run off the UI thread").
    fn spawn_job(&mut self, f: impl FnOnce() -> String + Send + 'static) {
        if self.start_job(move || Some(f())) {
            self.status = Some("working…".to_string());
        }
    }

    /// [`Self::spawn_job`] for a job whose success shows nothing (the Zen
    /// toggle: the sidebar's Zen band is its indicator). No "working…" line
    /// while it runs; a `Some` result still becomes the status line.
    fn spawn_quiet_job(&mut self, f: impl FnOnce() -> Option<String> + Send + 'static) {
        self.start_job(f);
    }

    /// Run `f` on a worker thread as the pending job. `false` when the thread
    /// couldn't start.
    fn start_job(&mut self, f: impl FnOnce() -> Option<String> + Send + 'static) -> bool {
        let (tx, rx) = std::sync::mpsc::channel();
        let started = std::thread::Builder::new()
            .name("shelbi-shell-job".into())
            .spawn(move || {
                let _ = tx.send(f());
            })
            .is_ok();
        if started {
            self.job = Some(rx);
        }
        started
    }

    /// Poll a pending off-thread job without blocking. Returns `true` when it
    /// finished (so the caller redraws the status line). A quiet job's `None`
    /// leaves the status line alone and refreshes the sidebar so what the job
    /// changed (the Zen band, the error badge) shows now.
    fn poll_job(&mut self) -> bool {
        let done = match &self.job {
            Some(rx) => match rx.try_recv() {
                Ok(msg) => msg,
                Err(TryRecvError::Empty) => return false,
                Err(TryRecvError::Disconnected) => Some("job stopped unexpectedly".to_string()),
            },
            None => return false,
        };
        self.job = None;
        match done {
            Some(msg) => self.status = Some(msg),
            None => self.request_refresh(),
        }
        true
    }

    // --- review interface (rt-tui-review / rt-tui-review-load-queued) -------

    /// Begin opening the review for `task_id`. First resolves off the UI thread
    /// whether the task is already serving on a slot or still queued
    /// (`rt-tui-review-load-queued`); [`ShellState::on_review_resolved`] then
    /// either builds the interface or raises the slot picker. The main view is
    /// left alone until that lands, so a queued task raises the picker rather
    /// than flashing an empty review.
    /// A click opened a review or workspace row (see `content_on_open`): an
    /// interface already up wants its content now, one still opening once it
    /// is built.
    fn want_content_on_open(&mut self) {
        if self.review_opening.is_some() || self.workspace_opening.is_some() {
            self.content_on_open = true;
            return;
        }
        match &self.main_view {
            MainView::Review(_) => {
                if let Some(r) = self.review.as_mut() {
                    r.want_content();
                }
            }
            MainView::Workspace(_) => {
                if let Some(w) = self.workspace.as_mut() {
                    w.want_content();
                }
            }
            // An idle workspace's session (or anything else) is the main
            // area itself, already focused by `show`.
            _ => {}
        }
    }

    fn begin_review(&mut self, task_id: String) {
        // A click sets it again once this returns (`want_content_on_open`).
        self.content_on_open = false;
        // Already showing this review — no-op.
        if self.review.as_ref().map(|r| r.task_id()) == Some(task_id.as_str())
            && matches!(self.main_view, MainView::Review(_))
        {
            return;
        }
        // A queued issue waiting on a bump (or whose bump failed): say so, and
        // offer to stop it (or pick again), rather than asking for a slot.
        if let Some(note) = self.sidebar_model.as_ref().and_then(|m| m.bump_for(&task_id)) {
            let dialog = shelbi_app::review::bump_dialog(note);
            self.status = None;
            self.overlay = Some(ActiveOverlay::review_bump(task_id, dialog));
            self.client.focus_main();
            self.dirty = true;
            return;
        }
        self.resolve_review(task_id);
    }

    /// Resolve how to open `task_id` off the UI thread: the interface when it's
    /// serving, the slot picker when it's queued.
    fn resolve_review(&mut self, task_id: String) {
        let Some(project) = self.client.project().map(str::to_string) else {
            return;
        };
        self.review_opening = Some(task_id.clone());
        self.status = Some(format!("opening review {task_id}…"));
        let (tx, rx) = std::sync::mpsc::channel();
        self.review_rx = Some(rx);
        let backend = self.review_backend.clone();
        std::thread::Builder::new()
            .name("shelbi-review-open".into())
            .spawn(move || {
                let _ = tx.send(ReviewJobMsg::Resolved(backend.resolve(&project, &task_id)));
            })
            .ok();
    }

    /// Act on a finished review-open resolve: build the interface (serving),
    /// raise the slot picker (queued with free slots), report that every slot is
    /// busy (queued with none free), or surface the error. A resolve for a task
    /// the user is no longer opening is dropped (`rt-tui-review-load-queued`).
    fn on_review_resolved(&mut self, result: Result<ResolvedReview, String>) {
        let Some(task) = self.review_opening.take() else {
            return; // navigated away / superseded — the resolve is stale
        };
        match result {
            Ok(ResolvedReview::Serving(p)) => self.build_review_interface(p),
            Ok(ResolvedReview::Queued { title, slots }) => self.open_review_picker(task, title, slots),
            Ok(ResolvedReview::Result(info)) => self.open_result_card(*info),
            Err(e) => {
                self.review_open_pending = None;
                self.status = Some(format!("review failed: {e}"));
            }
        }
    }

    /// Show a result issue's review: the result card over the main area. It
    /// needs no slot and no Review agent. A decision still running on it holds
    /// its buttons, and one that was refused says why.
    fn open_result_card(&mut self, info: shelbi_app::review::result::ResultInfo) {
        let mut review = shelbi_app::review::result::ResultReview::new(info);
        let task = review.task_id().to_string();
        review.set_deciding(self.decisions.running(&task).is_some());
        if let Some(line) = self.decisions.take_failure(&task) {
            review.set_status(Some(line));
        }
        self.overlay = Some(ActiveOverlay::result_review(review));
        self.review_open_pending = None;
        self.status = None;
        self.client.focus_main();
        self.dirty = true;
    }

    /// The Documentation, with `path` open and the keys on it (a result's
    /// `docs:` link, the palette's docs result).
    fn open_doc_path(&mut self, path: &str) {
        self.show_view_effect(View::Docs);
        if let Some(page) = self.ensure_docs() {
            page.reveal(path);
        }
        self.client.focus_main();
    }

    /// Build the native review interface from resolved params and switch the main
    /// area to it (`rt-tui-review`).
    fn build_review_interface(&mut self, p: ReviewOpenParams) {
        let project = self
            .client
            .project()
            .map(str::to_string)
            .unwrap_or_default();
        self.main_view = MainView::Review(p.task_id.clone());
        self.client.focus_main();
        let setup = self.diff_setup();
        self.review = Some(ReviewInterface::new(
            &project,
            self.connector.clone(),
            p.task_id,
            p.slot,
            p.worktree,
            p.editor_name,
            p.has_review_url,
            p.task.map(|b| *b),
        )
        .with_apps(p.apps)
        .with_diff_setup(setup));
        if std::mem::take(&mut self.content_on_open) {
            if let Some(r) = self.review.as_mut() {
                r.want_content();
            }
        }
        self.sync_review_decision();
        self.reported_main = None; // re-report size for the content view
        self.status = None;
        self.review_open_pending = None;
        self.dirty = true;
    }

    /// Raise the "Load for review" picker for a queued `task` over every review
    /// slot (a free one loads, an occupied one bumps), or the "no review
    /// workspace is configured" report when there are none. Loads nothing until
    /// the user confirms a slot (`rt-tui-review-load-queued`,
    /// `bump-queued-review`).
    fn open_review_picker(&mut self, task: String, title: String, slots: Vec<crate::overlay::review_confirm::Slot>) {
        self.status = None;
        self.review_asked = Some(AskedSlots {
            task: task.clone(),
            title: title.clone(),
            slots: slots.clone(),
        });
        self.overlay = Some(ActiveOverlay::review_confirm(task, title, slots));
        self.client.focus_main();
        self.dirty = true;
    }

    /// Bump a queued `task_id` onto the occupied review `workspace` the picker
    /// chose, off the UI thread (`bump-queued-review`). Pending like a load, so
    /// an at-once swap's `ReviewOpened` opens the interface; a wait drops that
    /// and leaves the sidebar row to show it.
    fn start_review_bump(&mut self, task_id: String, title: String, workspace: String) {
        let Some(project) = self.client.project().map(str::to_string) else {
            return;
        };
        self.review_open_pending = Some(task_id.clone());
        self.status = Some(format!("bumping {task_id} onto {workspace}…"));
        let (tx, rx) = std::sync::mpsc::channel();
        self.review_rx = Some(rx);
        let backend = self.review_backend.clone();
        std::thread::Builder::new()
            .name("shelbi-review-bump".into())
            .spawn(move || {
                let result = backend.bump(&project, &task_id, &workspace);
                let _ = tx.send(ReviewJobMsg::BumpDone {
                    task: task_id,
                    title,
                    slot: workspace,
                    result,
                });
            })
            .ok();
    }

    /// Act on a bump's answer: loaded waits for `ReviewOpened` like a load; a
    /// wait says so (the sidebar row's spinner carries it from here); a failure
    /// says why.
    fn on_review_bump_done(&mut self, task: String, title: String, slot: String, result: Result<shelbi_app::review::Bumped, String>) {
        match result {
            Ok(shelbi_app::review::Bumped::Loaded) => self.status = Some("review loaded; opening…".to_string()),
            Ok(shelbi_app::review::Bumped::Waiting) => {
                if self.review_open_pending.as_deref() == Some(task.as_str()) {
                    self.review_open_pending = None;
                }
                self.status = Some(shelbi_app::view::bump_waiting_message(&slot, &title));
            }
            Err(e) => {
                if self.review_open_pending.as_deref() == Some(task.as_str()) {
                    self.review_open_pending = None;
                }
                self.status = Some(format!("review bump failed: {e}"));
            }
        }
    }

    /// Stop `task_id`'s pending bump (or dismiss its failure), off the UI
    /// thread. Changes nothing else; the sidebar's next read drops the row's
    /// note.
    fn stop_bump(&mut self, task_id: &str) {
        let Some(project) = self.client.project().map(str::to_string) else {
            return;
        };
        let Some(note) = self.sidebar_model.as_ref().and_then(|m| m.bump_for(task_id)).cloned() else {
            return;
        };
        // Drop the note now so the row stops showing it before the next read.
        if let Some(m) = self.sidebar_model.as_mut() {
            m.review_bumps.retain(|b| b.task_id != task_id);
        }
        self.status = note.is_waiting().then(|| format!("stopped waiting for {}", note.workspace));
        self.dirty = true;
        let backend = self.review_backend.clone();
        let task = task_id.to_string();
        std::thread::Builder::new()
            .name("shelbi-review-unbump".into())
            .spawn(move || {
                if let Err(e) = backend.cancel_bump(&project, &task, &note.workspace) {
                    tracing::warn!(task = %task, error = %e, "couldn't stop the review bump");
                }
            })
            .ok();
    }

    /// Load a queued `task_id` onto the free review `workspace` the picker chose,
    /// off the UI thread (`rt-tui-review-load-queued`). Records the task as
    /// pending so the daemon's matching `ReviewOpened` opens the interface.
    fn start_review_load(&mut self, task_id: String, workspace: String) {
        let Some(project) = self.client.project().map(str::to_string) else {
            return;
        };
        self.review_open_pending = Some(task_id.clone());
        self.status = Some(format!("loading {task_id} onto {workspace}…"));
        let (tx, rx) = std::sync::mpsc::channel();
        self.review_rx = Some(rx);
        let backend = self.review_backend.clone();
        let task = task_id.clone();
        std::thread::Builder::new()
            .name("shelbi-review-load".into())
            .spawn(move || {
                let res = backend.load(&project, &task, &workspace);
                let _ = tx.send(ReviewJobMsg::LoadDone(res));
            })
            .ok();
    }

    /// Act on a finished queued-review load. On success the slot is serving and
    /// the daemon's `ReviewOpened` event opens the interface; on failure clear
    /// the pending wait and surface the error (`rt-tui-review-load-queued`).
    fn on_review_load_done(&mut self, result: Result<(), String>) {
        match result {
            Ok(()) => self.status = Some("review loaded; opening…".to_string()),
            Err(e) => {
                self.review_open_pending = None;
                self.status = Some(format!("review load failed: {e}"));
            }
        }
    }

    /// Open the review interface for a slot the daemon just reported serving.
    /// Only the client that loaded `task` opens it; a background `ReviewOpened`
    /// (another client's load, a poller resume) never steals this client's view,
    /// matching the tmux sidebar's no-focus resume (`rt-tui-review-load-queued`).
    fn on_review_opened(&mut self, task: String) {
        if self.review_open_pending.as_deref() == Some(task.as_str()) {
            self.review_open_pending = None;
            self.begin_review(task);
        }
    }

    /// Drain a finished review background job without blocking. Returns `true`
    /// when something changed.
    fn poll_review(&mut self) -> bool {
        let msg = match &self.review_rx {
            Some(rx) => match rx.try_recv() {
                Ok(m) => m,
                Err(TryRecvError::Empty) => return false,
                Err(TryRecvError::Disconnected) => {
                    self.review_rx = None;
                    return false;
                }
            },
            None => return false,
        };
        self.review_rx = None;
        match msg {
            ReviewJobMsg::Resolved(result) => self.on_review_resolved(result),
            ReviewJobMsg::LoadDone(result) => self.on_review_load_done(result),
            ReviewJobMsg::BumpDone {
                task,
                title,
                slot,
                result,
            } => self.on_review_bump_done(task, title, slot, result),
            ReviewJobMsg::ContentReady(result) => {
                if let Some(r) = self.review.as_mut() {
                    r.editor_ready(result);
                    self.reported_main = None;
                }
            }
        }
        true
    }

    /// Carry out one [`ReviewAction`] from the embedded panel. Blocking parts
    /// run off the UI thread and report back through [`ReviewJobMsg`].
    fn apply_review_action(&mut self, action: ReviewAction) {
        let (Some(project), Some(review)) = (
            self.client.project().map(str::to_string),
            self.review.as_ref(),
        ) else {
            return;
        };
        let task = review.task_id().to_string();
        match action {
            ReviewAction::None => {}
            ReviewAction::ShowContent(None) => {
                if let Some(r) = self.review.as_mut() {
                    r.show_chat();
                    self.reported_main = None;
                }
            }
            // View Diff waits for its diff in its own view.
            ReviewAction::ShowContent(Some(shelbi_app::ReviewRole::Diff)) => {
                if let Some(r) = self.review.as_mut() {
                    r.show_diff();
                    self.reported_main = None;
                }
            }
            ReviewAction::ShowContent(Some(role)) => {
                // A terminal editor takes the main area: no toast over it.
                self.toast.dismiss();
                // Ask the daemon to ensure the editor session, then bind it.
                let (tx, rx) = std::sync::mpsc::channel();
                self.review_rx = Some(rx);
                std::thread::Builder::new()
                    .name("shelbi-review-ensure".into())
                    .spawn(move || {
                        let op = shelbi_app::ReviewSessionOp::Ensure { role };
                        let res = shelbi_app::review_session(&project, &task, op, &mut |_, _| {})
                            .map_err(|e| e.to_string());
                        let _ = tx.send(ReviewJobMsg::ContentReady(res));
                    })
                    .ok();
            }
            ReviewAction::Approve => {
                let m = shelbi_app::Mutation::ApproveReview {
                    project,
                    id: task.clone(),
                };
                self.start_decision(task, Decision::Approve, m);
            }
            ReviewAction::Reject => self.ask_reject_reason(task),
            ReviewAction::RejectWith(reason) => {
                if !self.refuse_second_decision(&task) {
                    self.overlay = Some(ActiveOverlay::reject_with(task, &reason));
                }
            }
            ReviewAction::ShowDescription => {
                // Open the board's task-detail popover over the main area. The
                // overlay owns its own copy of the task, so the review content
                // session keeps running underneath (overlay and review are
                // independent fields). Esc / j/k drive the popover while it's up.
                if let Some(tf) = review.task().cloned() {
                    self.overlay = Some(ActiveOverlay::task_description(
                        tf,
                        self.keymaps.clone(),
                        self.display_style,
                    ));
                }
            }
            ReviewAction::OpenApp(shelbi_app::ReviewRole::Editor) => {
                // The app launches off the UI thread; the content view stays.
                let editor = review.editor_name().to_string();
                self.launch_editor_app(editor, move || {
                    shelbi_orchestrator::review_session::open_in_app(&project, &task, shelbi_app::ReviewRole::Editor.into())
                        .map(|_| ())
                        .map_err(|e| e.to_string())
                });
            }
            ReviewAction::OpenApp(role) => {
                // The app launches off the UI thread; the content view stays.
                self.spawn_job(move || {
                    match shelbi_orchestrator::review_session::open_in_app(&project, &task, role.into()) {
                        Ok(note) => note,
                        Err(e) => format!("couldn't open the app: {e}"),
                    }
                });
            }
            ReviewAction::OpenPr => {
                let url = self.review.as_ref().and_then(|r| r.pr_url().map(str::to_string));
                if let Some(url) = url {
                    self.open_url(url);
                }
            }
            ReviewAction::CopyBranch => {
                let branch = self.review.as_ref().and_then(|r| r.branch().map(str::to_string));
                if let Some(branch) = branch {
                    self.copy_branch(&branch);
                }
            }
            ReviewAction::OpenBrowser | ReviewAction::RevealFolder => {
                // Openers run inline (spawn+detach); failures land on the status.
                if let Some(r) = self.review.as_mut() {
                    r.set_status("opening…");
                }
                self.spawn_review_opener(action);
            }
            ReviewAction::Back => {
                // Leave the interface loaded (daemon sessions stay) and return to
                // the normal nav sidebar: drop the review panel, restore the view
                // that was active before the review opened, and put focus back on
                // the sidebar with its selection intact (opening a review never
                // changed the selection). `rt-review-screen-hangs-on-connecting`.
                self.review = None;
                let view = self.client.view().clone();
                self.apply_restored_view(view);
                self.client.focus_sidebar();
                self.dirty = true;
            }
            ReviewAction::Close => self.close_review(&project, &task),
            ReviewAction::OpenFile { path, line } => self.edit_at_line(path, line),
        }
    }

    /// Hand the terminal to the user's editor at this line.
    fn edit_at_line(&mut self, path: PathBuf, line: Option<u32>) {
        self.pending_editor = Some(path);
        self.pending_editor_line = line;
        self.dirty = true;
    }

    /// Open the browser / reveal the folder for the current review, off-thread.
    fn spawn_review_opener(&mut self, action: ReviewAction) {
        let (Some(project), Some(review)) = (
            self.client.project().map(str::to_string),
            self.review.as_ref(),
        ) else {
            return;
        };
        let task = review.task_id().to_string();
        self.spawn_job(move || match action {
            ReviewAction::OpenBrowser => match review::open_browser(&project, &task) {
                Ok(()) => "opened browser".to_string(),
                Err(e) => format!("open browser failed: {e}"),
            },
            ReviewAction::RevealFolder => match review::reveal_folder(&project, &task) {
                Ok(()) => "revealed folder".to_string(),
                Err(e) => format!("reveal failed: {e}"),
            },
            _ => String::new(),
        });
    }

    /// Close the review: ask the daemon to end the editor/diff/server sessions
    /// (freeing the port), drop the interface, and return to the orchestrator.
    fn close_review(&mut self, project: &str, task: &str) {
        // The teardown is deliberate — don't let the content supervisor restart
        // the sessions the Close op is about to end.
        if let Some(r) = self.review.as_mut() {
            r.note_deliberate_close();
        }
        let project = project.to_string();
        let task = task.to_string();
        self.spawn_job(move || {
            let op = shelbi_app::ReviewSessionOp::Close;
            match shelbi_app::review_session(&project, &task, op, &mut |_, _| {}) {
                Ok(()) => "review closed".to_string(),
                Err(e) => format!("review close failed: {e}"),
            }
        });
        self.review = None;
        self.show(RowTarget::Session(SessionRef::Orchestrator));
    }

    /// Simulators…' Stop. Marking one here is quick; its host lets the device
    /// go by itself. One on another machine is asked of it through its relay,
    /// off the UI thread: the answer comes back as a toast
    /// ([`Self::poll_toast`]).
    fn stop_simulator(&mut self, sim: shelbi_app::sim_remote::SimRef) {
        use shelbi_app::toast::Toast;
        let name = sim.name();
        let Some(machine) = sim.on.machine.clone() else {
            self.status = Some(match shelbi_orchestrator::simulators::stop(&sim.id) {
                Ok(()) => format!("Stopping {name}."),
                Err(e) => format!("Couldn't stop {name}: {e}"),
            });
            return;
        };
        self.status = Some(format!("Asking {machine} to stop {}\u{2026}", sim.id));
        self.dirty = true;
        let tx = self.toast_tx.clone();
        let said = name.clone();
        let spawned = std::thread::Builder::new().name("shelbi-sim-stop".into()).spawn(move || {
            use shelbi_app::sim_remote::{SimReply, SimRequest, UNKNOWN_REQUEST};
            let stop = SimRequest::Stop { id: sim.id.clone() };
            let stopped = match shelbi_orchestrator::sim_far::ask(&sim.on.project, &machine, &stop) {
                Ok(SimReply::Done) => Ok(()),
                Ok(SimReply::Failed { message }) | Err(message) => Err(message),
                Ok(_) => Err(UNKNOWN_REQUEST.to_string()),
            };
            let _ = tx.send(match stopped {
                Ok(()) => Toast::info(format!("Stopping {said}.")),
                Err(e) => Toast::error(format!("Couldn't stop {said}: {e}")),
            });
        });
        if let Err(e) = spawned {
            self.status = Some(format!("Couldn't stop {name}: {e}"));
        }
    }

    /// Send a review decision to the daemon off the UI thread. A review being
    /// decided on leaves the main area at once for the view it was opened over:
    /// nothing is left to do on it. Its sessions stay until the decision lands,
    /// so a refused one can reopen where it was. Meanwhile the status line and
    /// the review's row carry the news ([`Self::decisions`]).
    fn start_decision(&mut self, task: String, decision: Decision, m: Mutation) {
        if self.refuse_second_decision(&task) {
            return;
        }
        let Some(project) = self.client.project().map(str::to_string) else {
            return;
        };
        self.decisions.begin(&task, decision);
        if self.review.as_ref().map(|r| r.task_id()) == Some(task.as_str()) {
            self.leave_ended_review();
        }
        self.status = Some(decision.working(&task));
        self.dirty = true;
        let tx = self.decision_tx.clone();
        let backend = self.review_backend.clone();
        let (id, name) = (task.clone(), format!("shelbi-review-{decision:?}"));
        let spawned = std::thread::Builder::new().name(name).spawn(move || {
            let result = backend.decide(&m);
            let _ = tx.send(DecisionReply {
                project,
                task: id,
                decision,
                result,
            });
        });
        if let Err(e) = spawned {
            self.decision_refused(&task, decision, &e.to_string());
        }
    }

    /// Whether a decision is already running on review `task`, in which case
    /// it takes no other: say so.
    fn refuse_second_decision(&mut self, task: &str) -> bool {
        let running = self.decisions.running(task).is_some();
        if running {
            self.status = Some(format!("{task} already has a decision running."));
            self.dirty = true;
        }
        running
    }

    /// Drop the open review (its daemon sessions stay) and return to the view
    /// it was opened over, the sidebar holding the keys, as Back does.
    fn leave_ended_review(&mut self) {
        let slot = self.review.take().map(|r| r.slot().to_string());
        let workspaces = self.sidebar_model.as_ref().map_or(&[][..], |m| m.workspaces.as_slice());
        let view = shelbi_app::review::ended_review_return(self.client.view().clone(), slot.as_deref(), workspaces);
        self.client.set_view(view.clone());
        self.apply_restored_view(view);
        self.client.focus_sidebar();
        self.dirty = true;
    }

    /// Apply the daemon's answers to the decisions in flight. Returns whether
    /// there were any.
    fn poll_decisions(&mut self) -> bool {
        let replies: Vec<DecisionReply> = self.decision_rx.try_iter().collect();
        let any = !replies.is_empty();
        for reply in replies {
            self.on_decision_reply(reply);
        }
        any
    }

    fn on_decision_reply(&mut self, reply: DecisionReply) {
        let DecisionReply {
            project,
            task,
            decision,
            result,
        } = reply;
        if let Some(reason) = self.reject_reasons.remove(&task).filter(|_| result.is_ok()) {
            mark_reject_sent(project.clone(), task.clone(), reason);
        }
        match result {
            // The shell switched projects meanwhile: only the sessions are left
            // to see to.
            Ok(()) if self.client.project() != Some(project.as_str()) => self.close_review_sessions(project, task),
            Ok(()) => {
                if self.decisions.landed(&task).is_some() {
                    // Opened again while the decision ran: it goes now.
                    if self.review.as_ref().map(|r| r.task_id()) == Some(task.as_str()) {
                        if let Some(r) = self.review.as_mut() {
                            r.note_deliberate_close();
                        }
                        self.leave_ended_review();
                    }
                    self.close_review_sessions(project, task.clone());
                    self.status = Some(decision.done(&task));
                }
            }
            Err(e) => self.decision_refused(&task, decision, &e),
        }
        self.request_refresh();
    }

    /// Ask the daemon to end review `task`'s content sessions, off the UI thread.
    fn close_review_sessions(&self, project: String, task: String) {
        let backend = self.review_backend.clone();
        let close = move || {
            if let Err(e) = backend.close(&project, &task) {
                tracing::warn!(task = %task, error = %e, "couldn't close the review's sessions");
            }
        };
        if let Err(e) = std::thread::Builder::new().name("shelbi-review-close".into()).spawn(close) {
            tracing::warn!(error = %e, "couldn't start the review's close");
        }
    }

    /// The daemon refused decision `decision` on review `task`: its panel says
    /// so if it's open again, otherwise the status line does, and the panel
    /// will once its row opens it (it stays loaded on its slot).
    fn decision_refused(&mut self, task: &str, decision: Decision, error: &str) {
        self.decisions.failed(task, error);
        if self.review.as_ref().map(|r| r.task_id()) == Some(task) {
            self.sync_review_decision();
        } else {
            let line = decision.failed_on(task, error);
            self.status = Some(format!("{line} (open its review to try again)"));
        }
        self.dirty = true;
    }

    /// Bring the open review's panel in line with its decision: the merge gate
    /// while one runs, and the failure one left.
    fn sync_review_decision(&mut self) {
        let Some(task) = self.review.as_ref().map(|r| r.task_id().to_string()) else {
            return;
        };
        let merging = self.decisions.running(&task).is_some();
        let failure = self.decisions.take_failure(&task);
        if let Some(r) = self.review.as_mut() {
            r.set_merging(merging);
            if let Some(line) = failure {
                r.set_status(line);
            }
        }
    }

    /// Open the reject prompt on `task`, starting from the comments still unsent
    /// on it. A read of one small local file; if it fails the prompt starts
    /// empty, since not being able to read comments mustn't stop a reject.
    fn ask_reject_reason(&mut self, task: String) {
        if self.refuse_second_decision(&task) {
            return;
        }
        let comments = self
            .client
            .project()
            .and_then(|project| shelbi_app::diff::comment_access(project, &task, None).reject_reason().ok().flatten());
        self.overlay = Some(match comments {
            Some(reason) => ActiveOverlay::reject_with(task, &reason),
            None => ActiveOverlay::reject_reason(task),
        });
    }

    /// Submit a reject-with-reason (from the reject overlay).
    fn submit_reject(&mut self, task_id: String, reason: String) {
        let Some(project) = self.client.project().map(str::to_string) else {
            return;
        };
        self.reject_reasons.insert(task_id.clone(), reason.clone());
        let m = Mutation::RejectReview {
            project,
            id: task_id.clone(),
            reason,
        };
        self.start_decision(task_id, Decision::Reject, m);
    }

    // --- layout events (rt-daemon-layout-split, driven natively) -----------

    /// Drain pushed layout events and the in-process change bus, applying each.
    /// Also reconciles the open review against durable state so a `ReviewClosed`
    /// missed while detached (or any stale review view) is dropped — the
    /// close-reconcile the tmux path never needed (`rt-tui-review`).
    fn poll_layout_events(&mut self) -> bool {
        let mut events = Vec::new();
        if let Some(rx) = self.workers.as_ref().map(|w| &w.layout_rx) {
            // Drain until Empty or Disconnected (the subscriber thread only
            // disconnects on bundle drop; a switch replaces the whole bundle, so
            // there is no stale receiver to null out here).
            while let Ok(ev) = rx.try_recv() {
                events.push(ev);
            }
        }
        let project = self.client.project().map(str::to_string);
        if let (Some(bus), Some(project)) = (self.layout_bus.as_ref(), project.as_ref()) {
            while let Some(change) = bus.try_recv() {
                if change.project() == *project {
                    if let Some(ev) = change.layout() {
                        events.push(ev.clone());
                    }
                }
            }
        }
        let had = !events.is_empty();
        for ev in events {
            self.apply_layout_event(ev);
        }
        // Kick off a close-reconcile so a review whose task has left the review
        // column is dropped even if its ReviewClosed event was missed while this
        // client was detached. Throttled (after any real layout event, else at
        // most ~1 Hz) and run off the UI thread, so a slow (remote) board read
        // never blocks the loop. Only while a review is actually open.
        if (had || self.last_review_reconcile.elapsed() >= Duration::from_secs(1))
            && self.reconcile_rx.is_none()
        {
            self.spawn_review_reconcile();
        }
        had
    }

    /// Start an off-thread board read that reports whether the open review's
    /// task is still in the review column (the close-reconcile source).
    fn spawn_review_reconcile(&mut self) {
        let MainView::Review(task) = &self.main_view else {
            return;
        };
        let task = task.clone();
        let Some(project) = self.client.project().map(str::to_string) else {
            return;
        };
        self.last_review_reconcile = Instant::now();
        let (tx, rx) = std::sync::mpsc::channel();
        if std::thread::Builder::new()
            .name("shelbi-review-reconcile".into())
            .spawn(move || {
                let still = review_task_still_open(&project, &task);
                let _ = tx.send((task, still));
            })
            .is_ok()
        {
            self.reconcile_rx = Some(rx);
        }
    }

    /// Apply a finished close-reconcile read. Returns `true` if it dropped a
    /// stale review view.
    fn poll_review_reconcile(&mut self) -> bool {
        let (task, still_open) = match &self.reconcile_rx {
            Some(rx) => match rx.try_recv() {
                Ok(v) => v,
                Err(TryRecvError::Empty) => return false,
                Err(TryRecvError::Disconnected) => {
                    self.reconcile_rx = None;
                    return false;
                }
            },
            None => return false,
        };
        self.reconcile_rx = None;
        if !still_open && self.showing_review(&task) {
            self.review = None;
            self.status = Some(format!("review {task} closed"));
            self.show(RowTarget::Session(SessionRef::Orchestrator));
            return true;
        }
        false
    }

    fn apply_layout_event(&mut self, ev: shelbi_state::LayoutEvent) {
        use shelbi_state::LayoutEvent::*;
        match ev {
            ReviewClosed { task, .. } => {
                // If we're showing that review, drop it and return to chat. The
                // daemon already freed the slot; no client teardown needed.
                if self.showing_review(&task) {
                    self.review = None;
                    self.status = Some(format!("review {task} closed"));
                    self.show(RowTarget::Session(SessionRef::Orchestrator));
                }
            }
            // A slot this client loaded for review (`rt-tui-review-load-queued`)
            // is now serving: open the native interface. Only the initiating
            // client reacts (see `on_review_opened`), so a sibling's load or a
            // poller resume never steals this client's view.
            ReviewOpened { task, .. } => self.on_review_opened(task),
            // AgentRecovered: the content view reconnects on its own; a refresh
            // keeps the sidebar current. OrchestratorRestarted likewise needs
            // nothing here (the main session reconnects).
            ReviewAgentRecovered { .. } | OrchestratorRestarted => {}
        }
    }

    /// Whether the main area is currently showing the review for `task`.
    fn showing_review(&self, task: &str) -> bool {
        matches!(&self.main_view, MainView::Review(id) if id == task)
            && self.review.as_ref().map(|r| r.task_id()) == Some(task)
    }

    // -- workspace sidebar (the workspace-sidebar task) ---------------------

    /// Whether the dev workspace `name` currently has a running task, per the
    /// cached sidebar model (the same `current_task` signal the sidebar shows an
    /// agent badge for). Decides whether opening the row swaps in the workspace
    /// sidebar or keeps the nav sidebar with the idle placeholder.
    fn workspace_has_task(&self, name: &str) -> bool {
        self.sidebar_model
            .as_ref()
            .map(|m| {
                m.workspaces
                    .iter()
                    .any(|w| w.name == name && w.current_task.is_some())
            })
            .unwrap_or(false)
    }

    /// Begin opening the workspace sidebar for `name`: resolve its panel inputs
    /// (worktree, editor, in-progress task) off the UI thread, then build the
    /// interface when the resolve lands. Mirrors [`begin_review`](Self::begin_review).
    fn begin_workspace(&mut self, name: String) {
        // A click sets it again once this returns (`want_content_on_open`).
        self.content_on_open = false;
        if self.workspace.as_ref().map(|w| w.workspace()) == Some(name.as_str())
            && matches!(self.main_view, MainView::Workspace(_))
        {
            return;
        }
        let Some(project) = self.client.project().map(str::to_string) else {
            return;
        };
        self.workspace_opening = Some(name.clone());
        self.status = Some(format!("opening workspace {name}…"));
        let (tx, rx) = std::sync::mpsc::channel();
        self.workspace_rx = Some(rx);
        std::thread::Builder::new()
            .name("shelbi-workspace-open".into())
            .spawn(move || {
                // Any machine: a remote workspace's agent, diff and editor run
                // there and attach through its relay.
                let res = shelbi_orchestrator::workspace_session::workspace_details(
                    &project, &name,
                )
                .map(|info| WorkspaceOpenParams {
                    workspace: name.clone(),
                    remote_address: info.remote_address,
                    worktree: info.worktree,
                    editor_name: info.editor_name,
                    apps: info.apps,
                    task: info.task,
                    branch: info.branch,
                })
                .map_err(|e| e.to_string());
                let _ = tx.send(WorkspaceJobMsg::Opened(res));
            })
            .ok();
    }

    /// Drain the workspace background channel: build the interface on a resolve,
    /// or bind the ensured content session.
    fn poll_workspace(&mut self) -> bool {
        let msg = match &self.workspace_rx {
            Some(rx) => match rx.try_recv() {
                Ok(m) => m,
                Err(TryRecvError::Empty) => return false,
                Err(TryRecvError::Disconnected) => {
                    self.workspace_rx = None;
                    return false;
                }
            },
            None => return false,
        };
        self.workspace_rx = None;
        match msg {
            WorkspaceJobMsg::Opened(res) => self.on_workspace_opened(res),
            WorkspaceJobMsg::ContentReady(role, Ok(())) => {
                if let Some(w) = self.workspace.as_mut() {
                    w.show_role(role);
                    self.reported_main = None;
                }
            }
            WorkspaceJobMsg::ContentReady(_role, Err(e)) => {
                if let Some(w) = self.workspace.as_mut() {
                    w.show_agent();
                    w.set_status(format!("couldn't open view: {e}"));
                }
            }
        }
        true
    }

    /// Act on a finished workspace-open resolve. A resolve for a workspace the
    /// user is no longer opening is dropped.
    fn on_workspace_opened(&mut self, res: Result<WorkspaceOpenParams, String>) {
        if self.workspace_opening.take().is_none() {
            return; // navigated away / superseded
        }
        match res {
            Ok(p) => self.build_workspace_interface(p),
            Err(e) => self.status = Some(format!("workspace failed: {e}")),
        }
    }

    /// Build the native workspace interface from resolved params and switch the
    /// main area to it.
    fn build_workspace_interface(&mut self, p: WorkspaceOpenParams) {
        let project = self
            .client
            .project()
            .map(str::to_string)
            .unwrap_or_default();
        let task = p.task.map(|b| *b);
        let agent_name = task
            .as_ref()
            .map(agent_display_name)
            .unwrap_or_else(|| "Agent".to_string());
        let status = task
            .as_ref()
            .map(|t| status_for_column(&t.task.column))
            .unwrap_or_else(default_ws_status);
        self.main_view = MainView::Workspace(p.workspace.clone());
        self.client.focus_main();
        let setup = self.diff_setup();
        self.workspace = Some(WorkspaceInterface::new(
            &project,
            self.connector.clone(),
            p.workspace,
            p.worktree,
            p.editor_name,
            agent_name,
            status,
            task,
        )
        .with_apps(p.apps)
        .with_diff_setup(setup)
        .with_remote_address(p.remote_address)
        .with_branch(p.branch));
        if std::mem::take(&mut self.content_on_open) {
            if let Some(w) = self.workspace.as_mut() {
                w.want_content();
            }
        }
        self.reported_main = None;
        self.status = None;
        self.dirty = true;
    }

    /// Carry out one [`WorkspaceAction`] from the embedded panel. Blocking parts
    /// run off the UI thread.
    fn apply_workspace_action(&mut self, action: WorkspaceAction) {
        let (Some(project), Some(ws)) = (
            self.client.project().map(str::to_string),
            self.workspace.as_ref(),
        ) else {
            return;
        };
        let name = ws.workspace().to_string();
        match action {
            WorkspaceAction::None => {}
            WorkspaceAction::ShowContent(None) => {
                if let Some(w) = self.workspace.as_mut() {
                    w.show_agent();
                    self.reported_main = None;
                }
            }
            WorkspaceAction::ShowContent(Some(shelbi_app::ReviewRole::Diff)) if ws.builtin_diff() => {
                if let Some(w) = self.workspace.as_mut() {
                    w.show_builtin_diff();
                    self.reported_main = None;
                }
            }
            WorkspaceAction::ShowContent(Some(role)) => {
                // A terminal editor (or diff) takes the main area: no toast
                // over it.
                self.toast.dismiss();
                // Ask the daemon to ensure the editor/diff session, then bind it.
                let (tx, rx) = std::sync::mpsc::channel();
                self.workspace_rx = Some(rx);
                let name = name.clone();
                std::thread::Builder::new()
                    .name("shelbi-workspace-ensure".into())
                    .spawn(move || {
                        let op = shelbi_app::WorkspaceSessionOp::Ensure { role };
                        let res = shelbi_app::workspace_session(&project, &name, op, &mut |_, _| {})
                            .map_err(|e| e.to_string());
                        let _ = tx.send(WorkspaceJobMsg::ContentReady(role, res));
                    })
                    .ok();
            }
            WorkspaceAction::OpenApp(shelbi_app::ReviewRole::Editor) => {
                // The app launches off the UI thread; the content view stays.
                let editor = ws.editor_name().to_string();
                self.launch_editor_app(editor, move || {
                    shelbi_orchestrator::workspace_session::open_in_app(&project, &name, shelbi_app::ReviewRole::Editor.into())
                        .map(|_| ())
                        .map_err(|e| e.to_string())
                });
            }
            WorkspaceAction::OpenApp(role) => {
                // The app launches off the UI thread; the content view stays.
                self.spawn_job(move || {
                    match shelbi_orchestrator::workspace_session::open_in_app(&project, &name, role.into()) {
                        Ok(note) => note,
                        Err(e) => format!("couldn't open the app: {e}"),
                    }
                });
            }
            WorkspaceAction::CopyBranch => {
                if let Some(branch) = ws.branch().map(str::to_string) {
                    self.copy_branch(&branch);
                }
            }
            WorkspaceAction::OpenPr => {
                if let Some(url) = ws.pr_url().map(str::to_string) {
                    self.open_url(url);
                }
            }
            WorkspaceAction::RevealFolder => {
                // A remote worktree has no local folder: copy its `host:path`.
                if let Some(address) = ws.remote_address().map(str::to_string) {
                    copy_to_clipboard(&address);
                    if let Some(w) = self.workspace.as_mut() {
                        w.set_status(format!("copied {address}"));
                    }
                    return;
                }
                if let Some(w) = self.workspace.as_mut() {
                    w.set_status("opening…");
                }
                self.spawn_workspace_reveal(name);
            }
            WorkspaceAction::ShowDescription => {
                if let Some(tf) = ws.task().cloned() {
                    self.overlay = Some(ActiveOverlay::task_description(
                        tf,
                        self.keymaps.clone(),
                        self.display_style,
                    ));
                }
            }
            WorkspaceAction::Back => {
                // Leave the content sessions loaded and return to the nav sidebar,
                // restoring the view active before the workspace opened.
                self.workspace = None;
                let view = self.client.view().clone();
                self.apply_restored_view(view);
                self.client.focus_sidebar();
                self.dirty = true;
            }
            WorkspaceAction::Close => self.close_workspace(&project, &name),
            WorkspaceAction::OpenFile { path, line } => self.edit_at_line(path, line),
        }
    }

    /// Reveal the workspace worktree folder, off the UI thread.
    fn spawn_workspace_reveal(&mut self, workspace: String) {
        let Some(project) = self.client.project().map(str::to_string) else {
            return;
        };
        self.spawn_job(move || match workspace::reveal_folder(&project, &workspace) {
            Ok(()) => "revealed folder".to_string(),
            Err(e) => format!("reveal failed: {e}"),
        });
    }

    /// Close the workspace sidebar: ask the daemon to end the editor/diff
    /// sessions, drop the interface, and return to the nav sidebar.
    fn close_workspace(&mut self, project: &str, workspace: &str) {
        // Deliberate teardown — the content supervisor must not restart the
        // sessions the Close op ends.
        if let Some(w) = self.workspace.as_mut() {
            w.note_deliberate_close();
        }
        let project = project.to_string();
        let workspace = workspace.to_string();
        self.spawn_job(move || {
            let op = shelbi_app::WorkspaceSessionOp::Close;
            match shelbi_app::workspace_session(&project, &workspace, op, &mut |_, _| {}) {
                Ok(()) => "workspace view closed".to_string(),
                Err(e) => format!("workspace close failed: {e}"),
            }
        });
        self.workspace = None;
        let view = self.client.view().clone();
        self.apply_restored_view(view);
        self.client.focus_sidebar();
        self.dirty = true;
    }

    fn handle_sidebar_key(&mut self, k: KeyEvent) {
        // The Documentation's tree, standing in the nav's place, takes the keys.
        if self.docs_tree_shown() {
            if let Some(page) = self.docs.as_mut() {
                let step = page.handle_tree_key(k);
                self.apply_docs_step(step);
            }
            return;
        }
        // The sidebar keymap's open-Settings key (`,` by default).
        let open_settings = crate::keymap::chord_from_event(k)
            .and_then(|c| self.keymaps.sidebar.dispatch(c))
            == Some(SidebarAction::OpenSettings);
        if open_settings {
            self.open_settings();
            return;
        }
        let count = self
            .sidebar_view()
            .map(|v| v.selectable_count())
            .unwrap_or(0);
        match k.code {
            // Arrow keys and Vim j/k move the selection only — they never open
            // the row or move focus to the main area (the main view stays put;
            // it changes only on open, below).
            KeyCode::Up | KeyCode::Char('k') => self.client.select_up(),
            KeyCode::Down | KeyCode::Tab | KeyCode::Char('j') => self.client.select_down(count),
            KeyCode::BackTab => self.client.select_up(),
            // Space or Enter opens the selected row and moves focus to the main
            // area (`activate_selection` → `show`, which focuses main for every
            // row type).
            KeyCode::Enter | KeyCode::Char(' ') => self.activate_selection(),
            // `q` closes the UI (the default quit): agents keep running and a
            // reopen reattaches. Quit-project / quit-Shelbi are the palette's
            // (Phase 4d) job, routed through [`ShellState::quit`].
            KeyCode::Char('q') => self.quit(QuitAction::CloseUi),
            _ => {}
        }
        self.dirty = true;
    }

    fn handle_main_key(&mut self, k: KeyEvent) {
        // The review interface owns the main area when it is open: keys drive
        // the panel or forward to its content view (rt-tui-review).
        if matches!(self.main_view, MainView::Review(_)) {
            if let Some(r) = self.review.as_mut() {
                let action = r.handle_key(k);
                self.apply_review_action(action);
                self.dirty = true;
            }
            return;
        }
        // The workspace interface owns the main area when it is open (the
        // workspace-sidebar task).
        if matches!(self.main_view, MainView::Workspace(_)) {
            if let Some(w) = self.workspace.as_mut() {
                let action = w.handle_key(k);
                self.apply_workspace_action(action);
                self.dirty = true;
            }
            return;
        }
        // A native view handles its own keys (board nav / moves / popover /
        // dropdowns, activity scroll / filters, machines nav / open). The session
        // path below is only for a terminal view. (The palette-open chord is
        // handled upstream in `handle_key`, before we get here.)
        match &self.main_view {
            MainView::Native(View::Issues) => {
                self.handle_issues_key(k);
                self.dirty = true;
                return;
            }
            MainView::Native(View::Activity) => {
                self.handle_activity_key(k);
                self.dirty = true;
                return;
            }
            MainView::Native(View::Machines) => {
                self.handle_machines_key(k);
                self.dirty = true;
                return;
            }
            MainView::Native(View::Jobs) => {
                self.handle_jobs_key(k);
                self.dirty = true;
                return;
            }
            MainView::Native(View::Reminders) => {
                self.handle_reminders_key(k);
                self.dirty = true;
                return;
            }
            MainView::Native(View::Changelog) => {
                let step = self.changelog.handle_key(k);
                self.apply_changelog_step(step);
                self.dirty = true;
                return;
            }
            MainView::Native(View::Docs) => {
                if let Some(page) = self.ensure_docs() {
                    let step = page.handle_doc_key(k);
                    self.apply_docs_step(step);
                }
                self.dirty = true;
                return;
            }
            _ => {}
        }
        // The onboarding stands in for the orchestrator's terminal: it takes
        // the main area's keys, and none reaches a session.
        if self.onboarding_shown() {
            if let Some(page) = self.onboarding.as_mut() {
                let action = page.handle_key(k);
                self.apply_onboarding_action(action);
            }
            return;
        }

        // Cmd+C / Ctrl+Shift+C copies the current selection to the clipboard
        // and is consumed here — never forwarded — so no stray `c` / Ctrl+C
        // reaches the agent. With no selection it is a harmless no-op (we still
        // swallow it rather than risk sending an interrupt).
        if terminal_view::is_copy_key(&k) {
            if let Some(text) = self.sessions.live_pane_mut().and_then(|p| p.selection_copy()) {
                copy_to_clipboard(&text);
            }
            self.dirty = true;
            return;
        }

        // Esc turns down a program waiting to read the clipboard.
        if k.code == KeyCode::Esc && k.modifiers.is_empty() && self.sessions.deny_clipboard() {
            self.dirty = true;
            return;
        }
        // A scrollback search prompt captures typing.
        if let Some(mut buf) = self.search_input.take() {
            match k.code {
                KeyCode::Esc => {
                    if let Some(p) = self.sessions.live_pane_mut() {
                        p.clear_search();
                    }
                }
                KeyCode::Enter => {
                    if let Some(p) = self.sessions.live_pane_mut() {
                        p.search(&buf);
                    }
                }
                KeyCode::Backspace => {
                    buf.pop();
                    self.search_input = Some(buf);
                }
                KeyCode::Char(c) => {
                    buf.push(c);
                    self.search_input = Some(buf);
                }
                _ => self.search_input = Some(buf),
            }
            self.dirty = true;
            return;
        }

        // In scrollback, Shelbi owns navigation/search keys.
        let in_scrollback = self
            .sessions
            .live_pane_mut()
            .map(|p| p.in_scrollback())
            .unwrap_or(false);
        if in_scrollback && self.handle_scrollback_key(&k) {
            self.dirty = true;
            return;
        }

        // Shift+PageUp enters scrollback even from the live bottom.
        if k.code == KeyCode::PageUp && k.modifiers.contains(KeyModifiers::SHIFT) {
            if let Some(p) = self.sessions.live_pane_mut() {
                p.scroll_up(p_page());
                self.dirty = true;
                return;
            }
        }

        // Otherwise the key goes to the agent.
        if let Some(p) = self.sessions.live_pane_mut() {
            if let Some(bytes) = p.encode_key(&k) {
                self.sessions.send_input(&bytes);
                self.dirty = true;
            }
        }
    }

    /// Returns `true` if the key was consumed as a scrollback/search command.
    fn handle_scrollback_key(&mut self, k: &KeyEvent) -> bool {
        let Some(p) = self.sessions.live_pane_mut() else {
            return false;
        };
        match k.code {
            KeyCode::Up => p.scroll_up(1),
            KeyCode::Down => p.scroll_down(1),
            KeyCode::PageUp => p.scroll_up(p_page()),
            KeyCode::PageDown => p.scroll_down(p_page()),
            KeyCode::Char('/') => {
                self.search_input = Some(String::new());
            }
            KeyCode::Char('n') => p.search_older(),
            KeyCode::Char('N') => p.search_newer(),
            KeyCode::Esc => {
                p.clear_search();
                p.scroll_to_bottom();
            }
            _ => return false,
        }
        true
    }

    // --- native view key routing -------------------------------------------

    /// Route a key to the embedded issues board (same handler the standalone
    /// `__tasks` process uses, so columns/keys/card actions are identical). The
    /// board's own quit/palette chords are neutralized: the shell owns quit, and
    /// Ctrl+Space is the way back to the sidebar.
    fn handle_issues_key(&mut self, k: KeyEvent) {
        use crate::handlers::kanban::Outcome;
        match crate::handlers::kanban::handle_kanban_key(&mut self.kanban, k, &self.keymaps) {
            // In one process there's no board process to quit, and the palette is
            // a later phase; both are no-ops here.
            Outcome::Quit | Outcome::OpenPalette | Outcome::Continue => {}
            // `n`: New task, as the palette's New Issue.
            Outcome::NewIssue => self.run_command(CommandKind::NewIssue),
        }
        // The popover's Move to Linear / Make local.
        if let Some(kind) = self.kanban.take_command() {
            self.run_command(kind);
        }
        self.open_board_url();
    }

    /// The board asked for a page (its popover's pull request).
    fn open_board_url(&mut self) {
        if let Some(url) = self.kanban.take_open_url() {
            self.open_url(url);
        }
    }

    /// Route a key to the embedded activity feed. Quit is neutralized (the shell
    /// owns quit); the feed's scroll/filter/zen chords work as in the standalone.
    fn handle_activity_key(&mut self, k: KeyEvent) {
        crate::handlers::activity::handle_activity_key(&mut self.activity, k, &self.keymaps);
        self.activity.should_quit = false;
    }

    /// Route a key to the embedded machines view. Unlike the standalone process
    /// (which focuses the workspace in a tmux pane), Enter here opens the
    /// workspace's session in the terminal view.
    fn handle_jobs_key(&mut self, k: KeyEvent) {
        // Global quit/palette chords are swallowed (the shell owns them).
        let chord = crate::keymap::chord_from_event(k);
        if chord.and_then(|c| self.keymaps.global.dispatch(c)).is_some() {
            return;
        }
        let project = self.client.project().map(str::to_string);
        // With the sheet open, it follows the selection to the next job.
        let follow = |jobs: &mut crate::jobs::JobsPage| {
            if let Some(project) = &project {
                jobs.follow_selection(project);
            }
        };
        match k.code {
            KeyCode::Up | KeyCode::Char('k') => {
                self.jobs.nav_up();
                follow(&mut self.jobs);
            }
            KeyCode::Down | KeyCode::Char('j') => {
                self.jobs.nav_down();
                follow(&mut self.jobs);
            }
            KeyCode::Home | KeyCode::Char('g') => {
                self.jobs.nav_first();
                follow(&mut self.jobs);
            }
            KeyCode::End | KeyCode::Char('G') => {
                self.jobs.nav_last();
                follow(&mut self.jobs);
            }
            KeyCode::Enter => {
                if let Some(project) = self.client.project().map(str::to_string) {
                    self.jobs.open_sheet(&project);
                }
            }
            KeyCode::Esc if self.jobs.sheet_open() => self.jobs.close_sheet(),
            KeyCode::Char('c') => {
                if let (Some(project), Some(id)) =
                    (self.client.project().map(str::to_string), self.jobs.take_cancel())
                {
                    // `shelbi job cancel`, off the UI thread: the row moves
                    // under Finished on the next refresh.
                    std::thread::spawn(move || {
                        if let Err(e) = shelbi_orchestrator::awareness::cancel_job(&project, &id) {
                            tracing::warn!(project, job = %id, error = %e, "canceling the job failed");
                        }
                    });
                }
            }
            _ => {}
        }
    }

    /// The Reminders screen's keys: select (the open sheet follows), Enter
    /// opens the sheet, Esc closes it, `c` cancels the sheet's pending
    /// reminder.
    fn handle_reminders_key(&mut self, k: KeyEvent) {
        // Global quit/palette chords are swallowed (the shell owns them).
        let chord = crate::keymap::chord_from_event(k);
        if chord.and_then(|c| self.keymaps.global.dispatch(c)).is_some() {
            return;
        }
        match k.code {
            // With the sheet open, it follows the selection to the next
            // reminder.
            KeyCode::Up | KeyCode::Char('k') => {
                self.reminders.nav_up();
                self.reminders.follow_selection();
            }
            KeyCode::Down | KeyCode::Char('j') => {
                self.reminders.nav_down();
                self.reminders.follow_selection();
            }
            KeyCode::Home | KeyCode::Char('g') => {
                self.reminders.nav_first();
                self.reminders.follow_selection();
            }
            KeyCode::End | KeyCode::Char('G') => {
                self.reminders.nav_last();
                self.reminders.follow_selection();
            }
            KeyCode::Enter => self.reminders.open_sheet(),
            KeyCode::Esc if self.reminders.sheet_open() => self.reminders.close_sheet(),
            KeyCode::Char('c') => {
                if let (Some(project), Some(id)) =
                    (self.client.project().map(str::to_string), self.reminders.take_cancel())
                {
                    // `shelbi remind cancel`, off the UI thread: the row
                    // goes on the next refresh, and its sheet with it.
                    std::thread::spawn(move || {
                        if let Err(e) = shelbi_app::reminders::cancel_local(&project, &id) {
                            tracing::warn!(project, reminder = %id, error = %e, "canceling the reminder failed");
                        }
                    });
                }
            }
            _ => {}
        }
    }

    fn handle_machines_key(&mut self, k: KeyEvent) {
        // Global quit/palette chords are swallowed (the shell owns them).
        let chord = crate::keymap::chord_from_event(k);
        if chord.and_then(|c| self.keymaps.global.dispatch(c)).is_some() {
            return;
        }
        match k.code {
            KeyCode::Up | KeyCode::Char('k') => self.machines.nav_up(),
            KeyCode::Down | KeyCode::Char('j') => self.machines.nav_down(),
            KeyCode::Enter => {
                if let Some(ws) = self.machines.selected_workspace().map(str::to_string) {
                    self.show(RowTarget::Session(SessionRef::Workspace(ws)));
                }
            }
            _ => {}
        }
    }

    fn handle_mouse(&mut self, m: crossterm::event::MouseEvent) {
        use crossterm::event::{MouseButton, MouseEventKind};
        // Hover tracking for the drag-handle line: any pointer motion over the
        // divider column lights the handle; motion off it dims it again. Only
        // flip (and repaint) when the state actually changes so the common case
        // — motion that never touches the column — stays free. This runs ahead
        // of the routing below and falls through, so motion is still forwarded
        // to a live pane as before.
        if matches!(m.kind, MouseEventKind::Moved) {
            let hovering = self.on_divider(m.column, m.row);
            if hovering != self.divider_hover {
                self.divider_hover = hovering;
                self.dirty = true;
            }
        }
        // The Changelog's strip lets go (magnifier, label, hold) once the
        // pointer leaves the page, which then hears no more of it.
        if matches!(m.kind, MouseEventKind::Moved | MouseEventKind::Drag(_))
            && matches!(self.main_view, MainView::Native(View::Changelog))
            && !contains(self.main_rect, m.column, m.row)
        {
            self.changelog.pointer_left();
            self.dirty = true;
        }
        // The sidebar/main divider drag takes priority over everything else,
        // including the review's mouse routing: while a review is open the panel
        // sits in the sidebar's column, so the divider between panel and content
        // is still draggable and a divider press must neither select a panel
        // item nor reach the content view.
        //
        // An in-progress divider drag captures all mouse motion until the
        // button releases, wherever the pointer travels.
        if self.sidebar_dragging {
            match m.kind {
                MouseEventKind::Drag(MouseButton::Left)
                | MouseEventKind::Down(MouseButton::Left) => self.update_sidebar_drag(m.column),
                MouseEventKind::Up(MouseButton::Left) => self.end_sidebar_drag(),
                _ => {}
            }
            return;
        }
        // A press on the divider column starts a drag — and is swallowed so it
        // never selects a sidebar/panel row or reaches the main/content pane.
        if matches!(m.kind, MouseEventKind::Down(MouseButton::Left))
            && self.on_divider(m.column, m.row)
            && !(self.settings_open() && self.settings.covers_columns())
        {
            self.sidebar_dragging = true;
            self.update_sidebar_drag(m.column);
            return;
        }
        // The provider chip over the shown session's top right.
        if matches!(m.kind, MouseEventKind::Down(MouseButton::Left))
            && self.overlay.is_none()
            && self.provider_chip.as_ref().is_some_and(|c| c.hit(m.column, m.row))
        {
            self.open_provider_switch();
            self.dirty = true;
            return;
        }
        // Settings owns both columns while it shows.
        if self.settings_open() {
            let sidebar = self.sidebar_content_rect();
            let main = self.main_rect;
            let action = self.settings.handle_mouse(m, sidebar, main);
            self.apply_settings_action(action);
            return;
        }
        // The split panes: a divider, a pane that isn't the main one, and
        // every event of a press they hold (a drag, a selection) are theirs.
        // A press that moves focus to the main pane reaches the main view too,
        // unless it shows a terminal (that click only focuses, as in iTerm).
        match self.panes.mouse(m, Instant::now()) {
            panes::MouseStep::NotMine => {}
            panes::MouseStep::Handled { focus } => {
                if matches!(m.kind, MouseEventKind::Down(MouseButton::Left)) {
                    self.client.focus_main();
                }
                if let Some((from, to)) = focus {
                    self.pane_focus_moved(&from, &to);
                }
                self.dirty = true;
                return;
            }
            panes::MouseStep::OpenMenu(id) => {
                self.client.focus_main();
                self.open_load_menu(id);
                self.dirty = true;
                return;
            }
            panes::MouseStep::MainFocused { from } => {
                self.client.focus_main();
                let main = self.panes.main_id();
                self.pane_focus_moved(&from, &main);
                self.dirty = true;
                if matches!(self.main_view, MainView::Session) {
                    return;
                }
            }
        }
        // While a review is open the panel occupies the sidebar column and the
        // content view the main area, so the review interface owns clicks in
        // both rects — except the divider press-drag-release handled above
        // (`rt-review-screen-hangs-on-connecting`).
        if matches!(self.main_view, MainView::Review(_)) {
            if matches!(m.kind, MouseEventKind::Down(MouseButton::Left)) {
                self.client.focus_main();
            }
            let panel_rect = self.sidebar_content_rect();
            let main_rect = self.main_rect;
            if let Some(r) = self.review.as_mut() {
                let action = r.handle_mouse(m, panel_rect, main_rect);
                self.apply_review_action(action);
                self.dirty = true;
            }
            return;
        }
        // The workspace interface owns clicks in both columns, same as review.
        if matches!(self.main_view, MainView::Workspace(_)) {
            if matches!(m.kind, MouseEventKind::Down(MouseButton::Left)) {
                self.client.focus_main();
            }
            let panel_rect = self.sidebar_content_rect();
            let main_rect = self.main_rect;
            if let Some(w) = self.workspace.as_mut() {
                let action = w.handle_mouse(m, panel_rect, main_rect);
                self.apply_workspace_action(action);
                self.dirty = true;
            }
            return;
        }
        if self.docs_tree_shown() && contains(self.sidebar_rect, m.column, m.row) {
            if let Some(page) = self.docs.as_mut() {
                let step = match m.kind {
                    MouseEventKind::Down(MouseButton::Left) => page.click_tree(m.column, m.row),
                    MouseEventKind::ScrollUp => {
                        page.tree.move_up();
                        docs::DocsStep::Stay
                    }
                    MouseEventKind::ScrollDown => {
                        page.tree.move_down();
                        docs::DocsStep::Stay
                    }
                    _ => return,
                };
                self.client.focus_sidebar();
                self.apply_docs_step(step);
            }
            return;
        }
        if contains(self.sidebar_rect, m.column, m.row) {
            self.handle_sidebar_mouse(m);
            return;
        }
        if contains(self.main_rect, m.column, m.row) {
            self.handle_main_mouse(m);
        }
    }

    /// The divider column: the sidebar's rightmost column, i.e. the visual
    /// border between the sidebar and the main pane.
    fn divider_col(&self) -> u16 {
        self.sidebar_rect.right().saturating_sub(1)
    }

    /// The sidebar area minus its rightmost column, which is reserved for the
    /// drag-handle line. Sidebar/review content renders into — and hit-tests
    /// against — this narrower rect so nothing paints over or clips the line.
    fn sidebar_content_rect(&self) -> Rect {
        Rect {
            width: self.sidebar_rect.width.saturating_sub(1),
            ..self.sidebar_rect
        }
    }

    /// The full shell area: the sidebar and the main pane combined (below the
    /// lost-login banner, if any). Overlays center on this so a popover sits in
    /// the middle of the whole window rather than off to the right in the main
    /// area. The two rects share a top and height, so the union is the sidebar's
    /// origin spanning both widths.
    fn full_area(&self) -> Rect {
        Rect {
            x: self.sidebar_rect.x,
            y: self.sidebar_rect.y,
            width: self.sidebar_rect.width + self.main_rect.width,
            height: self.main_rect.height.max(self.sidebar_rect.height),
        }
    }

    /// Whether `(col, row)` lands on the draggable divider between the sidebar
    /// and the main pane.
    fn on_divider(&self, col: u16, row: u16) -> bool {
        let r = self.sidebar_rect;
        r.width > 0
            && r.height > 0
            && col == self.divider_col()
            && row >= r.top()
            && row < r.bottom()
    }

    /// Update the sidebar width from a drag pointing at `pointer_col`. The
    /// sidebar's right edge follows the pointer (the pointer column is the
    /// sidebar's new last column), clamped to [24, half the window]. The live
    /// value drives the next `draw`, which reflows the main pane and resizes
    /// the attached session; the choice is persisted on release.
    fn update_sidebar_drag(&mut self, pointer_col: u16) {
        let window_width = self.sidebar_rect.width + self.main_rect.width;
        let desired = pointer_col.saturating_add(1);
        let clamped = shelbi_app::nav::clamp_sidebar_width(desired, window_width);
        self.client.set_sidebar_width(clamped);
        self.dirty = true;
    }

    /// End a divider drag and persist the chosen width so it survives a
    /// restart. Best-effort: a disk failure surfaces in the status line but
    /// never crashes the UI (the width just won't be remembered).
    fn end_sidebar_drag(&mut self) {
        self.sidebar_dragging = false;
        if let Err(e) = shelbi_state::set_sidebar_width(self.client.sidebar_width()) {
            self.status = Some(format!("sidebar width save failed: {e}"));
        }
        self.dirty = true;
    }

    fn handle_sidebar_mouse(&mut self, m: crossterm::event::MouseEvent) {
        use crossterm::event::{MouseButton, MouseEventKind};
        // Wheel over the sidebar moves the selection.
        match m.kind {
            MouseEventKind::ScrollUp => {
                self.client.focus_sidebar();
                self.client.select_up();
                self.dirty = true;
            }
            MouseEventKind::ScrollDown => {
                let count = self
                    .sidebar_view()
                    .map(|v| v.selectable_count())
                    .unwrap_or(0);
                self.client.focus_sidebar();
                self.client.select_down(count);
                self.dirty = true;
            }
            MouseEventKind::Down(MouseButton::Left) => {
                // A click on a selectable row focuses the sidebar, selects that
                // row, and opens it — the same one-click behavior as pressing
                // Enter on it. A click on a section header or blank space only
                // focuses the sidebar (hit returns `None`), opening nothing.
                self.client.focus_sidebar();
                if let Some(view) = self.sidebar_view() {
                    // A click on the header's Search button or the project
                    // name opens the command palette, the same as pressing
                    // the palette chord.
                    let content = self.sidebar_content_rect();
                    if view.search_button_hit(content, m.column, m.row)
                        || view.project_name_hit(content, m.column, m.row)
                    {
                        self.open_palette();
                        self.dirty = true;
                        return;
                    }
                    // The footer's toolbar: Settings (as `,` does), Send
                    // Feedback and the unread-errors badge run their
                    // registry commands, as the desktop's do.
                    match view.footer_button_at(self.sidebar_content_rect(), m.column, m.row) {
                        Some(FooterButton::Settings) => {
                            self.open_settings();
                            return;
                        }
                        Some(FooterButton::Feedback) => {
                            self.run_command(CommandKind::SendFeedback);
                            self.dirty = true;
                            return;
                        }
                        Some(FooterButton::Errors) => {
                            self.run_command(CommandKind::OpenErrorLog);
                            self.dirty = true;
                            return;
                        }
                        None => {}
                    }
                    if let Some(sel) = view.hit(self.sidebar_content_rect(), m.column, m.row) {
                        self.client.clamp_selection(view.selectable_count());
                        // Move selection to the clicked row.
                        while self.client.sidebar_selection() < sel {
                            self.client.select_down(view.selectable_count());
                        }
                        while self.client.sidebar_selection() > sel {
                            self.client.select_up();
                        }
                        // Open it, exactly as Enter would: `show` opens the row
                        // and moves focus to the main area for every row type —
                        // native view, session, review, or workspace — so the
                        // next keystroke drives what was opened.
                        if let Some(target) = view.target_at(sel) {
                            let task_panel = matches!(
                                target,
                                RowTarget::Review(_) | RowTarget::Session(SessionRef::Workspace(_))
                            );
                            self.pick_row(target);
                            // A click lands the keys on what it opened: a
                            // review or workspace's content, past its panel.
                            if task_panel {
                                self.want_content_on_open();
                            }
                        }
                    }
                }
                self.dirty = true;
            }
            _ => {}
        }
    }

    fn handle_main_mouse(&mut self, m: crossterm::event::MouseEvent) {
        use crossterm::event::{MouseButton, MouseEventKind};
        // A click in the main area focuses it. (An open review's clicks are
        // routed in `handle_mouse` before reaching here, across both columns.)
        if matches!(m.kind, MouseEventKind::Down(MouseButton::Left)) {
            self.client.focus_main();
        }
        if self.onboarding_shown() {
            if let Some(page) = self.onboarding.as_mut() {
                let action = page.handle_mouse(m);
                self.apply_onboarding_action(action);
            }
            return;
        }

        // Native views handle their own mouse. The board's hit maps and the
        // feed's pill hits are recorded in `render_full` against `main_rect`
        // (absolute terminal coordinates), so the standalone handlers' absolute
        // coordinate math applies unchanged.
        match &self.main_view {
            MainView::Native(View::Issues) => {
                // The title row's `+ New issue` opens New task (no menu or
                // detail is up over it then).
                if matches!(m.kind, MouseEventKind::Down(MouseButton::Left))
                    && !self.kanban.popover_is_open()
                    && !self.kanban.workspace_dropdown_is_open()
                    && !self.kanban.workflow_dropdown_is_open()
                    && self.kanban.new_issue_at(m.column, m.row)
                {
                    self.run_command(CommandKind::NewIssue);
                    self.dirty = true;
                    return;
                }
                crate::handlers::kanban::handle_kanban_mouse(&mut self.kanban, m);
                self.open_board_url();
                self.dirty = true;
                return;
            }
            MainView::Native(View::Activity) => {
                crate::handlers::activity::handle_activity_mouse(&mut self.activity, m);
                self.dirty = true;
                return;
            }
            MainView::Native(View::Docs) => {
                if let Some(page) = self.docs.as_mut() {
                    match m.kind {
                        MouseEventKind::ScrollUp => page.scroll_by(-3),
                        MouseEventKind::ScrollDown => page.scroll_by(3),
                        // The first run's choices, fields and buttons.
                        MouseEventKind::Down(MouseButton::Left) => page.click_setup(m.column, m.row),
                        _ => {}
                    }
                }
                self.dirty = true;
                return;
            }
            MainView::Native(View::Machines) => {
                match m.kind {
                    MouseEventKind::ScrollUp => self.machines.nav_up(),
                    MouseEventKind::ScrollDown => self.machines.nav_down(),
                    _ => {}
                }
                self.dirty = true;
                return;
            }
            MainView::Native(View::Jobs) => {
                match m.kind {
                    MouseEventKind::ScrollUp => self.jobs.nav_up(),
                    MouseEventKind::ScrollDown => self.jobs.nav_down(),
                    _ => {}
                }
                self.dirty = true;
                return;
            }
            MainView::Native(View::Reminders) => {
                match m.kind {
                    MouseEventKind::ScrollUp => self.reminders.nav_up(),
                    MouseEventKind::ScrollDown => self.reminders.nav_down(),
                    _ => {}
                }
                self.dirty = true;
                return;
            }
            MainView::Native(View::Changelog) => {
                let step = self.changelog.handle_mouse(m, self.main_rect);
                self.apply_changelog_step(step);
                self.dirty = true;
                return;
            }
            _ => {}
        }

        let origin_col = self.main_rect.x;
        let origin_row = self.main_rect.y;
        let (pane_col, pane_row) = (
            m.column.saturating_sub(origin_col),
            m.row.saturating_sub(origin_row),
        );
        // The viewer the click lands in is the main area; a session sized by
        // another (more-recently-active) client is letterboxed or clipped into
        // it, so the pane translates coordinates against this size.
        let viewer = Size::new(self.main_rect.width, self.main_rect.height);
        if let Some(p) = self.sessions.live_pane_mut() {
            match p.on_mouse(&m, pane_col, pane_row, viewer) {
                terminal_view::MouseOutcome::Forward(bytes) => self.sessions.send_input(&bytes),
                terminal_view::MouseOutcome::Copy(text) => copy_to_clipboard(&text),
                terminal_view::MouseOutcome::Handled => {}
                terminal_view::MouseOutcome::Ignored => {}
            }
            self.dirty = true;
        }
    }

    fn forward_focus(&mut self, focused: bool) {
        // A split pane with the focus hears it instead of the main session.
        if !self.panes.main_focused() {
            self.panes.terminal_focus(focused);
            return;
        }
        // Taking focus takes the session's size, as the desktop pane does: a
        // taller client that typed last stops sizing what we're looking at.
        if focused {
            self.sessions.claim_size();
        }
        if let Some(p) = self.sessions.live_pane_mut() {
            if let Some(bytes) = p.encode_focus(focused) {
                self.sessions.send_input(&bytes);
            }
        }
    }
}

/// A fixed page step for scrollback (rows are re-derived at render; a small
/// constant keeps paging predictable without plumbing the live height here).
fn p_page() -> usize {
    20
}

fn contains(area: Rect, x: u16, y: u16) -> bool {
    x >= area.left() && x < area.right() && y >= area.top() && y < area.bottom()
}

/// Run an approve/reject review mutation through the daemon control socket
/// (`shelbi_app::execute_mutation`), stringifying the outcome for the worker.
fn run_review_mutation(m: &shelbi_app::Mutation) -> Result<(), String> {
    shelbi_app::execute_mutation(m, &mut |_s, _t| {}).map_err(|e| e.to_string())
}

/// Whether `task` is still a review-column task on a review slot — the
/// board-derived state a late-attaching (or reconnecting) client lays out from
/// (`review_ui::review_layout_state`). Used to reconcile a stale open review
/// view after a missed `ReviewClosed` (`rt-tui-review`).
fn review_task_still_open(project: &str, task: &str) -> bool {
    match shelbi_orchestrator::review_ui::review_layout_state(project) {
        Ok(slots) => !review_view_is_stale(task, &slots),
        // A transient read error must not yank a live review out from under the
        // user; keep it until a definitive "not in review" read.
        Err(_) => true,
    }
}

/// Whether an open review view for `shown` should be dropped because its task
/// is no longer among the review-column slots `open` — the close half of
/// late-attach reconciliation. `rt-daemon-layout-split`'s
/// [`review_layout_state`](shelbi_orchestrator::review_ui::review_layout_state)
/// reconciled only opens; a `ReviewClosed` missed while this client was
/// detached (or a review that advanced out-of-band) must still drop its view
/// on reconnect (`rt-tui-review`).
fn review_view_is_stale(
    shown: &str,
    open: &[shelbi_orchestrator::review_ui::ReviewSlotLayout],
) -> bool {
    !open.iter().any(|s| s.task == shown)
}

// --- rendering -------------------------------------------------------------

/// The Orchestrator view's placeholder while its session is down and the daemon
/// supervisor has reported why (`orch-relaunch-noop-after-session-death`): the
/// supervisor's reason replaces a bare "Connecting…" / attach error, so a view
/// that won't load says what failed. `None` for any other target, a live (or
/// idle) session, or no supervisor report.
fn orchestrator_down_notice(
    target: Option<&SessionRef>,
    state: &MainState<'_>,
    supervisor_status: Option<&str>,
) -> Option<String> {
    if target != Some(&SessionRef::Orchestrator)
        || matches!(state, MainState::Live(_) | MainState::Idle(_))
    {
        return None;
    }
    supervisor_status.map(shelbi_app::session::orchestrator_down_notice)
}

fn draw(
    term: &mut Terminal<CrosstermBackend<io::Stdout>>,
    state: &mut ShellState,
) -> Result<()> {
    // Bracket the frame in a synchronized update so the terminal never shows
    // it half-painted.
    let begin = execute!(io::stdout(), BeginSynchronizedUpdate);
    sync_cursor_color(state);
    let res = draw_frame(term, state);
    // The images go up (and old ones come down) after ratatui's cells, in the
    // same update, so a moved picture never shows in two places.
    let images = std::mem::take(&mut state.kitty_out);
    if !images.is_empty() {
        let mut out = io::stdout();
        let _ = out.write_all(&images);
        let _ = out.flush();
    }
    if begin.is_ok() {
        let _ = execute!(io::stdout(), EndSynchronizedUpdate);
    }
    res
}

/// OSC 112: the terminal's own cursor color again.
const RESET_CURSOR_COLOR: &[u8] = b"\x1b]112\x1b\\";

/// A palette theme's cursor color on the terminal (OSC 12), set when the
/// theme changes; Roadster puts the terminal's own back (OSC 112).
fn sync_cursor_color(state: &mut ShellState) {
    let want = crate::theme::installed().frame().map(|f| f.terminal.cursor_rgb);
    if want == state.cursor_color {
        return;
    }
    state.cursor_color = want;
    let mut out = io::stdout();
    let _ = match want {
        Some(c) => write!(out, "\x1b]12;{}\x1b\\", c.css()),
        None => out.write_all(RESET_CURSOR_COLOR),
    };
}

/// Clear the whole screen and forget the last frame, so the next draw paints
/// every cell. Never `Terminal::clear`: it first asks the terminal where its
/// cursor is (`CSI 6n`) and waits up to 2 s for the answer, erroring when
/// none comes (a slow SSH link, an embedded terminal, a test harness). A
/// fullscreen viewport doesn't need the cursor to clear, and `resize` to the
/// current size is that clear without the query: it clears the screen and
/// resets the previous frame's buffer. Only the size is read (an ioctl).
fn clear_screen<B: ratatui::backend::Backend>(term: &mut Terminal<B>) -> Result<(), B::Error> {
    let size = term.size()?;
    term.resize(Rect::new(0, 0, size.width, size.height))
}

/// Paint one frame of the shell on `term`: the production terminal, or a
/// `TestBackend` in the smoke tests.
fn draw_frame<B: ratatui::backend::Backend>(
    term: &mut Terminal<B>,
    state: &mut ShellState,
) -> Result<()>
where
    // ratatui 0.30 gives each backend its own error type (io::Error for
    // crossterm, Infallible for `TestBackend`); anyhow needs it thread-safe.
    B::Error: std::error::Error + Send + Sync + 'static,
{
    // The panes of the page this frame shows.
    state.sync_page();
    // Ctrl+L / resize / focus regained: clear the screen and forget the last
    // frame, so every cell is painted again (stray text over the frame is
    // wiped, not just the cells ratatui thinks changed).
    // A clear that fails (the terminal stopped taking writes) is logged, not
    // fatal: the frame still draws, and the next Ctrl+L tries again.
    if std::mem::take(&mut state.full_redraw) {
        if let Err(e) = clear_screen(term) {
            tracing::warn!(error = %e, "couldn't clear the screen for a full repaint");
        }
        // The clear may have taken the pictures with it: put them up again.
        state.images.forget_placements();
    }
    // A persistent, full-width banner when the daemon has lost its macOS login
    // session — shown in every view (the sidebar footer is too narrow and is
    // suppressed under a review/workspace panel). Its row is carved off the top
    // of the layout.
    let session_lost_banner = state
        .sidebar_model
        .as_ref()
        .and_then(|m| m.session_lost.clone());
    let has_banner = session_lost_banner.is_some();
    let sidebar_width = state.sidebar_width();
    // Lay out up front, from one read of the size, so the live session hears
    // the main area's size before painting. `term.draw` reads the size again
    // (it autoresizes), and a resize in between (a dragged window edge sends a
    // burst) would leave this layout painting past a smaller buffer: the draw
    // lays out again from its own frame when the two differ.
    let size = term.size()?;
    let pane_layout = state.panes.layout().clone();
    let pane_band = state.panes.wants_band();
    let planned = ShellLayout::with_panes(Rect::new(0, 0, size.width, size.height), has_banner, sidebar_width, &pane_layout, pane_band);
    planned.apply(state);
    let divider_active = state.sidebar_dragging || state.divider_hover;

    let truecolor = state.caps.truecolor;
    let focus_main = state.focus_is_main();
    // The main pane has the keyboard (the split area does, and the main
    // pane is its focused pane): its view shows the cursor.
    let main_focus = focus_main && state.panes.main_focused();
    let pane_count = state.panes.layout().len();
    let close_chord = state
        .keymaps
        .pane
        .first_chord_for(shelbi_state::keymap::PaneAction::Close)
        .map(|c| shelbi_state::keymap::format_chord(c, state.display_style))
        .unwrap_or_else(|| "close pane".to_string());
    let now = Instant::now();
    let selection = state.selection();
    // The one-time keyboard-protocol notice: shown until its deadline, then
    // cleared for good (so it is emitted exactly once per run).
    let notice = state.notice_text(Instant::now());
    let searching = state.search_input.clone();
    // A split area says how many panes it has in the status band.
    let status = state
        .status_text()
        .map(|s| if pane_count > 1 { format!("{s} · {pane_count} panes") } else { s });
    // The floating toast (`Launching Zed…`), painted over the main area.
    let toast = state.toast.current(Instant::now()).cloned();
    // Take the overlay out so the draw closure can render it with a mutable
    // borrow while it holds shared borrows of the rest of `state`; it is put
    // back right after the draw.
    let mut overlay = state.overlay.take();
    // Where the pointer is, for Settings' table hover: nowhere while an
    // overlay stands over it.
    let pointer = state.pointer.filter(|_| overlay.is_none());
    // The pointer over an overlay, for its buttons' hover.
    let overlay_pointer = state.pointer.filter(|_| overlay.is_some());
    let mut overlay_buttons = Vec::new();
    let mut overlay_lit = None;
    // Taken out like the overlay so the draw closure can render it with a
    // mutable borrow of the frame; put back after the draw (rt-tui-review).
    let mut review = state.review.take();
    // Likewise for the workspace interface (the workspace-sidebar task).
    let mut workspace = state.workspace.take();
    // Acknowledgements, full screen over everything when it shows.
    let mut acknowledgements = state.acknowledgements.take();
    let is_ack = acknowledgements.is_some();
    // The shown session's provider chip, painted over its top right.
    let mut provider_chip = state.provider_chip.take();

    // Borrow what the closure needs. `sidebar_view` is owned and `main_view` is
    // cloned (cheap) so the closure can disjointly borrow the embedded views
    // mutably — a native view's `render_full` takes `&mut app` and `&mut Frame`.
    let sidebar_view = state.sidebar_view();
    let sidebar_chrome = state.sidebar_chrome();
    // The daemon supervisor's reason a dead orchestrator isn't coming back, for
    // the Orchestrator view's placeholder.
    let orchestrator_status = state
        .sidebar_model
        .as_ref()
        .and_then(|m| m.orchestrator_status.clone());
    let main_view = state.main_view.clone();
    let is_review = matches!(main_view, MainView::Review(_));
    let is_workspace = matches!(main_view, MainView::Workspace(_));
    // Either sidebar-column interface suppresses the nav sidebar and the shell's
    // bottom status band (each carries its own column + status line).
    // The Documentation's tree stands in the nav's place the same way; the status
    // band stays (the document doesn't carry one).
    let is_docs_tree = state.docs_tree_shown();
    let is_panel = is_review || is_workspace;
    // Settings stands over all of it: its sidebar in the column, its page in
    // the main area. What's under it isn't drawn (its sessions keep running).
    let is_settings = state.settings_return.is_some();
    let project_label = state
        .sidebar_model
        .as_ref()
        .map(|m| m.project_label.clone())
        .or_else(|| state.client.project().map(str::to_string))
        .unwrap_or_else(|| "No project".to_string());
    let has_project = state.client.project().is_some();
    let settings_covers = state.settings.covers_columns();
    let onboarding_shown = state.onboarding_shown();
    let settings = &mut state.settings;
    let keymaps = &state.keymaps;
    let display_style = state.display_style;
    let kanban = &mut state.kanban;
    let activity = &mut state.activity;
    let machines = &mut state.machines;
    let jobs = &mut state.jobs;
    let reminders = &mut state.reminders;
    let changelog = &mut state.changelog;
    let docs = &mut state.docs;
    let onboarding = &mut state.onboarding;
    let sessions = &state.sessions;
    let panes = &state.panes;
    // Images draw inline where the terminal speaks kitty graphics; the pages
    // hand back where their pictures went.
    let graphics = state.images.graphics();
    changelog.set_graphics(graphics);
    if let Some(page) = docs.as_mut() {
        page.set_graphics(graphics);
    }
    let mut placements: Vec<crate::kitty::Placement> = Vec::new();

    let mut cursor: Option<(u16, u16)> = None;
    let mut drawn = planned.clone();
    let res = term.draw(|frame| {
        // One size per frame: the frame's own. A resize since the layout above
        // lays the frame out again at the size it draws into.
        if frame.area() != planned.full {
            drawn = ShellLayout::with_panes(frame.area(), has_banner, sidebar_width, &pane_layout, pane_band);
        }
        let ShellLayout {
            banner: banner_rect,
            area,
            sidebar: sidebar_rect,
            split: split_rect,
            main: main_rect,
            content: content_rect,
            ..
        } = drawn.clone();
        let laid_panes = &drawn.panes;
        // Native views render through the `Frame` (their own `render_full`), so
        // they must run before the shared buffer is taken below.
        match &main_view {
            _ if is_settings || is_ack => {}
            // The onboarding draws through the frame too, in place of the
            // orchestrator's terminal.
            MainView::Session if onboarding_shown => {
                if let Some(page) = onboarding.as_mut() {
                    page.render(frame, main_rect);
                }
            }
            MainView::Native(View::Issues) => crate::kanban::render_full(frame, kanban, main_rect),
            MainView::Native(View::Activity) => {
                crate::activity::render_full(frame, activity, main_rect)
            }
            MainView::Native(View::Machines) => {
                crate::machines::render_full(frame, machines, main_rect)
            }
            MainView::Native(View::Jobs) => {
                crate::jobs::render_full(frame, jobs, main_rect, chrono::Utc::now(), truecolor)
            }
            MainView::Native(View::Reminders) => {
                crate::reminders::render_full(frame, reminders, main_rect, chrono::Utc::now())
            }
            _ => {}
        }

        // All buffer-level painting happens next, in its own scope, so the `buf`
        // borrow ends before the review interface / overlay re-borrow the frame.
        {
            let buf = frame.buffer_mut();

            // The lost-login-session banner, above everything (its row was
            // carved off the top of the layout).
            if let (Some(rect), Some(msg)) = (banner_rect, session_lost_banner.as_deref()) {
                render_session_lost_banner(buf, rect, msg);
            }

            // Sidebar — the nav sidebar, except while a review or workspace
            // interface is open: then that panel takes the sidebar's column
            // (rendered at the frame level below), so there are only two columns,
            // panel and content (`rt-review-screen-hangs-on-connecting`).
            if !is_panel && !is_docs_tree && !is_settings && !is_ack {
                if let Some(view) = &sidebar_view {
                    view.render(buf, content_rect, selection, !focus_main, &sidebar_chrome);
                }
            }

            // Main area (session / review-fallback; native views drawn above).
            let orch_down = orchestrator_down_notice(
                sessions.current_target(),
                &sessions.state(),
                orchestrator_status.as_deref(),
            );
            match &main_view {
                _ if is_settings || is_ack => {}
                MainView::Session if onboarding_shown => {}
                MainView::Session if orch_down.is_some() => {
                    render_placeholder(buf, main_rect, orch_down.as_deref().unwrap_or_default())
                }
                MainView::Session => match sessions.state() {
                    MainState::Empty => render_placeholder(buf, main_rect, "No session"),
                    MainState::Connecting(r) => {
                        render_placeholder(buf, main_rect, &shelbi_app::session::connecting_notice(r))
                    }
                    MainState::Idle(info) => {
                        render_idle_workspace(buf, main_rect, info, sidebar_chrome.palette())
                    }
                    MainState::Failed(r, err) => render_placeholder(
                        buf,
                        main_rect,
                        &shelbi_app::session::failed_notice(r, err),
                    ),
                    MainState::Restarting(attempt, max) => render_placeholder(
                        buf,
                        main_rect,
                        &shelbi_app::session::restarting_notice(attempt, max),
                    ),
                    MainState::GaveUp(last_line) => {
                        render_placeholder(buf, main_rect, &gave_up_notice(last_line))
                    }
                    MainState::Live(pane) => {
                        let cur = pane.render(buf, main_rect, truecolor);
                        if main_focus {
                            cursor = cur;
                        }
                    }
                },
                MainView::Native(View::Changelog) => {
                    let cur = changelog.render(buf, main_rect);
                    placements = changelog.take_placements();
                    if main_focus {
                        cursor = cur;
                    }
                }
                MainView::Native(View::Docs) => {
                    if let Some(page) = docs.as_mut() {
                        page.render_doc(buf, main_rect);
                        placements = page.take_placements();
                    }
                }
                MainView::Native(_) => {} // drawn above
                MainView::Review(id) => {
                    // The interface itself renders at the frame level below; this
                    // is only the "still opening" fallback before it is built.
                    if review.is_none() {
                        render_placeholder(buf, main_rect, &format!("opening review {id}…"));
                    }
                }
                MainView::Workspace(name) => {
                    // The interface renders at the frame level below; this is only
                    // the "still opening" fallback before it is built.
                    if workspace.is_none() {
                        render_placeholder(buf, main_rect, &format!("opening workspace {name}…"));
                    }
                }
            }

            // The review / workspace panel carries its own status line, so the
            // shell's bottom-row status/search band is only for the other views.
            if !is_panel && !is_settings && !is_ack {
                if let Some(q) = &searching {
                    render_search_prompt(buf, main_rect, q);
                } else if let Some(s) = status.as_ref().filter(|_| laid_panes.band.is_none()) {
                    // The status band spans the bottom of the split area.
                    render_status(buf, split_rect, s);
                }
            }
        }

        // The review interface renders with a mutable frame borrow: the panel
        // into the sidebar's column (`sidebar_rect`), the content terminal view
        // into the main area (`main_rect`) — two columns, panel and content.
        if let Some(r) = review.as_mut().filter(|_| !is_settings && !is_ack) {
            r.set_graphics(graphics);
            let cur = r.render(frame, content_rect, main_rect, truecolor, main_focus);
            placements = r.take_placements();
            if overlay.is_none() {
                cursor = cur;
            }
        }

        // The Documentation's tree, into the sidebar's column.
        if is_docs_tree && !is_settings && !is_ack {
            if let Some(page) = docs.as_mut() {
                page.render_tree(frame, content_rect, !focus_main);
            }
        }

        // The workspace interface renders the same way — panel into the sidebar
        // column, content terminal view into the main area.
        if let Some(w) = workspace.as_mut().filter(|_| !is_settings && !is_ack) {
            w.set_graphics(graphics);
            let cur = w.render(frame, content_rect, main_rect, truecolor, main_focus);
            placements = w.take_placements();
            if overlay.is_none() {
                cursor = cur;
            }
        }

        // The other panes, the dividers between them, and a zoomed or
        // squeezed layout's band, over the split area (the main pane's view
        // drew into its own rect above). The focused session pane owns the
        // cursor while the split area has the keyboard.
        if pane_count > 1 && !is_settings && !is_ack {
            let cur = panes.render(laid_panes, frame.buffer_mut(), focus_main, truecolor, &close_chord, now);
            if !main_focus && overlay.is_none() {
                cursor = cur;
            }
            if let Some(band) = laid_panes.band {
                let text = panes.band_text(laid_panes, status.clone());
                render_status(frame.buffer_mut(), band, &text);
            }
        }

        if is_settings && !is_ack {
            let chrome = settings::Chrome {
                project_label: &project_label,
                status: status.as_deref(),
                keymaps,
                style: display_style,
                has_project,
                pointer,
            };
            settings.render(frame, content_rect, main_rect, &chrome);
        }

        // The drag-handle line down the sidebar's right edge, painted last so
        // neither the nav sidebar nor the review panel (whichever holds that
        // column) can cover it. Its column was kept clear by rendering the
        // content one column narrower above.
        if !(is_settings && settings_covers) && !is_ack {
            render_divider(frame.buffer_mut(), sidebar_rect, divider_active);
        }

        // The one-time notices (the keyboard protocol, a tmux that takes pane
        // keys) span the top row, sidebar and main area alike: after the
        // divider, so its line doesn't cut through their text.
        if let Some(text) = &notice {
            render_notice(frame.buffer_mut(), area, text);
        }

        // Acknowledgements over all of it (the lost-session banner aside),
        // owning the cursor (its search's caret).
        if let Some((view, _)) = acknowledgements.as_mut() {
            let cur = view.render(frame.buffer_mut(), area);
            if overlay.is_none() {
                cursor = cur;
            }
        }

        // The provider chip at the session's top right (under the toast).
        if let Some(chip) = provider_chip.as_mut() {
            if is_settings || is_ack {
                chip.rect = None;
            } else {
                chip.render(frame.buffer_mut(), main_rect);
            }
        }

        // The toast floats over the main area's top-right corner, under any
        // overlay. It's only painted: it never takes focus or input.
        if let Some(t) = toast.as_ref().filter(|_| !is_ack) {
            render_toast(frame.buffer_mut(), split_rect, t);
        }

        // Dim the split area under an open overlay so the modal reads as on
        // top (the overlay's own `Clear` un-dims the cells it occupies).
        if overlay.is_some() {
            dim_area(frame.buffer_mut(), split_rect);
        }

        // An open overlay draws over the dimmed main area and owns the cursor.
        // It centers on the full window (sidebar + main), so it is handed `area`
        // (both columns) rather than just `main_rect`; the sidebar was drawn
        // above and the overlay's own `Clear` covers it where they overlap.
        if let Some(ov) = overlay.as_mut() {
            ov.render(frame, area);
            // Its buttons lift under the pointer, found in what it drew (not
            // a control in a button's fill that isn't one).
            let not_buttons = ov.not_buttons();
            overlay_buttons = crate::button::drawn(frame.buffer_mut(), area);
            overlay_buttons.retain(|b| !not_buttons.iter().any(|r| r.intersects(*b)));
            overlay_lit = crate::button::light_hovered(frame.buffer_mut(), &overlay_buttons, overlay_pointer);
        } else if let Some((x, y)) = cursor {
            frame.set_cursor_position(Position::new(x, y));
        }

        // A palette theme's ground under everything drawn: what was left on
        // the terminal's default or named colors takes the theme's.
        crate::theme::paint_frame(frame.buffer_mut());

        // Whatever was drawn over a picture's rows (the status band, a toast,
        // an overlay's dimmed backdrop) stays on top: the picture keeps only
        // the rows left clear.
        placements = crate::kitty::clip_to_intact(frame.buffer_mut(), std::mem::take(&mut placements));
    });
    state.overlay = overlay;
    state.overlay_buttons = overlay_buttons;
    state.overlay_lit = overlay_lit;
    state.review = review;
    state.workspace = workspace;
    state.provider_chip = provider_chip;
    state.acknowledgements = acknowledgements;
    // The frame was laid out again (a resize landed mid-frame): what input
    // hit-tests against, and the session's size, follow what was drawn.
    if drawn != planned {
        drawn.apply(state);
    }
    res.context("drawing the shell")?;
    let out = state.images.frame(&placements);
    state.kitty_out.extend(out);
    Ok(())
}

/// Dim every cell in `area` (the terminal view behind an open overlay) so the
/// modal on top reads as focused. The overlay's own `Clear` restores full
/// brightness within its rect.
pub(crate) fn dim_area(buf: &mut ratatui::buffer::Buffer, area: Rect) {
    for y in area.top()..area.bottom() {
        for x in area.left()..area.right() {
            if let Some(cell) = buf.cell_mut((x, y)) {
                cell.set_style(Style::default().add_modifier(Modifier::DIM));
            }
        }
    }
}

/// Paint the resize drag handle: a full-height vertical rule down the
/// sidebar's rightmost column (`sidebar_rect.right() - 1`, the exact column a
/// drag starts from). Dim by default, cyan/bold when `active` (the pointer is
/// hovering it or a drag is in progress). Drawn after the sidebar/review
/// content, whose own render was narrowed by one column so it never lands here.
fn render_divider(buf: &mut ratatui::buffer::Buffer, sidebar_rect: Rect, active: bool) {
    if sidebar_rect.width == 0 || sidebar_rect.height == 0 {
        return;
    }
    let x = sidebar_rect.right().saturating_sub(1);
    // The divider column keeps the terminal's default (transparent) background,
    // like the rest of the sidebar — only the thin `▏` rule glyph is painted, so
    // a semi-transparent terminal shows through behind it.
    let style = if active {
        Style::default()
            .fg(palette().divider_active)
            .bg(Color::Reset)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default()
            .fg(palette().divider)
            .bg(Color::Reset)
    };
    for y in sidebar_rect.top()..sidebar_rect.bottom() {
        if let Some(cell) = buf.cell_mut((x, y)) {
            cell.set_symbol(crate::theme::DIVIDER_GLYPH);
            cell.set_style(style);
        }
    }
}

fn render_status(buf: &mut ratatui::buffer::Buffer, area: Rect, text: &str) {
    if area.height == 0 || area.width == 0 {
        return;
    }
    let y = area.bottom() - 1;
    let style = Style::default()
        .bg(palette().status_bar)
        .fg(palette().ansi_gray);
    let label = format!(" {text} ");
    for (x, ch) in (area.left()..area.right()).zip(label.chars().chain(std::iter::repeat(' '))) {
        if let Some(cell) = buf.cell_mut((x, y)) {
            cell.set_char(ch);
            cell.set_style(style);
        }
    }
}

/// Paint the lost-login-session banner across `area` (a single full-width row):
/// a red band with bold white text, truncated to the row width. Loud on purpose
/// — it means every agent the daemon starts has broken DNS/SSH/user lookups.
fn render_session_lost_banner(buf: &mut ratatui::buffer::Buffer, area: Rect, msg: &str) {
    if area.height == 0 || area.width == 0 {
        return;
    }
    let style = Style::default()
        .bg(palette().ansi_red)
        .fg(palette().on_color)
        .add_modifier(Modifier::BOLD);
    let label = format!(" {msg} ");
    let y = area.top();
    for (x, ch) in (area.left()..area.right()).zip(label.chars().chain(std::iter::repeat(' '))) {
        if let Some(cell) = buf.cell_mut((x, y)) {
            cell.set_char(ch);
            cell.set_style(style);
        }
    }
}

/// The shell's rects for one frame, all derived from one size: the window
/// (`full`), the lost-login banner's row, the area below it, its sidebar
/// column, the split area right of it, and the panes in that (`sp-tui-split`).
/// The one layout pass (#2738): every pane's rect and every divider comes
/// from here, never from a second read of the size.
#[derive(Clone, Debug, PartialEq)]
struct ShellLayout {
    full: Rect,
    banner: Option<Rect>,
    area: Rect,
    sidebar: Rect,
    /// Everything right of the left column: where the panes go.
    split: Rect,
    /// The main pane: the whole split area when it isn't split. While another
    /// pane is zoomed (or the window is too small for the layout) the main
    /// pane doesn't show, and this is the split area, drawn over by the pane
    /// that does.
    main: Rect,
    /// The sidebar less its right column, which carries the drag handle.
    content: Rect,
    /// Each pane's rect and the dividers, in the split area.
    panes: panes::PaneLayout,
}

impl ShellLayout {
    /// [`Self::with_panes`] with the split area unsplit: the main pane alone.
    #[cfg(test)]
    fn new(full: Rect, banner: bool, saved_sidebar_width: u16) -> Self {
        Self::with_panes(full, banner, saved_sidebar_width, &shelbi_app::panes::Layout::project(), false)
    }

    /// Lay the shell out in `full`, the banner's row off the top when there
    /// is one (and room for it), the sidebar at the saved width clamped to
    /// the window for display only (at least 24, at most half the window):
    /// a narrow window shrinks the sidebar on screen without touching the
    /// saved value, so widening restores the user's choice. `layout`'s panes
    /// share what's right of the sidebar, keeping a band row at its bottom
    /// for `pane_band` (Relaunch All, [`panes::PaneHost::wants_band`]).
    fn with_panes(
        full: Rect,
        banner: bool,
        saved_sidebar_width: u16,
        panes_layout: &shelbi_app::panes::Layout,
        pane_band: bool,
    ) -> Self {
        let (banner, area) = if banner && full.height > 1 {
            let (top, rest) = (Rect { height: 1, ..full }, Rect { y: full.y + 1, height: full.height - 1, ..full });
            (Some(top), rest)
        } else {
            (None, full)
        };
        let display_width = shelbi_app::nav::clamp_sidebar_width(saved_sidebar_width, area.width);
        let (sidebar, split) = layout(area, display_width);
        let content = Rect { width: sidebar.width.saturating_sub(1), ..sidebar };
        let panes = panes::PaneLayout::of(panes_layout, split, pane_band);
        let main = panes.main.unwrap_or(split);
        Self { full, banner, area, sidebar, split, main, content, panes }
    }

    /// Record the columns for input, and report each pane's size to its
    /// session so it reflows to fill it when we are the most-recently-active
    /// client. The main pane's sessions hear only while it shows.
    fn apply(&self, state: &mut ShellState) {
        state.sidebar_rect = self.sidebar;
        state.main_rect = self.main;
        state.split_rect = self.split;
        state.panes.apply(&self.panes);
        let main_size = Size::new(self.main.width, self.main.height);
        if self.panes.main.is_some() && state.reported_main != Some(main_size) {
            state.sessions.resize(main_size.cols, main_size.rows);
            // The review content view fills the whole main area (the panel
            // sits in the sidebar column), so it reflows to the same rect.
            if let Some(r) = state.review.as_mut() {
                r.resize(self.main);
            }
            if let Some(w) = state.workspace.as_mut() {
                w.resize(self.main);
            }
            state.reported_main = Some(main_size);
        }
    }
}

/// Split `area` into (sidebar, main). The sidebar is clamped to leave room for
/// the main area.
fn layout(area: Rect, sidebar_width: u16) -> (Rect, Rect) {
    let max = area.width.saturating_sub(1).max(1);
    let w = sidebar_width.clamp(1, max);
    let sidebar = Rect::new(area.x, area.y, w, area.height);
    let main = Rect::new(area.x + w, area.y, area.width.saturating_sub(w), area.height);
    (sidebar, main)
}

/// The session name the orchestrator chat is bound to in a `View::Session`.
const ORCH_VIEW: &str = "orch";

/// Map a sidebar [`RowTarget`] to the [`View`] it corresponds to, for recording
/// the client's per-project last view. A `Review` target is transient and has
/// no `View`, so it returns `None`.
fn row_target_to_view(target: &RowTarget) -> Option<View> {
    match target {
        RowTarget::Session(SessionRef::Orchestrator) => Some(View::Session(ORCH_VIEW.to_string())),
        RowTarget::Session(SessionRef::Workspace(w)) => Some(View::Session(w.clone())),
        RowTarget::Native(v) => Some(v.clone()),
        // A review / workspace content session (editor/diff) is transient and
        // laid out from current state, never restored from a saved view.
        RowTarget::Session(SessionRef::Review { .. })
        | RowTarget::Session(SessionRef::WorkspaceContent { .. })
        | RowTarget::Review(_) => None,
        // A split pane's session is laid out by its pane, not a saved view.
        RowTarget::Session(SessionRef::Pane(_) | SessionRef::MachinePane { .. }) => None,
        // A machine group header toggles collapse; it is not a view.
        RowTarget::Machine(_) => None,
    }
}

/// The inverse of [`row_target_to_view`], for applying a restored view. A
/// `View::Session` names the session to bind (`orch` is the orchestrator chat).
fn view_to_row_target(view: &View) -> RowTarget {
    match view {
        View::Issues
        | View::Changelog
        | View::Docs
        | View::Activity
        | View::Machines
        | View::Jobs
        | View::Reminders => RowTarget::Native(view.clone()),
        View::Session(name) if name == ORCH_VIEW => RowTarget::Session(SessionRef::Orchestrator),
        View::Session(name) => RowTarget::Session(SessionRef::Workspace(name.clone())),
    }
}

/// Default agent shown when a task has no explicit `agent:` — matches the
/// sidebar's `DEFAULT_TASK_AGENT`.
const DEFAULT_TASK_AGENT: &str = "developer";

/// The agent's display name for the workspace panel's Agent switch — the task's
/// `agent:` param (defaulting to `developer`), title-cased like the sidebar's
/// right-column agent label (`developer` → `Developer`).
fn agent_display_name(task: &shelbi_state::IssueFile) -> String {
    let key = task
        .task
        .param_str("agent")
        .unwrap_or(DEFAULT_TASK_AGENT);
    shelbi_app::view::title_case(key)
}

/// The status label + colour the workspace panel shows beside the back button,
/// derived from the task's column. The workspace sidebar opens only for an
/// in-progress workspace, so `IN PROGRESS` (bold yellow) is the usual case; the
/// other arms keep it robust if the column changes under an open sidebar.
fn status_for_column(column: &shelbi_core::Column) -> crate::workspace_panel::WsStatus {
    if *column == shelbi_core::Column::in_progress() {
        crate::workspace_panel::WsStatus {
            text: "IN PROGRESS".into(),
            tone: crate::workspace_panel::StatusTone::Yellow,
        }
    } else if *column == shelbi_core::Column::review() {
        crate::workspace_panel::WsStatus {
            text: "READY FOR REVIEW".into(),
            tone: crate::workspace_panel::StatusTone::Cyan,
        }
    } else if *column == shelbi_core::Column::done() {
        crate::workspace_panel::WsStatus {
            text: "DONE".into(),
            tone: crate::workspace_panel::StatusTone::Green,
        }
    } else {
        crate::workspace_panel::WsStatus {
            text: column.as_str().to_uppercase(),
            tone: crate::workspace_panel::StatusTone::Muted,
        }
    }
}

/// The workspace panel's header status for `workspace`, derived from the live
/// sidebar model — the same source the sidebar badge reads. A workspace with a
/// current in-progress task reads `IN PROGRESS`; one with none reads `IDLE`.
/// Used to firm up an open panel's header on each board refresh so it tracks the
/// sidebar (and the issue board) rather than freezing at the value it held when
/// the view opened. The workspace sidebar opens only for an in-progress
/// workspace, so `IN PROGRESS` is the usual case; a handoff that clears the
/// assignment idles the header the same tick the sidebar badge goes idle.
fn ws_status_from_model(
    model: &SidebarModel,
    workspace: &str,
) -> crate::workspace_panel::WsStatus {
    let has_task = model
        .workspaces
        .iter()
        .any(|w| w.name == workspace && w.current_task.is_some());
    if has_task {
        status_for_column(&shelbi_core::Column::in_progress())
    } else {
        default_ws_status()
    }
}

/// The fallback status when the workspace has no resolvable task (the sidebar
/// should not open in that case, but the panel degrades gracefully).
fn default_ws_status() -> crate::workspace_panel::WsStatus {
    crate::workspace_panel::WsStatus {
        text: "IDLE".into(),
        tone: crate::workspace_panel::StatusTone::Muted,
    }
}

/// The lines of the idle-workspace placeholder
/// ([`shelbi_app::session::idle_placeholder_lines`], shared with the desktop's
/// Workspace view).
fn idle_placeholder_lines(info: &session::IdleInfo, palette_chord: &str) -> Vec<String> {
    shelbi_app::session::idle_placeholder_lines(info, palette_chord)
}

/// Render the idle-workspace placeholder (`rt-tui-idle-workspace-open`): the
/// workspace's identity and how to start work on it, top-left per the Figma
/// (`workspace-idle`). The name reads bold white, the `machine · branch` line and
/// the body read muted.
fn render_idle_workspace(
    buf: &mut ratatui::buffer::Buffer,
    area: Rect,
    info: &session::IdleInfo,
    palette_chord: &str,
) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let lines = idle_placeholder_lines(info, palette_chord);
    let n = lines.len() as u16;
    let body: Vec<Line> = lines
        .into_iter()
        .enumerate()
        .map(|(i, text)| {
            let style = if i == 0 {
                // Name: bold white.
                Style::default().fg(palette().ansi_white).add_modifier(Modifier::BOLD)
            } else {
                // Identity + body: muted (`#7a7a7a`).
                Style::default().fg(palette().muted)
            };
            Line::from(Span::styled(text, style))
        })
        .collect();
    // Top-left, with a one-column gutter.
    let block = Rect::new(
        area.x + 1,
        area.y,
        area.width.saturating_sub(2),
        n.min(area.height),
    );
    Paragraph::new(body)
        .wrap(Wrap { trim: true })
        .render(block, buf);
}

fn render_placeholder(buf: &mut ratatui::buffer::Buffer, area: Rect, text: &str) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let p = Paragraph::new(vec![Line::from(Span::styled(
        text,
        Style::default().fg(palette().ansi_dark_gray),
    ))])
    .wrap(Wrap { trim: true });
    p.render(centered(area), buf);
}

/// A small vertically-centered band for placeholder text.
fn centered(area: Rect) -> Rect {
    let y = area.y + area.height / 2;
    Rect::new(area.x + 1, y, area.width.saturating_sub(2), 1)
}

fn render_search_prompt(buf: &mut ratatui::buffer::Buffer, area: Rect, query: &str) {
    if area.height == 0 || area.width == 0 {
        return;
    }
    let y = area.bottom() - 1;
    let label = format!(" search: {query}▏");
    let style = Style::default().add_modifier(Modifier::REVERSED);
    for (x, ch) in (area.left()..area.right()).zip(label.chars().chain(std::iter::repeat(' '))) {
        if let Some(cell) = buf.cell_mut((x, y)) {
            cell.set_char(ch);
            cell.set_style(style);
        }
    }
}

/// Paint `toast` as a small box floating in `area`'s top-right corner (the
/// dialogs' frame, [`crate::overlay::dialog_frame`]): one line of text, red
/// for an error. Text too long for the area is cut with `…`; an area too
/// small for a box gets none.
fn render_toast(buf: &mut ratatui::buffer::Buffer, area: Rect, toast: &shelbi_app::toast::Toast) {
    use unicode_width::UnicodeWidthStr;
    // Two cells of margin from the area's right edge, one row from its top.
    const MARGIN_X: u16 = 2;
    const MARGIN_Y: u16 = 1;
    // A cell of padding inside the dialog frame's own, each side.
    const PAD: u16 = 1;
    const CHROME: u16 = 2 + 2 * (crate::overlay::DIALOG_PAD_X + PAD);
    let room = area.width.saturating_sub(2 * MARGIN_X);
    if room <= CHROME || area.height < 3 + MARGIN_Y {
        return;
    }
    let text_width = (toast.text.width() as u16).min(room - CHROME);
    let text = truncate_to_width(&toast.text, text_width as usize);
    let width = text_width + CHROME;
    let rect = Rect {
        x: area.right() - MARGIN_X - width,
        y: area.top() + MARGIN_Y,
        width,
        height: 3,
    };
    let p = palette();
    let fg = match toast.tone {
        shelbi_app::toast::ToastTone::Info => p.foreground,
        shelbi_app::toast::ToastTone::Error => p.red,
    };
    ratatui::widgets::Widget::render(ratatui::widgets::Clear, rect, buf);
    let content = crate::overlay::dialog_frame(buf, rect, Some(p.dialog), None);
    buf.set_stringn(
        content.x + PAD,
        content.y,
        &text,
        text_width as usize,
        Style::default().fg(fg).bg(p.dialog),
    );
}

/// `s` cut to at most `width` columns, ending in `…` when it was cut.
fn truncate_to_width(s: &str, width: usize) -> String {
    use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};
    if s.width() <= width {
        return s.to_string();
    }
    let mut out = String::new();
    let mut used = 0;
    for ch in s.chars() {
        let w = ch.width().unwrap_or(0);
        if used + w + 1 > width {
            break;
        }
        out.push(ch);
        used += w;
    }
    out.push('\u{2026}');
    out
}

fn render_notice(buf: &mut ratatui::buffer::Buffer, area: Rect, text: &str) {
    if area.height == 0 || area.width == 0 {
        return;
    }
    let y = area.top();
    let style = Style::default()
        .bg(palette().notice)
        .fg(palette().on_color);
    let label = format!(" {text} ");
    for (x, ch) in (area.left()..area.right()).zip(label.chars()) {
        if let Some(cell) = buf.cell_mut((x, y)) {
            cell.set_char(ch);
            cell.set_style(style);
        }
    }
}

// --- the background model reader -------------------------------------------

/// Read a fresh core snapshot for `project`. Runs on the core refresher thread
/// (never the UI thread): the sidebar model plus the opaque data bundles the
/// embedded board and machines views fold in. The board read goes through the
/// daemon-owned index (no per-pane `gh` sweep); machines reads the poller's
/// persisted state — both fast, disk/index reads. A slow read here never blocks
/// the event loop (the loop only polls [`refresh::Refresher::latest`]).
///
/// The activity feed is **not** read here: its title resolution is live `gh`
/// traffic that can take seconds on a large closed history, so it runs on a
/// separate refresher (see [`run_with`]) and never gates this snapshot — the fix
/// for the sidebar stalling behind a done-history hydration sweep.
fn read_snapshot(project: &str, _generation: u64) -> ShellSnapshot {
    ShellSnapshot {
        sidebar: shelbi_orchestrator::sidebar_model::read_sidebar_model(project),
        board: Some(KanbanApp::read_board_data(project)),
        activity: None,
        machines: Some(MachinesApp::read_data(project)),
        // Two small files, read on the same refresh as the sidebar, so a job
        // appears (and moves to Finished) on the shell's refresh without a
        // poll of its own.
        jobs: Some(shelbi_app::jobs::read_local(project)),
        // The Reminders screen's two small files, the same way.
        reminders: Some(shelbi_app::reminders::read_local(project)),
    }
}

// --- terminal lifecycle ----------------------------------------------------

/// Best-effort terminal restore, safe from the panic hook, the RAII guard, and
/// an explicit call.
fn restore_terminal() {
    let mut out = io::stdout();
    // The terminal's own cursor color back (a palette theme set its own).
    let _ = out.write_all(RESET_CURSOR_COLOR);
    // No picture stays over whatever has the terminal next.
    crate::kitty::wipe(&mut out);
    // On its own: crossterm's Windows backend fails this command, and a failed
    // command ends an `execute!` before the restores after it.
    let _ = execute!(out, PopKeyboardEnhancementFlags);
    let _ = execute!(
        out,
        DisableBracketedPaste,
        DisableFocusChange,
        DisableMouseCapture,
        LeaveAlternateScreen,
        Show,
    );
    let _ = disable_raw_mode();
    let _ = out.flush();
    // Give stderr back to the terminal, so an editor, a panic message or the
    // detach note reaches the user.
    stray_output::restore_stderr();
}

/// RAII terminal setup: raw mode, alternate screen, mouse/focus/paste capture,
/// and a best-effort kitty keyboard push so Shift+Enter reaches the agent where
/// the terminal supports it. Restores everything on drop and on panic.
pub(crate) struct RawGuard;

/// Raw mode, the alternate screen, mouse/focus/paste capture and the kitty
/// keyboard push: what [`RawGuard::enter`] sets up and [`restore_terminal`]
/// undoes. Also re-entered after an external editor had the terminal.
fn enter_terminal_modes() -> io::Result<()> {
    enable_raw_mode()?;
    let mut out = io::stdout();
    execute!(
        out,
        EnterAlternateScreen,
        EnableMouseCapture,
        EnableFocusChange,
        EnableBracketedPaste,
    )?;
    let _ = execute!(
        out,
        PushKeyboardEnhancementFlags(KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES)
    );
    // While the frame owns the screen, stderr goes to `tui.log`: a stray
    // write from a library or child process can't land on top of it.
    stray_output::redirect_stderr();
    Ok(())
}

/// Run the user's editor (`shelbi_state::resolve_editor`: the config's
/// `editor`, then `$EDITOR`, then vim) on `path` in the foreground: leave the
/// shell's terminal modes, wait for the editor, restore them, and force a full
/// repaint. Returns the status line to show. The loop's input reader is on
/// this thread, so nothing competes with the editor for keys. An app
/// `editor:` opens the file in the app instead (`open -a`), leaving the
/// screen as it is.
/// Run `$EDITOR` (else `$VISUAL`, else vi: `shelbi docs edit`'s rule) on a
/// document's copy and wait for it, the terminal handed over meanwhile.
fn run_docs_editor(term: &mut Terminal<CrosstermBackend<io::Stdout>>, file: &std::path::Path) -> Result<(), String> {
    let argv = shelbi_app::docs::editor_argv(
        file,
        std::env::var("EDITOR").ok().as_deref(),
        std::env::var("VISUAL").ok().as_deref(),
    );
    restore_terminal();
    let outcome = std::process::Command::new(&argv[0]).args(&argv[1..]).status();
    let _ = enter_terminal_modes();
    let _ = clear_screen(term);
    match outcome {
        Ok(status) if status.success() => Ok(()),
        Ok(status) => Err(format!("{} exited with {status}", argv[0])),
        Err(e) => Err(format!("couldn't start the editor `{}`: {e}", argv[0])),
    }
}

fn run_editor(
    term: &mut Terminal<CrosstermBackend<io::Stdout>>,
    path: &std::path::Path,
    line: Option<u32>,
) -> String {
    if let (shelbi_state::ToolChoice::App { app }, _) = shelbi_state::resolve_editor_choice() {
        let name = shelbi_state::tools::app_display_name(&app);
        return match std::process::Command::new("open").arg("-a").arg(&app).arg(path).status() {
            Ok(status) if status.success() => format!("opened {} in {name}", path.display()),
            Ok(status) => format!("open -a {name} exited with {status}"),
            Err(e) => format!("couldn't open {name}: {e}"),
        };
    }
    let editor = shelbi_state::resolve_editor();
    let mut parts = editor.split_whitespace();
    let program = parts.next().unwrap_or("vim").to_string();
    restore_terminal();
    let outcome = std::process::Command::new(&program)
        .args(parts)
        .args(shelbi_state::tools::editor_args_at_line(&program, &path.to_string_lossy(), line))
        .status();
    let _ = enter_terminal_modes();
    let _ = clear_screen(term);
    match outcome {
        Ok(status) if status.success() => format!("edited {}", path.display()),
        Ok(status) => format!("{program} exited with {status}"),
        Err(e) => format!("couldn't start the editor `{editor}`: {e}"),
    }
}

impl RawGuard {
    pub(crate) fn enter() -> Result<Self> {
        enter_terminal_modes()?;
        let prev = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            restore_terminal();
            prev(info);
        }));
        Ok(RawGuard)
    }
}

impl Drop for RawGuard {
    fn drop(&mut self) {
        restore_terminal();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use shelbi_app::view::{NavItem, WorkspaceRow};
    use shelbi_state::ThemePreference;

    // Settings ▸ Keybindings through the real event path (`tests/keybindings.rs`).
    mod keybindings;
    pub(super) use keybindings::MemKeys;
    // Stray stderr and the full repaint (`tests/stray_output.rs`).
    mod stray_output;
    // Contact Us opened, typed into and sent (`tests/feedback.rs`).
    mod feedback;
    // New task opened from the board and the palette, and created
    // (`tests/new_task.rs`).
    mod new_task;
    // Shelbi's own diff in a review and a workspace (`tests/diff_view.rs`).
    mod diff_view;
    // The Documentation: its nav row, tree, document and editor (`tests/docs.rs`).
    mod docs;
    // Settings ▸ Issues' Board rules: the list and the rule editor
    // (`tests/board_rules.rs`).
    mod board_rules;
    // A resize between layout and draw never panics (`tests/resize.rs`).
    mod resize;
    // Split panes: keys, mouse, sessions and the catalog rows
    // (`tests/panes.rs`).
    mod panes;
    // A full repaint never asks where the cursor is (`tests/cursor_query.rs`).
    mod cursor_query;

    #[test]
    fn orchestrator_view_names_the_supervisor_failure_while_down() {
        let orch = SessionRef::Orchestrator;
        let status = Some("supervisor gave up: spawn refused");
        let notice = orchestrator_down_notice(Some(&orch), &MainState::Connecting(&orch), status)
            .expect("a down orchestrator with a supervisor report names it");
        assert!(notice.contains("supervisor gave up: spawn refused"), "{notice}");
        assert!(
            orchestrator_down_notice(Some(&orch), &MainState::GaveUp("boom"), status).is_some(),
            "the client's own give-up defers to the supervisor's reason",
        );
        // No report, or not the orchestrator: the normal placeholder stands.
        assert_eq!(orchestrator_down_notice(Some(&orch), &MainState::Connecting(&orch), None), None);
        let ws = SessionRef::Workspace("alpha".into());
        assert_eq!(orchestrator_down_notice(Some(&ws), &MainState::Connecting(&ws), status), None);
        assert_eq!(orchestrator_down_notice(None, &MainState::Empty, status), None);
    }

    struct NoopConnector;
    impl session::Connector for NoopConnector {
        fn connect(
            &self,
            _p: &str,
            _t: &SessionRef,
        ) -> Result<session::Connected, session::ConnectFailure> {
            Err(session::ConnectFailure::Message("no session in tests".into()))
        }
    }

    /// A connector that reports every workspace target as idle, with the given
    /// identity — for the idle-workspace-open tests (`rt-tui-idle-workspace-open`).
    struct IdleWorkspaceConnector {
        machine: String,
        branch: Option<String>,
    }
    impl session::Connector for IdleWorkspaceConnector {
        fn connect(
            &self,
            _p: &str,
            target: &SessionRef,
        ) -> Result<session::Connected, session::ConnectFailure> {
            match target {
                SessionRef::Workspace(name) => {
                    Err(session::ConnectFailure::Idle(session::IdleInfo {
                        name: name.clone(),
                        machine: self.machine.clone(),
                        branch: self.branch.clone(),
                    }))
                }
                _ => Err(session::ConnectFailure::Message("no session in tests".into())),
            }
        }
    }

    fn test_state() -> ShellState {
        test_state_with_connector(Arc::new(NoopConnector))
    }

    /// A [`WorkersFactory`] that resolves no SHELBI_HOME and opens no hub socket:
    /// a refresher whose reader returns an empty snapshot and dummy, immediately-
    /// closed receivers with no subscriber threads. Installed on every test state
    /// so a `switch_project` under `cfg(test)` rebuilds a safe bundle instead of
    /// the production one. Each build appends the requested project to `log`, so a
    /// test can assert the refresh source follows the current project.
    fn recording_workers_factory(log: Arc<Mutex<Vec<String>>>) -> WorkersFactory {
        Arc::new(move |project: &str| {
            log.lock().unwrap().push(project.to_string());
            let refresher = refresh::spawn(|_g| ShellSnapshot {
                sidebar: None,
                board: None,
                activity: None,
                machines: None,
                jobs: None,
                reminders: None,
            });
            // The activity refresher tags its read with the project, so a test can
            // read back (via `latest_activity`) which project it followed.
            let proj = project.to_string();
            let activity_refresher =
                refresh::spawn(move |_g| ActivityData::tagged_for_test(&proj));
            // The closed refresher touches no backend in tests — an empty page.
            let closed_refresher = refresh::spawn(|_g| Err("unread".to_string()));
            let (_ctx, change_rx) = std::sync::mpsc::channel();
            let (_ltx, layout_rx) = std::sync::mpsc::channel();
            ProjectWorkers {
                refresher,
                activity_refresher,
                closed_refresher,
                changelog_refresher: refresh::spawn(|_g| None),
                change_rx,
                connected: Arc::new(AtomicBool::new(true)),
                layout_rx,
                _changes: None,
                _layout_sub: None,
            }
        })
    }

    /// A snapshot whose sidebar names `project`, so a test can tell which
    /// project's refresher produced it.
    fn tagged_snapshot(project: &str) -> ShellSnapshot {
        ShellSnapshot {
            sidebar: Some(SidebarModel {
                project_label: project.to_string(),
                nav: vec![],
                workspaces: vec![],
                reviews: vec![],
                config_error: None,
                board_loading: false,
                board_failed: false,
                collapsed_machines: Default::default(),
                board_banner: None,
                daemon_version_line: None,
                daemon_version_mismatch: false,
                status_line: String::new(),
                zen_mode: shelbi_state::ZenModeState::Off,
                unread_errors: 0,
                session_lost: None,
                orchestrator_status: None,
                active_jobs: 0,
                running_jobs: Vec::new(),
                running_sims: Vec::new(),
                review_bumps: Vec::new(),
            }),
            board: None,
            activity: None,
            machines: None,
            jobs: None,
            reminders: None,
        }
    }

    fn test_state_with_connector(connector: Arc<dyn session::Connector>) -> ShellState {
        let caps = Caps {
            kitty: true,
            truecolor: true,
            nested: None,
            emoji: true,
        };
        let mut st = ShellState::new("proj", connector, caps);
        // Keep `switch_project` (and any startup) from touching the hub socket or
        // resolving SHELBI_HOME in tests. Tests that care about which project the
        // refresher follows install their own recording factory + log.
        st.make_workers = recording_workers_factory(Arc::new(Mutex::new(Vec::new())));
        st.apply_snapshot(ShellSnapshot {
            sidebar: Some(SidebarModel {
                project_label: "proj".into(),
                nav: vec![
                    NavItem {
                        label: "Orchestrator".into(),
                        view: View::Session("orch".into()),
                    },
                    NavItem {
                        label: "Issues".into(),
                        view: View::Issues,
                    },
                    NavItem {
                        label: "Activity".into(),
                        view: View::Activity,
                    },
                ],
                workspaces: vec![WorkspaceRow {
                    name: "alpha".into(),
                    machine: "hub".into(),
                    is_remote: false,
                    current_task: None,
                    agent: None,
                    badge: shelbi_app::view::WorkspaceBadge::Idle,
                    pause_reason: None,
                    pause_detail: None,
                    waiting_on: None,
                }],
                reviews: vec![],
                config_error: None,
                board_loading: false,
                board_failed: false,
                collapsed_machines: Default::default(),
                board_banner: None,
                daemon_version_line: None,
                daemon_version_mismatch: false,
                status_line: String::new(),
                zen_mode: shelbi_state::ZenModeState::Off,
                unread_errors: 0,
                session_lost: None,
                orchestrator_status: None,
                active_jobs: 0,
                running_jobs: Vec::new(),
                running_sims: Vec::new(),
                review_bumps: Vec::new(),
            }),
            board: None,
            activity: None,
            machines: None,
            jobs: None,
            reminders: None,
        });
        st
    }

    #[test]
    fn ctrl_space_opens_the_palette_from_the_terminal_view() {
        // rt-tui-overlays replaces the interim focus-toggle: Ctrl+Space from a
        // focused terminal view opens the command palette overlay.
        let mut st = test_state();
        st.client.focus_main();
        assert!(st.overlay.is_none());
        st.handle_key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::CONTROL));
        assert!(
            matches!(st.overlay, Some(ActiveOverlay::Palette(_))),
            "Ctrl+Space opens the palette"
        );
    }

    #[test]
    fn ctrl_space_opens_the_palette_from_the_sidebar_too() {
        let mut st = test_state();
        st.client.focus_sidebar();
        st.handle_key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::CONTROL));
        assert!(matches!(st.overlay, Some(ActiveOverlay::Palette(_))));
    }

    #[test]
    fn palette_esc_returns_to_the_agent_and_tab_focuses_the_sidebar() {
        // Esc closes the palette and returns focus to the main terminal view.
        let mut st = test_state();
        st.client.focus_main();
        st.handle_key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::CONTROL));
        assert!(st.overlay.is_some());
        st.handle_event(Event::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)));
        assert!(st.overlay.is_none(), "Esc closes the palette");
        assert!(st.focus_is_main(), "focus returns to the agent");

        // Tab closes the palette and moves focus to the sidebar.
        st.handle_key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::CONTROL));
        assert!(st.overlay.is_some());
        st.handle_event(Event::Key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE)));
        assert!(st.overlay.is_none(), "Tab closes the palette");
        assert_eq!(st.client.focus(), Focus::Sidebar, "Tab moves focus to the sidebar");
    }

    #[test]
    fn ctrl_h_focuses_the_sidebar_and_ctrl_l_the_main_pane() {
        // The vim-style focus moves work from either side, from any main view.
        let mut st = test_state();
        st.client.focus_main();
        // Ctrl+H (Char('h') + CONTROL) moves focus left to the nav sidebar.
        st.handle_key(KeyEvent::new(KeyCode::Char('h'), KeyModifiers::CONTROL));
        assert_eq!(st.client.focus(), Focus::Sidebar, "Ctrl+H focuses the sidebar");
        // Ctrl+L moves focus right to the main pane.
        st.handle_key(KeyEvent::new(KeyCode::Char('l'), KeyModifiers::CONTROL));
        assert_eq!(st.client.focus(), Focus::Main, "Ctrl+L focuses the main pane");
    }

    #[test]
    fn focus_move_to_the_pane_that_already_has_focus_is_a_noop() {
        let mut st = test_state();
        st.client.focus_sidebar();
        st.handle_key(KeyEvent::new(KeyCode::Char('h'), KeyModifiers::CONTROL));
        assert_eq!(st.client.focus(), Focus::Sidebar);
        st.client.focus_main();
        st.handle_key(KeyEvent::new(KeyCode::Char('l'), KeyModifiers::CONTROL));
        assert_eq!(st.client.focus(), Focus::Main);
    }

    #[test]
    fn ctrl_h_j_k_and_l_resolve_to_the_focus_moves() {
        use shelbi_app::panes::Direction;
        let st = test_state();
        let ctrl = |c| st.focus_move_action(&KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL));
        assert_eq!(ctrl('h'), Some(Direction::Left));
        assert_eq!(ctrl('j'), Some(Direction::Down));
        assert_eq!(ctrl('k'), Some(Direction::Up));
        assert_eq!(ctrl('l'), Some(Direction::Right));
    }

    #[test]
    fn backspace_and_enter_are_never_mistaken_for_a_focus_move() {
        // On a terminal without keyboard enhancement Ctrl+H arrives as
        // Backspace; it must not steal focus, and plain Backspace stays a
        // session key. The action only matches the unambiguous Char('h') +
        // CONTROL form, so every Backspace shape resolves to no focus move.
        // Ctrl+J arrives as Char('j') + CONTROL either way (LF in raw mode);
        // Enter is CR, its own key, with the kitty protocol or without.
        let st = test_state();
        assert!(
            st.focus_move_action(&KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE))
                .is_none(),
            "plain Backspace is not a focus move",
        );
        assert!(
            st.focus_move_action(&KeyEvent::new(KeyCode::Backspace, KeyModifiers::CONTROL))
                .is_none(),
            "Ctrl+Backspace is not Ctrl+H either",
        );
        for mods in [KeyModifiers::NONE, KeyModifiers::CONTROL, KeyModifiers::SHIFT] {
            assert!(
                st.focus_move_action(&KeyEvent::new(KeyCode::Enter, mods)).is_none(),
                "Enter ({mods:?}) is not Ctrl+J",
            );
        }
    }

    #[test]
    fn focus_moves_stay_within_an_open_review() {
        // While a review owns the main area the moves step between its panel
        // and content view, never out to the nav sidebar: client focus stays
        // on the main pane (`rt-tui-review`).
        let mut st = test_state();
        st.main_view = MainView::Review("t-1".into());
        st.review = Some(ReviewInterface::new(
            "proj",
            st.connector.clone(),
            "t-1",
            "review-1",
            "/wt",
            "Vim",
            true,
            None,
        ));
        st.client.focus_main();
        // Ctrl+H targets the review panel; client focus stays on main.
        st.handle_key(KeyEvent::new(KeyCode::Char('h'), KeyModifiers::CONTROL));
        assert_eq!(st.client.focus(), Focus::Main, "focus never leaves the review");
        assert!(
            !st.review.as_ref().unwrap().content_focused(),
            "the panel holds focus after Ctrl+H",
        );
        // Ctrl+L targets the content view. With no live content it stays on
        // the panel (the same guard Tab uses) but never leaves the review.
        st.handle_key(KeyEvent::new(KeyCode::Char('l'), KeyModifiers::CONTROL));
        assert_eq!(st.client.focus(), Focus::Main);
    }

    #[test]
    fn show_description_opens_the_task_popover_over_the_live_review() {
        // The review panel's More / `m` yields ReviewAction::ShowDescription,
        // which opens the board's task-detail popover over the main area with
        // the reviewed task's body — and the review (its content session) stays
        // loaded underneath.
        let mut st = test_state();
        st.main_view = MainView::Review("t-1".into());
        let ts = chrono::Utc::now();
        let task = shelbi_state::IssueFile {
            task: shelbi_core::Issue {
                id: "t-1".into(),
                title: "Cold-start cache".into(),
                column: shelbi_core::Column::review(),
                priority: 2,
                assigned_to: None,
                workflow: None,
                branch: None,
                pr: None,
                depends_on: Vec::new(),
                prefers_machine: None,
                zen: None,
                launch: None,
                created_at: ts,
                updated_at: ts,
                params: Default::default(),
            },
            body: "## Summary\n\nWarm the application cache during startup.".into(),
            tracker_assignees: Vec::new(),
            home: shelbi_state::IssueHome::Local,
        };
        st.review = Some(ReviewInterface::new(
            "proj",
            st.connector.clone(),
            "t-1",
            "review-1",
            "/wt",
            "Vim",
            true,
            Some(task),
        ));
        assert!(st.overlay.is_none(), "no overlay before More");
        st.apply_review_action(ReviewAction::ShowDescription);
        match &st.overlay {
            Some(ActiveOverlay::TaskDescription { task, .. }) => {
                assert_eq!(task.task.title, "Cold-start cache");
                assert!(task.body.contains("Warm the application cache"));
            }
            _ => panic!("ShowDescription must open the task-description overlay"),
        }
        assert!(st.review.is_some(), "the review stays loaded under the popover");
    }

    #[test]
    fn palette_lists_the_registry_commands_from_the_sidebar_model() {
        // The open palette's entries come from the shelbi-app command registry,
        // built from the shell's sidebar model — so the nav views, the Zen
        // toggle, and the error-log action are all reachable on an empty query.
        // Workspaces are hidden until the user types (they carry
        // `hidden_until_query`), so the empty-query default list leaves them out
        // but a matching query surfaces them.
        let mut st = test_state();
        st.open_palette();
        {
            let Some(ActiveOverlay::Palette(p)) = &st.overlay else {
                panic!("palette should be open");
            };
            let ids: Vec<String> = p.results().into_iter().map(|(e, _)| e.id).collect();
            assert!(ids.contains(&"view:tasks".to_string()), "Issues view reachable");
            assert!(
                ids.contains(&"action:toggle-zen".to_string()),
                "Zen toggle reachable"
            );
            assert!(
                ids.contains(&"action:error-log".to_string()),
                "error log reachable"
            );
            assert!(
                !ids.contains(&"workspace:alpha".to_string()),
                "an empty query must not list workspaces"
            );
        }

        // Typing a query that matches the workspace surfaces it in the results.
        {
            let Some(ActiveOverlay::Palette(p)) = &mut st.overlay else {
                panic!("palette should be open");
            };
            for c in "alp".chars() {
                p.handle_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE), None);
            }
            let ids: Vec<String> = p.results().into_iter().map(|(e, _)| e.id).collect();
            assert!(
                ids.contains(&"workspace:alpha".to_string()),
                "typing a matching query surfaces the workspace, got: {ids:?}"
            );
        }
    }

    #[test]
    fn sidebar_arrows_tab_and_enter_navigate_and_activate() {
        let mut st = test_state();
        st.client.focus_sidebar();
        assert_eq!(st.selection(), 0, "starts on Chat");
        st.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        assert_eq!(st.selection(), 1, "Down → Issues");
        st.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
        assert_eq!(st.selection(), 2, "Tab → Activity");
        // Enter opens the selected native view and moves focus to the main area.
        st.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(matches!(st.main_view, MainView::Native(View::Activity)));
        assert_eq!(st.client.focus(), Focus::Main);
    }

    #[test]
    fn sidebar_j_and_k_move_the_selection_without_opening_or_focusing_main() {
        // j/k mirror Down/Up: they move the selection only. Focus stays on the
        // sidebar and the main view is untouched until the row is opened.
        let mut st = test_state();
        // Open Issues so there is a concrete main view to watch, then step back
        // to the sidebar to navigate.
        st.show(RowTarget::Native(View::Issues));
        st.client.focus_sidebar();
        assert_eq!(st.selection(), 0, "starts on Chat");
        st.handle_key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE));
        assert_eq!(st.selection(), 1, "j → Issues");
        st.handle_key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE));
        assert_eq!(st.selection(), 2, "j → Activity");
        st.handle_key(KeyEvent::new(KeyCode::Char('k'), KeyModifiers::NONE));
        assert_eq!(st.selection(), 1, "k → Issues");
        assert_eq!(
            st.client.focus(),
            Focus::Sidebar,
            "navigation keeps focus on the sidebar",
        );
        assert!(
            matches!(st.main_view, MainView::Native(View::Issues)),
            "navigation does not change what the main area shows",
        );
    }

    #[test]
    fn space_opens_the_selected_row_and_focuses_main() {
        // Space is an open key, exactly like Enter: it opens the selected row
        // and moves focus to the main area.
        let mut st = test_state();
        st.client.focus_sidebar();
        st.handle_key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE)); // Issues
        st.handle_key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE));
        assert!(matches!(st.main_view, MainView::Native(View::Issues)));
        assert_eq!(st.client.focus(), Focus::Main, "Space opens and focuses main");

        // Space on a session row attaches its session and also focuses main.
        // Opening focused main, so step back to the sidebar to navigate.
        st.client.focus_sidebar();
        st.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE)); // Activity
        st.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE)); // alpha
        st.handle_key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE));
        assert!(matches!(st.main_view, MainView::Session));
        assert_eq!(st.client.focus(), Focus::Main);
    }

    #[test]
    fn issues_and_activity_open_in_the_main_area_from_the_sidebar() {
        // Machines moved to the palette; the sidebar nav is Chat / Issues /
        // Activity only (parity with main). The three-item nav is what
        // `test_state` already carries.
        let mut st = test_state();
        st.client.focus_sidebar();
        // Rows: 0 Chat, 1 Issues, 2 Activity, 3 alpha.
        st.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE)); // Issues
        st.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(matches!(st.main_view, MainView::Native(View::Issues)));
        assert_eq!(st.client.view(), &View::Issues, "the view is recorded for the project");

        // Opening moved focus to the main area, so step back to the sidebar
        // before navigating again (Ctrl+L→sidebar is the user's way back).
        st.client.focus_sidebar();
        st.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE)); // Activity
        st.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(matches!(st.main_view, MainView::Native(View::Activity)));

        // No sidebar row routes to the Machines view any more.
        let view = st.sidebar_view().expect("sidebar built");
        assert!(
            (0..view.selectable_count())
                .filter_map(|i| view.target_at(i))
                .all(|t| t != RowTarget::Native(View::Machines)),
            "the Machines view is not reachable from the sidebar nav"
        );
    }

    #[test]
    fn the_palette_hovers_runs_and_closes_by_mouse_through_the_shell() {
        // The live path: `handle_event` → the overlay's `handle_mouse` →
        // the palette, against the rect the frame drew it in.
        use crossterm::event::{MouseEvent, MouseEventKind};
        let mut st = test_state();
        let mut term = Terminal::new(ratatui::backend::TestBackend::new(120, 60)).unwrap();
        draw_frame(&mut term, &mut st).unwrap();
        st.open_palette();
        draw_frame(&mut term, &mut st).unwrap();
        let palette = |st: &ShellState| -> (Rect, usize, Vec<String>) {
            let Some(ActiveOverlay::Palette(p)) = &st.overlay else {
                panic!("the palette is open");
            };
            let ids = p.results().into_iter().map(|(e, _)| e.id).collect();
            (p.overlay_rect(st.full_area()), p.selected(), ids)
        };
        let (rect, _, ids) = palette(&st);
        let at = ids.iter().position(|id| id == "view:machines").expect("the palette lists Machines");
        // Machines' label, inside the panel (the sidebar names it too).
        let buf = term.backend().buffer().clone();
        let (x, y) = (rect.y..rect.y + rect.height)
            .find_map(|y| {
                let row: String = (rect.x..rect.x + rect.width).map(|x| buf[(x, y)].symbol().to_string()).collect();
                row.find("Machines").map(|i| (rect.x + row[..i].chars().count() as u16, y))
            })
            .expect("Machines is drawn in the panel");
        let mouse = |kind, column, row| Event::Mouse(MouseEvent { kind, column, row, modifiers: KeyModifiers::NONE });

        st.handle_event(mouse(MouseEventKind::Moved, x, y));
        assert_eq!(palette(&st).1, at, "hovering Machines selects it");
        // A click outside the panel closes it, as Escape does.
        st.handle_event(mouse(MouseEventKind::Down(crossterm::event::MouseButton::Left), 0, rect.y + rect.height + 1));
        assert!(st.overlay.is_none(), "an outside click closes the palette");
        assert!(!matches!(st.main_view, MainView::Native(View::Machines)));

        // Reopened, a click on the row runs it.
        st.open_palette();
        draw_frame(&mut term, &mut st).unwrap();
        st.handle_event(mouse(MouseEventKind::Down(crossterm::event::MouseButton::Left), x, y));
        assert!(st.overlay.is_none(), "running a result closes the palette");
        assert!(
            matches!(st.main_view, MainView::Native(View::Machines)),
            "the click ran Machines, as Enter would"
        );
    }

    #[test]
    fn machines_opens_from_the_command_palette() {
        // Requirement: Ctrl+P → Machines opens the Machines view even though it
        // has no sidebar nav row.
        let mut st = test_state();
        st.open_palette();
        let entry = {
            let Some(ActiveOverlay::Palette(p)) = &st.overlay else {
                panic!("palette should be open");
            };
            p.results()
                .into_iter()
                .map(|(e, _)| e)
                .find(|e| e.id == "view:machines")
                .expect("palette lists a Machines command")
        };
        st.run_entry(&entry);
        assert!(
            matches!(st.main_view, MainView::Native(View::Machines)),
            "running the palette's Machines command shows the Machines view"
        );
        assert_eq!(st.client.view(), &View::Machines);
    }

    #[test]
    fn typing_jobs_in_the_palette_opens_the_jobs_screen() {
        use shelbi_app::jobs::{JobsRead, EMPTY_TEXT};
        use shelbi_state::awareness::{Job, JobKind};
        let mut st = test_state();
        st.open_palette();
        for c in "Jobs".chars() {
            type_key(&mut st, c);
        }
        let Some(ActiveOverlay::Palette(p)) = &st.overlay else {
            panic!("the palette is open");
        };
        assert_eq!(p.results()[p.selected()].0.id, "view:jobs", "typing Jobs offers the Jobs screen first");
        press(&mut st, KeyCode::Enter);
        assert!(matches!(st.main_view, MainView::Native(View::Jobs)));
        assert_eq!(st.client.view(), &View::Jobs);

        // A job lands on the shell's refresh, and goes when it finishes.
        let snapshot = |jobs: Vec<Job>| ShellSnapshot {
            sidebar: None,
            board: None,
            activity: None,
            machines: None,
            jobs: Some(JobsRead::Jobs { running: jobs, finished: vec![], tails: Default::default() }),
            reminders: None,
        };
        let job = Job {
            id: "j1".into(),
            kind: JobKind::Command,
            target: "sleep 60".into(),
            label: Some("x".into()),
            started_at: chrono::Utc::now(),
            runner_pid: Some(4242),
            estimate: None,
            next_alert_at: None,
            started_by: None,
            started_in: None,
            remote: None,
        };
        let mut term = Terminal::new(ratatui::backend::TestBackend::new(120, 30)).unwrap();
        st.apply_snapshot(snapshot(vec![job]));
        draw_frame(&mut term, &mut st).unwrap();
        let screen = screen_text(&term);
        assert!(screen.contains("Description") && screen.contains("sleep 60"), "{screen}");
        assert!(screen.contains("Running"), "{screen}");
        st.apply_snapshot(snapshot(vec![]));
        draw_frame(&mut term, &mut st).unwrap();
        let screen = screen_text(&term);
        assert!(screen.contains(EMPTY_TEXT), "{screen}");
        assert!(!screen.contains("sleep 60"), "{screen}");
    }

    #[test]
    fn reminders_waits_for_a_query_in_the_palette_then_opens_its_screen() {
        use shelbi_app::reminders::{RemindersRead, EMPTY_TEXT};
        use shelbi_state::awareness::{FiredReminder, Reminder};
        let mut st = test_state();
        st.open_palette();
        {
            let Some(ActiveOverlay::Palette(p)) = &st.overlay else {
                panic!("the palette is open");
            };
            let blank: Vec<String> = p.results().into_iter().map(|(e, _)| e.id).collect();
            assert!(!blank.contains(&"view:reminders".to_string()), "not in the default list: {blank:?}");
            assert!(blank.contains(&"view:jobs".to_string()), "the other views are: {blank:?}");
        }
        for c in "rem".chars() {
            type_key(&mut st, c);
        }
        let Some(ActiveOverlay::Palette(p)) = &st.overlay else {
            panic!("the palette is open");
        };
        assert_eq!(p.results()[p.selected()].0.id, "view:reminders", "typing rem offers Reminders first");
        press(&mut st, KeyCode::Enter);
        assert!(matches!(st.main_view, MainView::Native(View::Reminders)));
        assert_eq!(st.client.view(), &View::Reminders);

        // A reminder lands on the shell's refresh, fires, and goes.
        let snapshot = |read: RemindersRead| ShellSnapshot {
            sidebar: None,
            board: None,
            activity: None,
            machines: None,
            jobs: None,
            reminders: Some(read),
        };
        let now = chrono::Utc::now();
        let reminder = Reminder {
            id: "r1".into(),
            due_at: now + chrono::Duration::minutes(30),
            text: "check the tap PR".into(),
            created_at: now,
            every: None,
        };
        let mut term = Terminal::new(ratatui::backend::TestBackend::new(120, 30)).unwrap();
        st.apply_snapshot(snapshot(RemindersRead::Reminders { pending: vec![reminder.clone()], fired: vec![] }));
        draw_frame(&mut term, &mut st).unwrap();
        let screen = screen_text(&term);
        assert!(screen.contains("check the tap PR") && screen.contains("Pending"), "{screen}");
        assert!(screen.contains("in 29m") || screen.contains("in 30m"), "{screen}");
        // Enter opens its sheet; c asks for the cancel.
        press(&mut st, KeyCode::Enter);
        draw_frame(&mut term, &mut st).unwrap();
        assert!(screen_text(&term).contains("c cancel reminder"), "{}", screen_text(&term));
        press(&mut st, KeyCode::Esc);
        assert!(!st.reminders.sheet_open());
        st.apply_snapshot(snapshot(RemindersRead::Reminders {
            pending: vec![],
            fired: vec![FiredReminder::fired(&reminder, now)],
        }));
        draw_frame(&mut term, &mut st).unwrap();
        let screen = screen_text(&term);
        assert!(screen.contains("Fired") && screen.contains("fired just now"), "{screen}");
        st.apply_snapshot(snapshot(RemindersRead::Reminders { pending: vec![], fired: vec![] }));
        draw_frame(&mut term, &mut st).unwrap();
        assert!(screen_text(&term).contains(EMPTY_TEXT), "{}", screen_text(&term));
    }

    #[test]
    fn the_palettes_reject_entry_asks_for_a_reason() {
        // The registry's `action:reject-review:<id>` carries no reason, so the
        // shell opens the reject prompt for that task instead of sending it.
        let mut st = test_state();
        st.run_entry(&shelbi_palette::Entry {
            id: "action:reject-review:T-7".into(),
            label: "Reject Fix it".into(),
            kind: shelbi_palette::EntryKind::Action,
            subtitle: None,
            shortcut: None,
            decoration: None,
            hidden_until_query: true,
        });
        assert!(
            matches!(&st.overlay, Some(ActiveOverlay::RejectReason { task_id, .. }) if task_id == "T-7"),
            "the reject prompt opens for the task"
        );
    }

    #[test]
    fn restoring_the_machines_view_works_and_the_nav_has_no_machines_row() {
        // A persisted `machines` view (ClientState) restores into the main area,
        // and because Machines is palette-only the sidebar nav highlights no row
        // as the Machines view.
        let mut st = test_state();
        st.apply_restored_view(View::Machines);
        assert!(
            matches!(st.main_view, MainView::Native(View::Machines)),
            "the remembered Machines view restores into the main area"
        );
        let view = st.sidebar_view().expect("sidebar built");
        let nav_targets: Vec<_> = (0..view.selectable_count())
            .filter_map(|i| view.target_at(i))
            .collect();
        assert!(
            !nav_targets.contains(&RowTarget::Native(View::Machines)),
            "no sidebar row routes to the Machines view, got: {nav_targets:?}"
        );
    }

    #[test]
    fn clicking_a_nav_item_opens_it_and_moves_focus_to_main() {
        // The live regression: a mouse click on a nav row opened the view but
        // left keyboard focus on the sidebar, so the next keystroke kept driving
        // the sidebar instead of the opened view. Drive the real mouse event path
        // (`handle_event` → `handle_mouse` → `handle_sidebar_mouse`) at the row's
        // rendered coordinates, then confirm a following key reaches the main
        // view — the exact sequence unit tests calling `handle_key` never
        // exercised.
        let mut st = test_state();
        // Lay the shell out as a draw would: a 28-col sidebar beside a 92-col
        // main area, 40 rows tall (`handle_mouse` routes on these rects, and the
        // sidebar hit map is derived from the sidebar rect).
        st.sidebar_rect = Rect::new(0, 0, 28, 40);
        st.main_rect = Rect::new(28, 0, 92, 40);
        // The user has tabbed into the nav, so focus starts on the sidebar.
        st.client.focus_sidebar();

        // The nav block renders two-row bleed pills below the 4-row header: the
        // label for nav item `k` sits on row `4 + 2k + 1`. Rows are Orchestrator
        // (k=0 → row 5), Issues (k=1 → row 7), Changelog (k=2 → row 9). Click the
        // Issues label.
        st.handle_event(Event::Mouse(left_click(5, 7)));
        assert!(
            matches!(st.main_view, MainView::Native(View::Issues)),
            "the click opened the Issues view",
        );
        assert_eq!(
            st.client.focus(),
            Focus::Main,
            "the click moved keyboard focus to the main area",
        );

        // The next keystroke must drive the main view, not the sidebar: a
        // sidebar-nav key (Down) must leave the sidebar selection untouched.
        let sel_before = st.selection();
        st.handle_event(Event::Key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE)));
        assert_eq!(
            st.selection(),
            sel_before,
            "with focus on main, a nav key no longer moves the sidebar selection",
        );
    }

    /// A synthetic left-click at `(col, row)` in absolute terminal coordinates.
    fn left_click(col: u16, row: u16) -> crossterm::event::MouseEvent {
        use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: col,
            row,
            modifiers: KeyModifiers::NONE,
        }
    }

    /// A synthetic left-button drag to `(col, row)` (button held, moving).
    fn drag_left(col: u16, row: u16) -> crossterm::event::MouseEvent {
        use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
        MouseEvent {
            kind: MouseEventKind::Drag(MouseButton::Left),
            column: col,
            row,
            modifiers: KeyModifiers::NONE,
        }
    }

    /// A synthetic left-button release at `(col, row)`.
    fn up_left(col: u16, row: u16) -> crossterm::event::MouseEvent {
        use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
        MouseEvent {
            kind: MouseEventKind::Up(MouseButton::Left),
            column: col,
            row,
            modifiers: KeyModifiers::NONE,
        }
    }

    /// A temp `SHELBI_HOME` for a test that reads or writes global state;
    /// unique per call so parallel tests don't collide (callers still hold
    /// `ENV_LOCK` around the env mutation).
    fn temp_home(tag: &str) -> std::path::PathBuf {
        let home = std::env::temp_dir().join(format!(
            "shelbi-shell-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&home).unwrap();
        home
    }

    /// A home whose `tailscale` counts its runs, read by the shell's real look
    /// for it, for the smoke test: with the setting off, nothing in the TUI may
    /// run it, whatever later work adds. Dropped, the home is put back.
    struct CountedTailscale {
        home: PathBuf,
        before: Option<std::ffi::OsString>,
        tailscale: shelbi_state::test_support::CountingTailscale,
        _env: std::sync::MutexGuard<'static, ()>,
    }

    impl CountedTailscale {
        fn off() -> Self {
            let env = crate::test_support::ENV_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let home = temp_home("tailscale");
            let before = std::env::var_os("SHELBI_HOME");
            std::env::set_var("SHELBI_HOME", &home);
            let tailscale = shelbi_state::test_support::CountingTailscale::install(&home, false);
            CountedTailscale { home, before, tailscale, _env: env }
        }

        /// Open Settings on `page` and let the look for Tailscale it starts land.
        fn look(&self, st: &mut ShellState, page: SettingsPage) {
            let (tx, rx) = std::sync::mpsc::channel();
            st.tailscale_reader = Arc::new(move || {
                let reading = shelbi_app::settings::tailscale::read(&|_, _| None);
                tx.send(()).unwrap();
                reading
            });
            assert!(!st.settings_open());
            st.open_settings_at(Some(page));
            st.poll_settings();
            rx.recv_timeout(Duration::from_secs(30)).unwrap_or_else(|_| panic!("{page:?} looks for Tailscale"));
            // The read is in; its message follows at once.
            while st.settings.looking_for_tailscale() {
                st.poll_settings();
                std::thread::sleep(Duration::from_millis(2));
            }
            st.leave_settings();
        }

        /// After the shell has done all it does: nothing ran `tailscale`,
        /// though what it looks for is there to run.
        fn check(self, st: &mut ShellState) {
            self.look(st, SettingsPage::General);
            self.look(st, SettingsPage::Workspaces);
            // What the Connect dialog and Add machine ask for when they open.
            assert!(shelbi_app::launch::tailnet_peers(None).is_empty());
            assert_eq!(self.tailscale.runs(), [""; 0]);
            // That it would count a run: the stub is `#!/bin/sh`, which
            // Windows can't start.
            if cfg!(unix) {
                self.tailscale.set(true);
                self.look(st, SettingsPage::General);
                assert_eq!(self.tailscale.runs().len(), 1, "it counts: on, the same look runs it");
            }
        }
    }

    impl Drop for CountedTailscale {
        fn drop(&mut self) {
            match self.before.take() {
                Some(home) => std::env::set_var("SHELBI_HOME", home),
                None => std::env::remove_var("SHELBI_HOME"),
            }
            let _ = std::fs::remove_dir_all(&self.home);
        }
    }

    /// Run `body` in a temp `SHELBI_HOME` with the Zen intro already seen and
    /// the hub socket pointed into that home (no test probes the real hub).
    fn in_zen_home(tag: &str, body: impl FnOnce(&std::path::Path)) {
        let _g = crate::test_support::ENV_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let home = temp_home(tag);
        let saved_sock = std::env::var_os("SHELBI_HUB_SOCK");
        std::env::set_var("SHELBI_HOME", &home);
        std::env::set_var("SHELBI_HUB_SOCK", home.join("hub.sock"));
        // No daemon runs here: the toggle's state writes are made in-process
        // by the function the daemon runs for them.
        shelbi_app::state_write::test_support::write_locally_with(std::sync::Arc::new(
            shelbi_orchestrator::state_write::apply,
        ));
        shelbi_state::mark_zen_intro_seen().unwrap();
        body(&home);
        match saved_sock {
            Some(v) => std::env::set_var("SHELBI_HUB_SOCK", v),
            None => std::env::remove_var("SHELBI_HUB_SOCK"),
        }
        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    /// Wait for the pending off-thread job to land.
    fn land_job(st: &mut ShellState) {
        let deadline = Instant::now() + crate::TEST_WAIT;
        while Instant::now() < deadline {
            if st.poll_job() {
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("the job never came back");
    }

    fn zen_mode(project: &str) -> shelbi_state::ZenModeState {
        shelbi_state::read_state(project).unwrap().zen_mode
    }

    #[test]
    fn toggling_zen_from_the_palette_prints_no_status_line() {
        // The sidebar's ZEN MODE ON band is the indicator: neither direction
        // leaves a line under the session, nor a "working…" one while it runs,
        // and the sidebar refreshes so the band follows at once.
        in_zen_home("zen-toggle", |_| {
            let mut st = test_state();
            st.status = None;
            for want in [shelbi_state::ZenModeState::On, shelbi_state::ZenModeState::Off] {
                let refreshes = st.refresh_requests.get();
                st.run_command(CommandKind::ToggleZen);
                assert_eq!(st.status_text(), None, "no line while the toggle runs");
                land_job(&mut st);
                assert_eq!(zen_mode("proj"), want);
                assert_eq!(st.status_text(), None, "no line after the toggle");
                assert!(st.refresh_requests.get() > refreshes, "the sidebar refreshes");
            }
        });
    }

    #[test]
    fn the_zen_intro_prints_no_status_line_confirmed_or_cancelled() {
        in_zen_home("zen-intro", |_| {
            let mut st = test_state();
            st.status = None;
            st.apply_zen_intro("proj".into(), false, false);
            land_job(&mut st);
            assert_eq!(zen_mode("proj"), shelbi_state::ZenModeState::Off, "cancel toggles nothing");
            assert_eq!(st.status_text(), None, "cancel prints nothing");

            st.apply_zen_intro("proj".into(), true, false);
            land_job(&mut st);
            assert_eq!(zen_mode("proj"), shelbi_state::ZenModeState::On);
            assert_eq!(st.status_text(), None, "enable prints nothing");
        });
    }

    #[test]
    fn a_failed_zen_toggle_goes_to_the_error_log_not_the_status_line() {
        in_zen_home("zen-fail", |_| {
            // A directory where state.json belongs: the toggle can't read it.
            std::fs::create_dir_all(shelbi_state::state_path("proj").unwrap()).unwrap();
            let mut st = test_state();
            st.status = None;
            st.run_command(CommandKind::ToggleZen);
            land_job(&mut st);
            assert_eq!(st.status_text(), None);
            let errors = shelbi_state::read_errors("proj").unwrap();
            assert_eq!(errors.len(), 1, "{errors:?}");
            assert!(errors[0].message.starts_with("Zen toggle failed: "), "{errors:?}");
        });
    }

    #[test]
    fn full_area_spans_the_sidebar_and_main_pane() {
        // The overlay-centering rect is the union of the two columns, so a
        // popover centers across the whole window rather than only the main
        // area. Sidebar [0,28), main [28,120): the union is the full 120-wide
        // window, and its center is well left of the main area's center.
        let mut st = test_state();
        st.sidebar_rect = Rect::new(0, 0, 28, 20);
        st.main_rect = Rect::new(28, 0, 92, 20);
        let full = st.full_area();
        assert_eq!(full, Rect::new(0, 0, 120, 20));
        let full_center = full.x + full.width / 2;
        let main_center = st.main_rect.x + st.main_rect.width / 2;
        assert!(
            full_center < main_center,
            "the full-window center ({full_center}) must sit left of the main-area center ({main_center})"
        );
    }

    #[test]
    fn dragging_the_divider_resizes_the_sidebar_and_persists() {
        // A press on the divider, drags, then a release: the width tracks the
        // pointer (clamped to [24, half the window]) and the released value is
        // saved to `~/.shelbi/state.json`.
        let _g = crate::test_support::ENV_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let home = temp_home("divider-drag");
        std::env::set_var("SHELBI_HOME", &home);

        let mut st = test_state();
        // A 120-wide window: sidebar [0,28), main [28,120). Divider col = 27.
        st.sidebar_rect = Rect::new(0, 0, 28, 20);
        st.main_rect = Rect::new(28, 0, 92, 20);
        assert_eq!(st.divider_col(), 27);

        // Press on the divider starts a drag (and selects nothing).
        let selection_before = st.selection();
        st.handle_mouse(left_click(27, 5));
        assert!(st.sidebar_dragging, "a press on the divider begins a drag");
        assert_eq!(st.selection(), selection_before, "the press selected no row");

        // Drag right: the sidebar's right edge follows the pointer.
        st.handle_mouse(drag_left(40, 5));
        assert_eq!(st.client.sidebar_width(), 41, "width tracks the pointer (col+1)");

        // Drag far left: clamped up to the 24-column minimum.
        st.handle_mouse(drag_left(2, 5));
        assert_eq!(st.client.sidebar_width(), 24, "clamped to the minimum");

        // Drag far right: clamped down to half the window (60).
        st.handle_mouse(drag_left(100, 5));
        assert_eq!(st.client.sidebar_width(), 60, "clamped to half the window");

        // Settle on a mid value and release — the width persists.
        st.handle_mouse(drag_left(37, 5));
        assert_eq!(st.client.sidebar_width(), 38);
        st.handle_mouse(up_left(37, 5));
        assert!(!st.sidebar_dragging, "release ends the drag");
        assert_eq!(st.client.sidebar_width(), 38);
        assert_eq!(
            shelbi_state::sidebar_width().unwrap(),
            Some(38),
            "the released width is saved under ~/.shelbi/"
        );

        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn dragging_the_divider_while_a_review_is_open_resizes_the_panel() {
        // While a review is open the panel sits in the sidebar's column, so the
        // divider between panel and content is still draggable — and the divider
        // press-drag-release takes priority over the review's mouse routing: the
        // press begins a drag instead of reaching the panel or the content view
        // (`rt-review-screen-hangs-on-connecting`).
        let _g = crate::test_support::ENV_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let home = temp_home("review-divider-drag");
        std::env::set_var("SHELBI_HOME", &home);

        let mut st = test_state();
        // A review is open: the panel occupies the sidebar column, the content
        // view the main area.
        st.main_view = MainView::Review("t-1".into());
        st.review = Some(ReviewInterface::new(
            "proj",
            Arc::new(NoopConnector),
            "t-1",
            "rev-1",
            "/tmp/wt",
            "vim",
            false,
            None,
        ));
        // A 120-wide window: panel [0,28), content [28,120). Divider col = 27.
        st.sidebar_rect = Rect::new(0, 0, 28, 20);
        st.main_rect = Rect::new(28, 0, 92, 20);
        assert_eq!(st.divider_col(), 27);
        let focus_before = st.client.focus();

        // Press on the divider begins a drag — it does not reach the review
        // (which, on a left press, would focus the main/content pane).
        st.handle_mouse(left_click(27, 5));
        assert!(st.sidebar_dragging, "a divider press begins a drag even over a review");
        assert!(
            matches!(st.main_view, MainView::Review(_)),
            "the review stays open"
        );
        assert_eq!(
            st.client.focus(),
            focus_before,
            "the divider press did not reach the review's content/panel routing"
        );

        // Drag right: the panel's right edge follows the pointer.
        st.handle_mouse(drag_left(40, 5));
        assert_eq!(st.client.sidebar_width(), 41, "the panel width tracks the pointer");

        // Release persists the chosen width and ends the drag; the review is
        // still open.
        st.handle_mouse(up_left(40, 5));
        assert!(!st.sidebar_dragging, "release ends the drag");
        assert_eq!(st.client.sidebar_width(), 41);
        assert!(
            matches!(st.main_view, MainView::Review(_)),
            "the review is still open after the resize"
        );
        assert_eq!(
            shelbi_state::sidebar_width().unwrap(),
            Some(41),
            "the released panel width is saved under ~/.shelbi/"
        );

        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn a_click_on_the_divider_opens_no_row_and_no_main_click() {
        // Press+release on the divider with no movement: it begins and ends a
        // (zero-delta) drag — it must not select a sidebar row or open a view.
        let _g = crate::test_support::ENV_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let home = temp_home("divider-click");
        std::env::set_var("SHELBI_HOME", &home);

        let mut st = test_state();
        st.sidebar_rect = Rect::new(0, 0, 28, 20);
        st.main_rect = Rect::new(28, 0, 92, 20);
        // Start on a session view so an accidental row-open would be visible.
        st.show(RowTarget::Session(SessionRef::Orchestrator));
        let selection_before = st.selection();

        st.handle_mouse(left_click(27, 5));
        st.handle_mouse(up_left(27, 5));
        assert_eq!(st.selection(), selection_before, "no sidebar row was selected");
        assert!(
            matches!(st.main_view, MainView::Session),
            "the divider click opened no new view"
        );
        // The width is unchanged (col 27 → 28, the resting width).
        assert_eq!(st.client.sidebar_width(), 28);

        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn a_click_on_the_search_box_opens_the_palette() {
        // The header's Search button is a square across header rows 0–2, two
        // columns in from the sidebar's right; clicking it opens the command
        // palette, the same as the palette chord.
        let mut st = test_state();
        st.sidebar_rect = Rect::new(0, 0, 28, 20);
        st.main_rect = Rect::new(28, 0, 92, 20);
        st.show(RowTarget::Session(SessionRef::Orchestrator));
        assert!(st.overlay.is_none(), "no overlay before the click");

        // The sidebar's content is 27 columns (the last is the divider), so
        // the five-column square spans columns 20–24. The blank cells
        // between the project name and the square open nothing.
        st.handle_mouse(left_click(10, 1));
        assert!(st.overlay.is_none(), "the gap after the name is not a target");
        st.handle_mouse(left_click(22, 1));
        assert!(
            matches!(st.overlay, Some(ActiveOverlay::Palette(_))),
            "clicking the Search button opens the command palette"
        );
    }

    #[test]
    fn a_click_on_the_project_name_opens_the_palette() {
        // The project name ("proj") is drawn on header row 1 from column 2;
        // a click on any of its cells opens the command palette, as the
        // palette chord and the Search button do. The cells around it don't.
        let mut st = test_state();
        st.sidebar_rect = Rect::new(0, 0, 28, 20);
        st.main_rect = Rect::new(28, 0, 92, 20);
        st.show(RowTarget::Session(SessionRef::Orchestrator));
        for (x, y) in [(1, 1), (6, 1), (2, 0), (2, 2)] {
            st.handle_mouse(left_click(x, y));
            assert!(st.overlay.is_none(), "({x}, {y}) is beside the name");
        }
        for x in 2..6 {
            st.handle_mouse(left_click(x, 1));
            assert!(
                matches!(st.overlay, Some(ActiveOverlay::Palette(_))),
                "clicking the name at column {x} opens the command palette"
            );
            st.overlay = None;
        }
    }

    /// The project name lifts under the pointer, repaints only when that
    /// changes, and goes dark off the name and under an overlay.
    #[test]
    fn project_name_hover_follows_the_pointer() {
        let mut st = settings_state();
        let mut term = Terminal::new(ratatui::backend::TestBackend::new(100, 30)).unwrap();
        draw_frame(&mut term, &mut st).unwrap();
        let (nx, ny) = find_on_screen(&term, "proj").expect("the project name shows");
        assert!(!st.name_hover(), "no hover before any motion");

        st.dirty = false;
        st.handle_event(Event::Mouse(moved(nx, ny)));
        assert!(st.name_hover());
        assert!(!st.search_hover(), "the name is not the Search button");
        assert!(st.dirty, "a hover change repaints");
        draw_frame(&mut term, &mut st).unwrap();
        assert_eq!(term.backend().buffer()[(nx, ny)].bg, palette().button_hover, "lit");

        st.dirty = false;
        st.handle_event(Event::Mouse(moved(nx + 3, ny)));
        assert!(!st.dirty, "still on the name: no repaint");

        st.handle_event(Event::Mouse(moved(nx + 4, ny)));
        assert!(!st.name_hover(), "the column after the name");
        assert!(st.dirty);
        draw_frame(&mut term, &mut st).unwrap();
        assert_ne!(term.backend().buffer()[(nx, ny)].bg, palette().button_hover, "dark again");

        st.handle_event(Event::Mouse(moved(nx, ny)));
        st.handle_event(Event::Key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::CONTROL)));
        assert!(st.overlay.is_some());
        assert!(!st.name_hover(), "under the palette");
    }

    // --- drag-handle line ---------------------------------------------------

    /// A synthetic pointer-motion (no button) at `(col, row)`.
    fn moved(col: u16, row: u16) -> crossterm::event::MouseEvent {
        use crossterm::event::{MouseEvent, MouseEventKind};
        MouseEvent {
            kind: MouseEventKind::Moved,
            column: col,
            row,
            modifiers: KeyModifiers::NONE,
        }
    }

    /// Render the sidebar exactly as `draw` layers it: content into the area
    /// minus its last column, then the drag-handle line down that last column.
    fn render_sidebar_and_divider(
        st: &ShellState,
        area: Rect,
        active: bool,
    ) -> ratatui::buffer::Buffer {
        let mut buf = ratatui::buffer::Buffer::empty(area);
        let content = Rect {
            width: area.width.saturating_sub(1),
            ..area
        };
        if let Some(view) = st.sidebar_view() {
            view.render(&mut buf, content, 0, true, &st.sidebar_chrome());
        }
        render_divider(&mut buf, area, active);
        buf
    }

    /// The line is a full-height `▏` in the drag column (the sidebar's last
    /// column, == `divider_col`) at two different sidebar widths.
    #[test]
    fn divider_line_fills_the_drag_column_at_two_widths() {
        let st = test_state();
        for width in [24u16, 50u16] {
            let area = Rect::new(0, 0, width, 20);
            let buf = render_sidebar_and_divider(&st, area, false);
            let x = width - 1; // the drag column: sidebar_rect.right() - 1
            for y in 0..area.height {
                assert_eq!(
                    buf[(x, y)].symbol(),
                    crate::theme::DIVIDER_GLYPH,
                    "width {width}: a `▏` fills the drag column at row {y}"
                );
            }
        }
    }

    /// The drawn column matches the column a drag actually starts from.
    #[test]
    fn divider_line_column_matches_the_drag_hit_column() {
        let mut st = test_state();
        st.sidebar_rect = Rect::new(0, 0, 28, 20);
        let drag_col = st.divider_col();
        let buf = render_sidebar_and_divider(&st, st.sidebar_rect, false);
        assert!(st.on_divider(drag_col, 5), "the drag column is the hit column");
        assert_eq!(
            buf[(drag_col, 0)].symbol(),
            crate::theme::DIVIDER_GLYPH,
            "the line is drawn in the very column a drag begins from"
        );
    }

    /// At rest the line is dim; while active (hover or drag) it brightens to the
    /// accent and goes bold.
    #[test]
    fn divider_line_dims_at_rest_and_highlights_when_active() {
        let st = test_state();
        let area = Rect::new(0, 0, 28, 20);
        let x = area.width - 1;

        let dim = render_sidebar_and_divider(&st, area, false);
        assert_eq!(dim[(x, 3)].fg, palette().divider, "dim at rest");
        assert!(
            !dim[(x, 3)].modifier.contains(ratatui::style::Modifier::BOLD),
            "the resting line is not bold"
        );

        let hot = render_sidebar_and_divider(&st, area, true);
        assert_eq!(
            hot[(x, 3)].fg,
            palette().divider_active,
            "accent color while active"
        );
        assert!(
            hot[(x, 3)].modifier.contains(ratatui::style::Modifier::BOLD),
            "the active line is bold"
        );
    }

    /// Sidebar content stops one column short of the drag column, so it never
    /// writes into — or gets clipped by — the line. Checked at the 24-column
    /// minimum and a wide sidebar, with a right-aligned `idle` state that would
    /// otherwise reach the edge.
    #[test]
    fn sidebar_content_never_touches_the_drag_column() {
        let st = test_state(); // seeds one idle "alpha" workspace
        for width in [24u16, 48u16] {
            let area = Rect::new(0, 0, width, 20);
            let content = Rect {
                width: width - 1,
                ..area
            };
            // Render content ONLY (no divider), so we can see whether it reaches
            // the drag column on its own.
            let mut buf = ratatui::buffer::Buffer::empty(area);
            let view = st.sidebar_view().unwrap();
            view.render(&mut buf, content, 0, true, &st.sidebar_chrome());

            let drag_col = width - 1;
            for y in 0..area.height {
                let cell = &buf[(drag_col, y)];
                assert!(
                    cell.symbol() == " " || cell.symbol().is_empty(),
                    "width {width}: content left the drag column clear at row {y}, got {:?}",
                    cell.symbol()
                );
            }
            // The right-aligned `idle` state still renders in full within the
            // narrowed content — it is not clipped by reserving the column.
            let rows: Vec<String> = (0..area.height)
                .map(|y| {
                    (0..content.width)
                        .map(|x| buf[(x, y)].symbol().to_string())
                        .collect::<String>()
                })
                .collect();
            assert!(
                rows.iter().any(|r| r.contains("idle")),
                "width {width}: the idle state renders unclipped, got:\n{}",
                rows.join("\n")
            );
        }
    }

    /// Pointer motion onto the drag column lights the hover state (and repaints);
    /// motion off it clears it again. An in-progress drag also counts as active.
    #[test]
    fn divider_hover_follows_the_pointer_and_feeds_the_highlight() {
        let mut st = test_state();
        st.sidebar_rect = Rect::new(0, 0, 28, 20);
        st.main_rect = Rect::new(28, 0, 92, 20);
        let col = st.divider_col();

        assert!(!st.divider_hover, "no hover before any motion");

        st.dirty = false;
        st.handle_mouse(moved(col, 5));
        assert!(st.divider_hover, "motion onto the drag column sets hover");
        assert!(st.dirty, "a hover flip repaints");

        // Motion that stays on the column does not re-flip / re-dirty.
        st.dirty = false;
        st.handle_mouse(moved(col, 7));
        assert!(st.divider_hover, "still hovering");
        assert!(!st.dirty, "no repaint while the hover state is unchanged");

        // Motion off the column clears it.
        st.dirty = false;
        st.handle_mouse(moved(col - 3, 5));
        assert!(!st.divider_hover, "motion off the column clears hover");
        assert!(st.dirty, "clearing the hover repaints");

        // A drag is active even with no hover — the highlight tracks either.
        st.divider_hover = false;
        st.sidebar_dragging = true;
        assert!(
            st.sidebar_dragging || st.divider_hover,
            "a drag in progress keeps the handle highlighted"
        );
    }

    #[test]
    fn a_saved_sidebar_width_restores_on_construction() {
        // A width saved under ~/.shelbi/ is seeded into a freshly-built shell —
        // the dragged width survives quitting and reopening shelbi.
        let _g = crate::test_support::ENV_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let home = temp_home("saved-width");
        std::env::set_var("SHELBI_HOME", &home);

        shelbi_state::set_sidebar_width(33).unwrap();
        let caps = Caps { kitty: true, truecolor: true, nested: None, emoji: true };
        let st = ShellState::new("proj", Arc::new(NoopConnector), caps);
        assert_eq!(
            st.client.sidebar_width(),
            33,
            "the saved width is restored on construction"
        );

        std::env::remove_var("SHELBI_HOME");
    }

    /// A synthetic wheel event (`up` scrolls up, else down) over `(col, row)`.
    fn wheel(up: bool, col: u16, row: u16) -> crossterm::event::MouseEvent {
        use crossterm::event::{MouseEvent, MouseEventKind};
        MouseEvent {
            kind: if up {
                MouseEventKind::ScrollUp
            } else {
                MouseEventKind::ScrollDown
            },
            column: col,
            row,
            modifiers: KeyModifiers::NONE,
        }
    }

    #[test]
    fn clicking_a_native_view_row_selects_and_opens_it() {
        // rt-tui-sidebar-click-activates: a single click opens the row, the same
        // as Enter — no second keystroke needed.
        let mut st = test_state();
        st.sidebar_rect = Rect::new(0, 0, 28, 20);
        st.client.focus_main();
        // Sidebar geometry: rows 0-3 are the header (the title on row 1 beside
        // the Search button's square across rows 0-2), then the nav block
        // interleaves items with separator lines — Chat on y=5, Issues on
        // y=7, the third item on y=9 (even rows between are inert
        // separators). Click Issues.
        st.handle_mouse(left_click(2, 7));
        assert_eq!(st.selection(), 1, "selection moved to Issues");
        assert!(
            matches!(st.main_view, MainView::Native(View::Issues)),
            "the click opened the Issues view"
        );
        // Clicking a row moves focus to the main area, for a native view the
        // same as a session (so the click lands the user on what they opened).
        assert_eq!(st.client.focus(), Focus::Main);

        // Clicking Activity (y=9) switches the main area again and keeps main
        // focus.
        st.handle_mouse(left_click(2, 9));
        assert_eq!(st.selection(), 2, "selection moved to Activity");
        assert!(matches!(st.main_view, MainView::Native(View::Activity)));
        assert_eq!(st.client.focus(), Focus::Main);
    }

    #[test]
    fn clicking_a_workspace_row_attaches_its_session() {
        let mut st = test_state();
        st.sidebar_rect = Rect::new(0, 0, 28, 20);
        st.client.focus_sidebar();
        // After the nav block (ends y=10) comes a blank (y=11), the
        // "— Workspaces —" header (y=12), then the single flat workspace alpha
        // on y=13 (selectable ordinal 3).
        st.handle_mouse(left_click(2, 13));
        assert_eq!(st.selection(), 3, "selection moved to alpha");
        assert!(
            matches!(st.main_view, MainView::Session),
            "the click opened a session in the main area"
        );
        assert_eq!(
            st.sessions.current_target(),
            Some(&SessionRef::Workspace("alpha".into())),
            "the clicked workspace's session is attached"
        );
        // A session click takes main focus, exactly as Enter does.
        assert_eq!(st.client.focus(), Focus::Main);
    }

    #[test]
    fn clicking_any_nav_row_hands_the_keys_to_the_main_pane() {
        // nav-click-focuses-content: every nav row, the one already shown
        // included, leaves the keyboard on what it opened, wherever focus was.
        let mut st = test_state();
        st.sidebar_rect = Rect::new(0, 0, 28, 40);
        st.main_rect = Rect::new(28, 0, 92, 40);
        // Orchestrator (y=5), Issues (y=7), Changelog (y=9); Issues twice, the
        // second time while it already shows.
        for (y, label) in [(5, "Orchestrator"), (7, "Issues"), (9, "Changelog"), (7, "Issues"), (7, "Issues again")] {
            st.client.focus_sidebar();
            st.handle_event(Event::Mouse(left_click(5, y)));
            assert_eq!(st.client.focus(), Focus::Main, "{label}: the click focused the main pane");
            let sel = st.selection();
            st.handle_event(Event::Key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE)));
            assert_eq!(st.selection(), sel, "{label}: the next key went to the main pane, not the sidebar");
        }
        assert!(matches!(st.main_view, MainView::Native(View::Issues)));
    }

    /// Poll the main-area session manager until its in-flight connect settles,
    /// so a test can assert the resolved [`MainState`].
    fn settle_sessions(st: &mut ShellState) {
        let deadline = Instant::now() + crate::TEST_WAIT;
        while Instant::now() < deadline {
            if st.sessions.poll() {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        panic!("the session connect never settled");
    }

    #[test]
    fn opening_an_idle_workspace_shows_its_placeholder() {
        // AC: opening (Enter/click) an idle workspace with no session shows the
        // idle-workspace placeholder in the main area, and the main view agrees
        // with the sidebar selection (`rt-tui-idle-workspace-open`).
        let mut st = test_state_with_connector(Arc::new(IdleWorkspaceConnector {
            machine: "hub".into(),
            branch: Some("main".into()),
        }));
        st.sidebar_rect = Rect::new(0, 0, 28, 20);
        st.client.focus_sidebar();
        // The single flat workspace `alpha` sits on y=13 (see the click test).
        st.handle_mouse(left_click(2, 13));
        assert!(matches!(st.main_view, MainView::Session));
        assert_eq!(
            st.sessions.current_target(),
            Some(&SessionRef::Workspace("alpha".into())),
        );
        settle_sessions(&mut st);
        match st.sessions.state() {
            MainState::Idle(info) => {
                assert_eq!(info.name, "alpha");
                assert_eq!(info.machine, "hub");
                assert_eq!(info.branch.as_deref(), Some("main"));
            }
            _ => panic!("an idle workspace lands in MainState::Idle"),
        }
    }

    #[test]
    fn idle_placeholder_lines_carry_identity_and_a_start_hint() {
        // Full identity: name, then "machine · branch", a blank, the idle line,
        // and the start hint.
        let lines = idle_placeholder_lines(
            &session::IdleInfo {
                name: "vector".into(),
                machine: "hub".into(),
                branch: Some("jlong/widget".into()),
            },
            "Ctrl+Space",
        );
        assert_eq!(lines[0], "vector");
        assert_eq!(lines[1], "hub · jlong/widget");
        assert!(lines.iter().any(|l| l.contains("Idle")));
        assert!(lines.iter().any(|l| l.contains("Issues board")));
        // The start hint shows the actual palette chord, not a hard-coded one.
        assert!(
            lines.iter().any(|l| l.contains("Ctrl+Space")),
            "the hint names the configured palette chord: {lines:?}"
        );

        // A different chord flows through verbatim.
        let custom = idle_placeholder_lines(
            &session::IdleInfo {
                name: "vector".into(),
                machine: "hub".into(),
                branch: None,
            },
            "⌃P",
        );
        assert!(custom.iter().any(|l| l.contains("⌃P")));

        // A remote workspace (no resolved branch) drops the branch part.
        let remote = idle_placeholder_lines(
            &session::IdleInfo {
                name: "vector".into(),
                machine: "gpu-box".into(),
                branch: None,
            },
            "Ctrl+Space",
        );
        assert_eq!(remote[1], "gpu-box");

        // A workspace whose config couldn't load still shows its name.
        let bare = idle_placeholder_lines(
            &session::IdleInfo {
                name: "vector".into(),
                machine: String::new(),
                branch: None,
            },
            "Ctrl+Space",
        );
        assert_eq!(bare[0], "vector");
        assert!(bare.iter().any(|l| l.contains("Idle")));
    }

    #[test]
    fn a_change_for_the_shown_idle_workspace_retries_the_attach() {
        // AC: after a session for the shown workspace starts, the main area
        // attaches without re-selecting. A workspace change naming the shown
        // (idle) workspace kicks a retry; an unrelated one does not
        // (`rt-tui-idle-workspace-open`).
        let mut st = test_state_with_connector(Arc::new(IdleWorkspaceConnector {
            machine: "hub".into(),
            branch: None,
        }));
        st.show(RowTarget::Session(SessionRef::Workspace("alpha".into())));
        settle_sessions(&mut st);
        assert!(matches!(st.sessions.state(), MainState::Idle(_)));

        // A change for a different workspace is ignored.
        assert!(!st.retry_shown_workspace(&["beta".into()]));
        assert!(matches!(st.sessions.state(), MainState::Idle(_)));

        // A change naming the shown workspace retries: it goes back to
        // connecting (the worker re-runs) with no re-selection.
        assert!(st.retry_shown_workspace(&["alpha".into()]));
        assert!(matches!(st.sessions.state(), MainState::Connecting(_)));
    }

    #[test]
    fn render_idle_workspace_paints_the_identity_into_the_area() {
        // The placeholder actually paints the workspace identity into the main
        // area's buffer (not just the pure line builder).
        let area = Rect::new(0, 0, 60, 12);
        let mut buf = ratatui::buffer::Buffer::empty(area);
        render_idle_workspace(
            &mut buf,
            area,
            &session::IdleInfo {
                name: "vector".into(),
                machine: "hub".into(),
                branch: Some("main".into()),
            },
            "Ctrl+Space",
        );
        let painted: String = (0..area.height)
            .flat_map(|y| (0..area.width).map(move |x| (x, y)))
            .filter_map(|(x, y)| buf.cell((x, y)).map(|c| c.symbol().to_string()))
            .collect();
        assert!(painted.contains("vector"), "name painted: {painted:?}");
        assert!(painted.contains("hub"), "machine painted");
        assert!(painted.contains("Idle"), "idle line painted");
        // The name is bold white, the body muted (the Figma `workspace-idle`).
        let name_cell = (0..area.width)
            .find_map(|x| buf.cell((x, 0)).filter(|c| c.symbol() == "v"))
            .expect("name row painted");
        assert_eq!(name_cell.fg, Color::White, "name is white");
        assert!(name_cell.modifier.contains(Modifier::BOLD), "name is bold");
    }

    #[test]
    fn main_area_paints_no_opaque_background() {
        // Neither the idle-workspace placeholder nor the "connecting" placeholder
        // paints a full-area fill: unpainted cells stay on the terminal default
        // (`Color::Reset`) so a transparent terminal shows through the main area.
        let area = Rect::new(0, 0, 60, 12);

        let mut idle = ratatui::buffer::Buffer::empty(area);
        render_idle_workspace(
            &mut idle,
            area,
            &session::IdleInfo {
                name: "vector".into(),
                machine: "hub".into(),
                branch: Some("main".into()),
            },
            "Ctrl+Space",
        );
        // The last row is well below the few lines of identity text — a blank
        // main-area cell with no fill.
        let blank_y = area.height - 1;
        for x in 0..area.width {
            assert_eq!(
                idle[(x, blank_y)].bg,
                Color::Reset,
                "idle placeholder leaves the main area transparent, col {x}"
            );
        }

        let mut placeholder = ratatui::buffer::Buffer::empty(area);
        render_placeholder(&mut placeholder, area, "Connecting to alpha…");
        for y in 0..area.height {
            for x in 0..area.width {
                assert_eq!(
                    placeholder[(x, y)].bg,
                    Color::Reset,
                    "placeholder leaves the main area transparent, cell ({x},{y})"
                );
            }
        }
    }

    #[test]
    fn opening_an_idle_workspace_keeps_the_regular_sidebar() {
        // Correction (idle workspaces keep the regular sidebar): opening an idle
        // workspace shows its agent session (→ idle placeholder) under the nav
        // sidebar, never the workspace sidebar.
        let mut st = test_state(); // alpha is idle (current_task None)
        assert!(!st.workspace_has_task("alpha"), "alpha has no task");
        st.show(RowTarget::Session(SessionRef::Workspace("alpha".into())));
        assert!(st.workspace.is_none(), "no workspace interface for an idle slot");
        assert!(st.workspace_opening.is_none(), "no workspace open in flight");
        assert!(
            matches!(st.main_view, MainView::Session),
            "an idle workspace keeps the plain session view"
        );
    }

    #[test]
    fn opening_a_workspace_with_a_task_opens_the_workspace_sidebar() {
        // A workspace with a running task opens the workspace sidebar (resolved
        // off-thread), not the plain session view.
        let mut st = test_state();
        {
            let ws = &mut st.sidebar_model.as_mut().unwrap().workspaces[0];
            ws.current_task = Some("t-1".into());
            ws.agent = Some("developer".into());
            ws.badge = shelbi_app::view::WorkspaceBadge::Working;
        }
        assert!(st.workspace_has_task("alpha"), "alpha now has a task");
        st.show(RowTarget::Session(SessionRef::Workspace("alpha".into())));
        // begin_workspace resolves off-thread; synchronously it marks the open as
        // in flight rather than falling through to the plain session path.
        assert_eq!(
            st.workspace_opening.as_deref(),
            Some("alpha"),
            "a workspace-with-task open goes through begin_workspace"
        );
    }

    #[test]
    fn a_remote_workspace_with_a_task_opens_like_a_local_one() {
        // Regression (remote-workspace-open): the open resolved through the
        // local-only `workspace_open_info`, which refused a remote workspace,
        // so the shell showed "workspace failed: … open it over SSH". A
        // remote resolve now builds the same interface as a local one, its
        // folder row copying the worktree's `host:path`.
        let mut st = test_state();
        st.workspace_opening = Some("delta".into());
        st.on_workspace_opened(Ok(WorkspaceOpenParams {
            workspace: "delta".into(),
            remote_address: Some("devbox:/srv/proj/.shelbi/wt/delta".into()),
            worktree: "/srv/proj/.shelbi/wt/delta".into(),
            editor_name: "Vim".into(),
            apps: Default::default(),
            task: None,
            branch: None,
        }));
        assert!(st.status.is_none(), "no error status: {:?}", st.status);
        assert!(matches!(&st.main_view, MainView::Workspace(w) if w == "delta"));
        let ws = st.workspace.as_ref().expect("the workspace interface is built");
        assert_eq!(ws.workspace(), "delta");
        assert_eq!(ws.remote_address(), Some("devbox:/srv/proj/.shelbi/wt/delta"));
    }

    #[test]
    fn an_open_workspace_header_firms_up_from_the_fresh_sidebar_model() {
        // Regression (the "IDLE on first open" bug): an open workspace panel's
        // header is re-derived from the live sidebar model on each board refresh
        // — the same source the sidebar badge reads — so a header that opened
        // stale firms up to the real status within a poll tick, and a handoff
        // that idles the workspace is reflected without a reopen.
        let mut st = test_state();
        // Open the panel directly, seeded IDLE (as if the first-open resolve had
        // come back before the task was visible to it).
        st.workspace = Some(WorkspaceInterface::new(
            "proj",
            st.connector.clone(),
            "alpha",
            "/wt/alpha",
            "Vim",
            "Developer",
            default_ws_status(),
            None,
        ));
        assert_eq!(st.workspace.as_ref().unwrap().header_status_text(), "IDLE");

        // A refresh lands with alpha working (current_task set) — the sidebar
        // badge the open gate already trusted.
        let mut sidebar = st.sidebar_model.clone().unwrap();
        sidebar.workspaces[0].current_task = Some("t-1".into());
        sidebar.workspaces[0].badge = shelbi_app::view::WorkspaceBadge::Working;
        st.apply_snapshot(ShellSnapshot {
            sidebar: Some(sidebar),
            board: None,
            activity: None,
            machines: None,
            jobs: None,
            reminders: None,
        });
        assert_eq!(
            st.workspace.as_ref().unwrap().header_status_text(),
            "IN PROGRESS",
            "the open header firms up from the fresh sidebar model"
        );

        // When the task hands off (current_task cleared) the workspace idles.
        let mut sidebar = st.sidebar_model.clone().unwrap();
        sidebar.workspaces[0].current_task = None;
        sidebar.workspaces[0].badge = shelbi_app::view::WorkspaceBadge::Idle;
        st.apply_snapshot(ShellSnapshot {
            sidebar: Some(sidebar),
            board: None,
            activity: None,
            machines: None,
            jobs: None,
            reminders: None,
        });
        assert_eq!(
            st.workspace.as_ref().unwrap().header_status_text(),
            "IDLE",
            "a handoff that clears the assignment idles the header"
        );
    }

    #[test]
    fn opening_a_workspace_with_a_dead_session_shows_its_last_output() {
        // AC: opening a workspace whose session exited shows its last output
        // line — the orchestrator view's existing behavior, routed through the
        // Failed placeholder (`rt-tui-idle-workspace-open`).
        struct DeadConnector;
        impl session::Connector for DeadConnector {
            fn connect(
                &self,
                _p: &str,
                _t: &SessionRef,
            ) -> Result<session::Connected, session::ConnectFailure> {
                Err(session::ConnectFailure::Message(
                    "no live session `proj/ws/alpha` — last output: zsh: command not found: claude"
                        .into(),
                ))
            }
        }
        let mut st = test_state_with_connector(Arc::new(DeadConnector));
        st.show(RowTarget::Session(SessionRef::Workspace("alpha".into())));
        settle_sessions(&mut st);
        match st.sessions.state() {
            MainState::Failed(_, err) => {
                assert!(err.contains("last output: zsh: command not found: claude"));
            }
            _ => panic!("a dead session lands in MainState::Failed with its last line"),
        }
    }

    #[test]
    fn opening_a_session_drops_an_open_review() {
        // The review interface draws over the main area regardless of
        // `main_view`, so navigating to a workspace/session must drop it — else
        // the idle placeholder (or any session) is hidden behind the review,
        // which is the bug that motivated this task (`rt-tui-idle-workspace-open`).
        let mut st = test_state();
        st.main_view = MainView::Review("t-1".into());
        st.review = Some(ReviewInterface::new(
            "proj",
            Arc::new(NoopConnector),
            "t-1",
            "rev-1",
            "/tmp/wt",
            "vim",
            false,
            None,
        ));
        st.show(RowTarget::Session(SessionRef::Orchestrator));
        assert!(matches!(st.main_view, MainView::Session));
        assert!(st.review.is_none(), "navigating away drops the review interface");
    }

    #[test]
    fn clicking_a_section_header_or_blank_row_opens_nothing() {
        let mut st = test_state();
        st.sidebar_rect = Rect::new(0, 0, 28, 20);
        // Open Activity first so we can prove a header/blank click doesn't change it.
        st.show(RowTarget::Native(View::Activity));
        let before = st.selection();
        // y=14 is the "— Workspaces —" section header (the header block is 6 rows).
        st.handle_mouse(left_click(2, 14));
        assert_eq!(st.selection(), before, "a header click doesn't move the selection");
        assert!(
            matches!(st.main_view, MainView::Native(View::Activity)),
            "a header click opens nothing"
        );
        // y=17 is blank space below the last row (alpha, y=15).
        st.handle_mouse(left_click(2, 17));
        assert_eq!(st.selection(), before, "a blank click doesn't move the selection");
        assert!(matches!(st.main_view, MainView::Native(View::Activity)));
    }

    #[test]
    fn wheel_scrolling_moves_the_selection_without_opening() {
        let mut st = test_state();
        st.sidebar_rect = Rect::new(0, 0, 28, 20);
        // Start on a session view so an accidental open would be visible.
        st.show(RowTarget::Session(SessionRef::Orchestrator));
        assert_eq!(st.selection(), 0);
        st.handle_mouse(wheel(false, 2, 2)); // scroll down
        assert_eq!(st.selection(), 1, "wheel down moved the selection");
        assert!(
            matches!(st.main_view, MainView::Session),
            "wheel scrolling opens nothing"
        );
        assert_eq!(
            st.client.focus(),
            Focus::Sidebar,
            "wheel scrolling never moves focus to main",
        );
        st.handle_mouse(wheel(true, 2, 2)); // scroll up
        assert_eq!(st.selection(), 0, "wheel up moved the selection back");
        assert!(matches!(st.main_view, MainView::Session));
    }

    #[test]
    fn the_embedded_board_routes_moves_through_the_executor() {
        // The shell installs the executor-routing move persister so board moves go
        // through the shelbi-app executor (daemon-backed when the setting is on);
        // the standalone process keeps its default direct path (move_persister None).
        let st = test_state();
        assert!(
            st.kanban.move_persister.is_some(),
            "the shell's board moves route through the executor"
        );
        assert!(
            KanbanApp::new("proj").move_persister.is_none(),
            "the standalone board keeps its direct library path"
        );
    }

    #[test]
    fn the_last_view_is_restored_when_switching_back_to_a_project() {
        let mut st = test_state();
        // Open Activity on this project; it is recorded as the project's view.
        st.show(RowTarget::Native(View::Activity));
        assert_eq!(st.client.view(), &View::Activity);
        // Switch away to another project (lands on that project's default view)…
        st.client.switch_project("other");
        assert_eq!(st.client.view(), &View::default_for_project());
        // …and back: the Activity view is restored.
        st.client.switch_project("proj");
        assert_eq!(st.client.view(), &View::Activity);
    }

    #[test]
    fn machines_enter_opens_the_selected_workspace_session() {
        use shelbi_app::view::{MachineRow, MachineWorkspace, MachinesModel, SlotAssignment};
        use shelbi_core::MachineKind;

        let mut st = test_state();
        // Feed the machines view one machine with one workspace.
        st.machines.apply_data(MachinesModel {
            display_name: Some("proj".into()),
            machines: vec![MachineRow {
                name: "local".into(),
                kind: MachineKind::Local,
                host: None,
                is_local: true,
                tags: vec![],
                remote: None,
                reachability: shelbi_orchestrator::machine::Reachability::Reachable,
                notice: None,
                workspaces: vec![MachineWorkspace {
                    name: "alpha".into(),
                    is_review_slot: false,
                    state: None,
                    current_task: None,
                    assignment: SlotAssignment::Idle,
                    agent: None,
                    runner: None,
                    task_title: None,
                    branch: None,
                    review: None,
                }],
            }],
        });
        st.main_view = MainView::Native(View::Machines);
        st.client.focus_main();
        // Enter on the selected workspace opens its session in the terminal view.
        st.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(matches!(st.main_view, MainView::Session));
        assert_eq!(
            st.sessions.current_target(),
            Some(&SessionRef::Workspace("alpha".into()))
        );
    }

    #[test]
    fn a_key_in_the_issues_view_routes_to_the_board_not_the_session() {
        // With the board focused in the main area, a board affordance (`f` opens
        // the workspace filter dropdown) must reach the embedded KanbanApp rather
        // than being sent to a session. `f` is routed directly by the kanban
        // handler (not a keymap binding), so this is independent of `keys.yaml`;
        // the lock+temp-home keep construction deterministic anyway.
        let _g = crate::test_support::ENV_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let home = std::env::temp_dir().join(format!(
            "shelbi-shell-issues-route-{}-{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
        ));
        std::fs::create_dir_all(&home).unwrap();
        std::env::set_var("SHELBI_HOME", &home);

        let caps = Caps { kitty: true, truecolor: true, nested: None, emoji: true };
        let mut st = ShellState::new("proj", Arc::new(NoopConnector), caps);
        st.main_view = MainView::Native(View::Issues);
        st.client.focus_main();
        assert!(!st.kanban.workspace_dropdown_is_open());
        st.handle_key(KeyEvent::new(KeyCode::Char('f'), KeyModifiers::NONE));
        assert!(
            st.kanban.workspace_dropdown_is_open(),
            "the key reached the board handler"
        );

        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn activating_a_workspace_shows_its_session_and_focuses_main() {
        let mut st = test_state();
        st.client.focus_sidebar();
        // Rows: 0 Chat, 1 Issues, 2 Activity, 3 alpha (workspace).
        for _ in 0..3 {
            st.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        }
        assert_eq!(st.selection(), 3);
        st.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(matches!(st.main_view, MainView::Session));
        assert!(st.focus_is_main(), "opening a session focuses the main area");
        assert_eq!(
            st.sessions.current_target(),
            Some(&SessionRef::Workspace("alpha".into()))
        );
    }

    #[test]
    fn close_reconcile_drops_a_review_whose_task_left_the_column() {
        use shelbi_orchestrator::review_ui::ReviewSlotLayout;
        let open = vec![ReviewSlotLayout {
            workspace: "review-1".into(),
            task: "t-a".into(),
        }];
        // A review whose task is still on a review slot stays.
        assert!(!review_view_is_stale("t-a", &open));
        // A review whose task has left the review column is dropped — the
        // close-reconcile the open-only layout events missed (rt-tui-review).
        assert!(review_view_is_stale("t-gone", &open));
        // Nothing open at all → any shown review is stale.
        assert!(review_view_is_stale("t-a", &[]));
    }

    // --- queued review load (rt-tui-review-load-queued) --------------------

    use crate::overlay::review_confirm::Slot;

    /// A stubbed daemon for the queued-load flow: staged resolve results and a
    /// recorded, canned `load`, so the shell's routing is exercised without a
    /// real daemon.
    #[derive(Default)]
    struct StubReviewBackend {
        /// The next resolve to return (consumed), so a test can stage a Queued
        /// result and then a Serving one.
        resolve: Mutex<Option<Result<ResolvedReview, String>>>,
        load_result: Mutex<Option<Result<(), String>>>,
        load_calls: Mutex<Vec<(String, String, String)>>,
        bump_result: Mutex<Option<Result<shelbi_app::review::Bumped, String>>>,
        bump_calls: Mutex<Vec<(String, String, String)>>,
        unbump_calls: Mutex<Vec<(String, String, String)>>,
        /// What each decision answers (`Ok` when nothing's staged), and the
        /// decisions and closes asked for.
        decide_result: Mutex<Option<Result<(), String>>>,
        decided: Mutex<Vec<Mutation>>,
        closed: Mutex<Vec<String>>,
    }

    impl StubReviewBackend {
        fn stage_resolve(&self, r: Result<ResolvedReview, String>) {
            *self.resolve.lock().unwrap() = Some(r);
        }
        fn stage_load(&self, r: Result<(), String>) {
            *self.load_result.lock().unwrap() = Some(r);
        }
    }

    impl ReviewBackend for StubReviewBackend {
        fn resolve(&self, _project: &str, _task: &str) -> Result<ResolvedReview, String> {
            self.resolve
                .lock()
                .unwrap()
                .take()
                .unwrap_or_else(|| Err("no resolve staged".into()))
        }
        fn load(&self, project: &str, task: &str, workspace: &str) -> Result<(), String> {
            self.load_calls
                .lock()
                .unwrap()
                .push((project.into(), task.into(), workspace.into()));
            self.load_result
                .lock()
                .unwrap()
                .take()
                .unwrap_or(Ok(()))
        }
        fn bump(&self, project: &str, task: &str, workspace: &str) -> Result<shelbi_app::review::Bumped, String> {
            self.bump_calls
                .lock()
                .unwrap()
                .push((project.into(), task.into(), workspace.into()));
            self.bump_result
                .lock()
                .unwrap()
                .take()
                .unwrap_or(Ok(shelbi_app::review::Bumped::Loaded))
        }
        fn cancel_bump(&self, project: &str, task: &str, workspace: &str) -> Result<(), String> {
            self.unbump_calls
                .lock()
                .unwrap()
                .push((project.into(), task.into(), workspace.into()));
            Ok(())
        }
        fn decide(&self, m: &Mutation) -> Result<(), String> {
            self.decided.lock().unwrap().push(m.clone());
            self.decide_result.lock().unwrap().clone().unwrap_or(Ok(()))
        }
        fn close(&self, _project: &str, task: &str) -> Result<(), String> {
            self.closed.lock().unwrap().push(task.into());
            Ok(())
        }
    }

    // --- a decision on the review ---------------------------------------------

    /// A shell over `view` with review `t-1` open on `review-1`.
    fn deciding_over(view: View) -> (ShellState, Arc<StubReviewBackend>) {
        let stub = Arc::new(StubReviewBackend::default());
        let mut st = test_state();
        st.review_backend = stub.clone();
        st.client.set_view(view);
        open_review(&mut st);
        (st, stub)
    }

    fn open_review(st: &mut ShellState) {
        st.build_review_interface(ReviewOpenParams {
            task_id: "t-1".into(),
            slot: "review-1".into(),
            worktree: "/wt".into(),
            editor_name: "Vim".into(),
            apps: Default::default(),
            has_review_url: false,
            task: None,
        });
    }

    /// Wait for the daemon's answer to the decision in flight, and apply it.
    fn pump_decision(st: &mut ShellState) {
        let deadline = Instant::now() + crate::TEST_WAIT;
        while Instant::now() < deadline {
            if st.poll_decisions() {
                return;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        panic!("the decision never answered");
    }

    /// The closes asked for by now (they run on a thread of their own).
    fn closed_within_a_moment(stub: &StubReviewBackend) -> Vec<String> {
        let deadline = Instant::now() + crate::TEST_WAIT;
        while Instant::now() < deadline {
            if !stub.closed.lock().unwrap().is_empty() {
                break;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        stub.closed.lock().unwrap().clone()
    }

    fn off_the_review(st: &ShellState) {
        assert!(st.review.is_none(), "the review was left");
        assert!(!matches!(st.main_view, MainView::Review(_)));
        assert_eq!(st.client.focus(), Focus::Sidebar, "keys on the sidebar");
    }

    #[test]
    fn a_decision_leaves_the_review_at_once_and_lands_later() {
        // The worker may have answered already; nothing applies it until the poll.
        let (mut st, stub) = deciding_over(View::Issues);
        st.apply_review_action(ReviewAction::Approve);
        off_the_review(&st);
        assert!(matches!(st.main_view, MainView::Native(View::Issues)), "back where it came from");
        assert_eq!(st.status.as_deref(), Some("Merging t-1…"));
        assert_eq!(st.decisions.running("t-1"), Some(Decision::Approve));
        assert!(stub.closed.lock().unwrap().is_empty(), "the sessions stay until it lands");

        pump_decision(&mut st);
        assert_eq!(st.status.as_deref(), Some("Approved t-1."));
        assert!(st.decisions.notices().is_empty());
        assert_eq!(closed_within_a_moment(&stub), ["t-1"]);
        off_the_review(&st);
    }

    #[test]
    fn a_rejection_leaves_the_same_way() {
        let (mut st, stub) = deciding_over(View::Session("orch".into()));
        st.submit_reject("t-1".into(), "flaky".into());
        off_the_review(&st);
        assert!(matches!(st.main_view, MainView::Session));
        assert_eq!(st.status.as_deref(), Some("Rejecting t-1…"));
        pump_decision(&mut st);
        assert_eq!(st.status.as_deref(), Some("Rejected t-1."));
        assert_eq!(closed_within_a_moment(&stub), ["t-1"]);
    }

    #[test]
    fn a_decision_never_returns_to_the_reviews_own_slot() {
        let (mut st, _stub) = deciding_over(View::Session("review-1".into()));
        st.apply_review_action(ReviewAction::Approve);
        off_the_review(&st);
        assert_eq!(*st.client.view(), View::Session("orch".into()));
        pump_decision(&mut st);
    }

    #[test]
    fn the_row_says_a_decision_is_running_and_the_review_takes_no_second() {
        let (mut st, stub) = deciding_over(View::Issues);
        if let Some(model) = st.sidebar_model.as_mut() {
            model.reviews = vec![shelbi_app::view::ReviewRow {
                task_id: "t-1".into(),
                title: "Warm the cache".into(),
                branch: "jlong/t-1".into(),
                location: None,
                workspace: Some("review-1".into()),
                state: shelbi_app::view::ReviewState::Serving,
                number: None,
                pr: None,
                review_path: None,
                result: None,
            }];
        }
        st.apply_review_action(ReviewAction::Approve);
        let mut term = Terminal::new(ratatui::backend::TestBackend::new(120, 40)).unwrap();
        draw_frame(&mut term, &mut st).unwrap();
        let screen = screen_text(&term);
        assert!(screen.contains("Merging…"), "the row says so:\n{screen}");
        assert!(!screen.contains("jlong/t-1"), "in place of its branch:\n{screen}");

        st.submit_reject("t-1".into(), "flaky".into());
        let m = Mutation::ApproveReview {
            project: "proj".into(),
            id: "t-1".into(),
        };
        st.start_decision("t-1".into(), Decision::Approve, m);
        assert_eq!(st.status.as_deref(), Some("t-1 already has a decision running."));

        pump_decision(&mut st);
        assert_eq!(stub.decided.lock().unwrap().len(), 1, "one decision reached the daemon");
        draw_frame(&mut term, &mut st).unwrap();
        assert!(screen_text(&term).contains("jlong/t-1"), "the row is itself again");
    }

    #[test]
    fn a_failure_landing_later_says_so_and_the_reopened_review_shows_it() {
        let (mut st, stub) = deciding_over(View::Issues);
        *stub.decide_result.lock().unwrap() = Some(Err("the merge was refused".into()));
        st.apply_review_action(ReviewAction::Approve);
        off_the_review(&st);

        pump_decision(&mut st);
        off_the_review(&st);
        assert_eq!(
            st.status.as_deref(),
            Some("Couldn't approve t-1: the merge was refused (open its review to try again)")
        );
        assert!(stub.closed.lock().unwrap().is_empty(), "the sessions stay: it's still loaded");

        open_review(&mut st);
        let r = st.review.as_ref().unwrap();
        assert!(!r.is_merging(), "the panel takes input");
        assert_eq!(r.status_line(), "approve failed: the merge was refused");
        assert!(st.decisions.notices().is_empty(), "the panel has it now");
    }

    #[test]
    fn a_review_opened_mid_merge_never_holds_the_user() {
        let (mut st, stub) = deciding_over(View::Issues);
        st.apply_review_action(ReviewAction::Approve);
        open_review(&mut st);
        assert!(st.review.as_ref().unwrap().is_merging(), "it can't be decided on twice");

        // Esc leaves it, as ever.
        let action = st.review.as_mut().unwrap().handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert_eq!(action, ReviewAction::Back);

        // Stayed on it: the decision landing takes it down.
        pump_decision(&mut st);
        off_the_review(&st);
        assert_eq!(st.status.as_deref(), Some("Approved t-1."));
        assert_eq!(closed_within_a_moment(&stub), ["t-1"]);
    }

    #[test]
    fn a_failure_on_a_review_opened_mid_merge_stays_on_it() {
        let (mut st, stub) = deciding_over(View::Issues);
        *stub.decide_result.lock().unwrap() = Some(Err("the merge was refused".into()));
        st.apply_review_action(ReviewAction::Approve);
        open_review(&mut st);
        pump_decision(&mut st);
        let r = st.review.as_ref().expect("still open");
        assert!(!r.is_merging());
        assert_eq!(r.status_line(), "approve failed: the merge was refused");
    }

    fn slot(name: &str) -> Slot {
        Slot::free(name)
    }

    /// A slot serving "Desktop app", its agent busy or idle.
    fn occupied(name: &str, busy: bool) -> Slot {
        Slot {
            name: name.into(),
            occupant: Some("Desktop app".into()),
            busy: Some(busy),
            pending: None,
        }
    }

    /// Pump the off-thread review job to completion (the stub is instant, so the
    /// bounded wait never spins long).
    fn pump_review(st: &mut ShellState) {
        let deadline = Instant::now() + crate::TEST_WAIT;
        while Instant::now() < deadline {
            if st.poll_review() {
                return;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        panic!("review job never completed");
    }

    #[test]
    fn opening_a_review_focuses_main_up_front_not_only_when_the_async_open_completes() {
        // Opening a review resolves off the UI thread. Focus must move to the
        // main area the instant the row is activated — not wait for the async
        // resolve, which may be slow, fail, or find the review already open.
        // Before the fix `show`'s Review arm called only `begin_review` (async)
        // and relied on `build_review_interface` to focus main on success, so a
        // slow or failed resolve stranded focus on the sidebar — the live
        // regression for review rows.
        let stub = Arc::new(StubReviewBackend::default());
        // A failing resolve: the async path never reaches the builder that would
        // focus main, so only an up-front focus move keeps focus off the sidebar.
        stub.stage_resolve(Err("resolve failed".into()));
        let mut st = test_state();
        st.review_backend = stub.clone();
        st.client.focus_sidebar();

        // Activate the review row exactly as a click / Enter would (`show`).
        st.show(RowTarget::Review("T-1".into()));
        assert_eq!(
            st.client.focus(),
            Focus::Main,
            "activating a review row moves focus to the main area synchronously",
        );

        // Even after the failing async resolve lands, focus stays on main — the
        // failure path never yanks it back to the sidebar.
        pump_review(&mut st);
        assert_eq!(
            st.client.focus(),
            Focus::Main,
            "a failed async resolve leaves focus on the main area",
        );
        assert!(st.review.is_none(), "the failed resolve opened no interface");
    }

    #[test]
    fn enter_on_a_queued_review_opens_the_slot_picker_over_the_free_slots() {
        // AC1: a queued review (not on a slot) resolves to the free review slots
        // and raises the "Load for review" picker over them — not the interface.
        let stub = Arc::new(StubReviewBackend::default());
        stub.stage_resolve(Ok(ResolvedReview::Queued {
            title: "Fix login".into(),
            slots: vec![slot("review-1"), slot("review-2")],
        }));
        let mut st = test_state();
        st.review_backend = stub.clone();
        st.begin_review("T-1".into());
        pump_review(&mut st);
        match &st.overlay {
            Some(ActiveOverlay::ReviewConfirm { task_id, dialog }) => {
                assert_eq!(task_id, "T-1");
                assert!(dialog.has_slots(), "the picker lists the free slots");
                assert!(dialog.is_picker(), "two free slots → a picker");
            }
            other => panic!("expected the slot picker, got {:?}", other.is_some()),
        }
        // The main area has NOT switched to a review (nothing is loaded yet).
        assert!(!matches!(st.main_view, MainView::Review(_)));
        assert!(st.review.is_none());
    }

    #[test]
    fn every_review_slot_busy_offers_the_slots_to_bump() {
        // bump-queued-review: occupied slots are listed with what they serve and
        // whether their agent is busy, instead of a dead-end "all busy" report.
        let stub = Arc::new(StubReviewBackend::default());
        stub.stage_resolve(Ok(ResolvedReview::Queued {
            title: "Session reconnect".into(),
            slots: vec![occupied("review", false), occupied("review2", true)],
        }));
        let mut st = test_state();
        st.review_backend = stub.clone();
        st.begin_review("T-2".into());
        pump_review(&mut st);
        match &st.overlay {
            Some(ActiveOverlay::ReviewConfirm { dialog, .. }) => {
                assert!(dialog.is_picker(), "both occupied slots are offered");
            }
            other => panic!("expected the slot picker, got {:?}", other.is_some()),
        }
        assert!(stub.load_calls.lock().unwrap().is_empty());
    }

    #[test]
    fn picking_an_idle_occupied_slot_bumps_and_opens_on_review_opened() {
        let stub = Arc::new(StubReviewBackend::default());
        stub.stage_resolve(Ok(ResolvedReview::Queued {
            title: "Session reconnect".into(),
            slots: vec![occupied("review", false)],
        }));
        *stub.bump_result.lock().unwrap() = Some(Ok(shelbi_app::review::Bumped::Loaded));
        let mut st = test_state();
        st.review_backend = stub.clone();
        st.begin_review("T-2".into());
        pump_review(&mut st);
        st.apply_overlay_event(OverlayEvent::ReviewConfirmed {
            task_id: "T-2".into(),
            slot: "review".into(),
        });
        pump_review(&mut st);
        assert_eq!(
            &*stub.bump_calls.lock().unwrap(),
            &[("proj".into(), "T-2".into(), "review".into())],
            "an occupied slot is a bump, not a load"
        );
        assert!(stub.load_calls.lock().unwrap().is_empty());
        assert_eq!(st.review_open_pending.as_deref(), Some("T-2"), "swapped at once: open on ReviewOpened");
    }

    #[test]
    fn a_bump_onto_a_busy_agent_waits_without_taking_the_view() {
        let stub = Arc::new(StubReviewBackend::default());
        stub.stage_resolve(Ok(ResolvedReview::Queued {
            title: "Session reconnect".into(),
            slots: vec![occupied("review", true)],
        }));
        *stub.bump_result.lock().unwrap() = Some(Ok(shelbi_app::review::Bumped::Waiting));
        let mut st = test_state();
        st.review_backend = stub.clone();
        st.begin_review("T-2".into());
        pump_review(&mut st);
        st.apply_overlay_event(OverlayEvent::ReviewConfirmed {
            task_id: "T-2".into(),
            slot: "review".into(),
        });
        pump_review(&mut st);
        assert!(st.review_open_pending.is_none(), "the hub's later swap never steals the view");
        assert_eq!(
            st.status.as_deref(),
            Some("Waiting for review to finish its turn, then loading \"Session reconnect\"…")
        );
    }

    /// A sidebar model holding `task`'s bump onto `review`, failed or not.
    fn with_bump(st: &mut ShellState, task: &str, error: Option<&str>) {
        let mut model = SidebarModel::default();
        model.review_bumps.push(shelbi_app::view::ReviewBumpNote {
            task_id: task.into(),
            workspace: "review".into(),
            title: "Session reconnect".into(),
            waiting_for: Some("Desktop app".into()),
            error: error.map(str::to_string),
        });
        st.sidebar_model = Some(model);
    }

    /// The unbumps asked for by now (they run on a thread of their own).
    fn unbumps(stub: &StubReviewBackend, n: usize) -> Vec<(String, String, String)> {
        let deadline = Instant::now() + crate::TEST_WAIT;
        while Instant::now() < deadline {
            let calls = stub.unbump_calls.lock().unwrap().clone();
            if calls.len() >= n {
                return calls;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        panic!("the unbump never ran");
    }

    #[test]
    fn a_waiting_row_offers_to_stop_and_stopping_cancels_the_bump() {
        let stub = Arc::new(StubReviewBackend::default());
        let mut st = test_state();
        st.review_backend = stub.clone();
        with_bump(&mut st, "T-2", None);
        st.begin_review("T-2".into());
        match &st.overlay {
            Some(ActiveOverlay::ReviewConfirm { task_id, dialog }) => {
                assert_eq!(task_id, "T-2");
                assert!(dialog.pending_message().is_some_and(|m| m.starts_with("Waiting for review")));
            }
            other => panic!("expected the wait dialog, got {:?}", other.is_some()),
        }
        assert!(st.review_rx.is_none(), "no resolve: the row is waiting already");

        // Keep waiting changes nothing.
        st.apply_overlay_event(OverlayEvent::ReviewCancelled);
        assert!(stub.unbump_calls.lock().unwrap().is_empty());

        // Stop waiting cancels the bump on its workspace and drops the note.
        st.begin_review("T-2".into());
        st.apply_overlay_event(OverlayEvent::ReviewStopWaiting { task_id: "T-2".into() });
        assert_eq!(unbumps(&stub, 1), vec![("proj".into(), "T-2".into(), "review".into())]);
        assert!(st.sidebar_model.as_ref().unwrap().bump_for("T-2").is_none());
        assert!(stub.load_calls.lock().unwrap().is_empty() && stub.bump_calls.lock().unwrap().is_empty());
    }

    #[test]
    fn a_failed_bump_picks_again() {
        let stub = Arc::new(StubReviewBackend::default());
        stub.stage_resolve(Ok(ResolvedReview::Queued {
            title: "Session reconnect".into(),
            slots: vec![occupied("review", true)],
        }));
        let mut st = test_state();
        st.review_backend = stub.clone();
        with_bump(&mut st, "T-2", Some("boom"));
        st.begin_review("T-2".into());
        assert!(matches!(&st.overlay, Some(ActiveOverlay::ReviewConfirm { dialog, .. })
            if dialog.pending_message().is_some_and(|m| m.starts_with("Couldn't load"))));
        st.apply_overlay_event(OverlayEvent::ReviewPickAgain { task_id: "T-2".into() });
        assert_eq!(unbumps(&stub, 1).len(), 1, "the failure is dismissed");
        pump_review(&mut st);
        assert!(
            matches!(&st.overlay, Some(ActiveOverlay::ReviewConfirm { dialog, .. }) if dialog.slot_count() == 1),
            "then the picker opens again"
        );
    }

    #[test]
    fn confirming_loads_through_the_daemon_then_review_opened_opens_the_interface() {
        // AC2: confirming a free slot loads the task through the (stubbed) daemon
        // off the UI thread, and the daemon's ReviewOpened event opens the native
        // interface once the slot is serving.
        let stub = Arc::new(StubReviewBackend::default());
        stub.stage_resolve(Ok(ResolvedReview::Queued {
            title: "Fix login".into(),
            slots: vec![slot("review-1")],
        }));
        stub.stage_load(Ok(()));
        let mut st = test_state();
        st.review_backend = stub.clone();

        // Open the picker, then confirm its single slot.
        st.begin_review("T-1".into());
        pump_review(&mut st);
        assert!(matches!(st.overlay, Some(ActiveOverlay::ReviewConfirm { .. })));
        st.apply_overlay_event(OverlayEvent::ReviewConfirmed {
            task_id: "T-1".into(),
            slot: "review-1".into(),
        });
        // The confirm closes the overlay, records the task as pending its serve,
        // and dispatches the load off-thread.
        assert!(st.overlay.is_none());
        assert_eq!(st.review_open_pending.as_deref(), Some("T-1"));
        pump_review(&mut st); // the load job lands
        assert_eq!(
            &*stub.load_calls.lock().unwrap(),
            &[("proj".into(), "T-1".into(), "review-1".into())],
            "the load routes to the daemon for the chosen slot"
        );
        // The load succeeded; still waiting for the serve event (no interface yet).
        assert_eq!(st.review_open_pending.as_deref(), Some("T-1"));
        assert!(st.review.is_none());

        // The daemon reports the slot serving: the interface opens for this task.
        stub.stage_resolve(Ok(ResolvedReview::Serving(ReviewOpenParams {
            task_id: "T-1".into(),
            slot: "review-1".into(),
            worktree: "/wt".into(),
            editor_name: "Vim".into(),
            apps: Default::default(),
            has_review_url: false,
            task: None,
        })));
        st.apply_layout_event(shelbi_state::LayoutEvent::ReviewOpened {
            workspace: "review-1".into(),
            task: "T-1".into(),
        });
        pump_review(&mut st); // the re-resolve (now serving) lands
        assert!(matches!(st.main_view, MainView::Review(id) if id == "T-1"));
        assert_eq!(st.review.as_ref().map(|r| r.task_id()), Some("T-1"));
        assert!(st.review_open_pending.is_none());
    }

    /// A result issue opens its result card, with no slot, no picker and no
    /// review interface. Accept on a failed result asks first, then reaches
    /// the daemon as the review's approve; Send Back opens the reject prompt.
    #[test]
    fn a_result_issue_opens_its_card_and_decides_without_a_slot() {
        use shelbi_app::review::result::{ResultInfo, ResultRound};
        let stub = Arc::new(StubReviewBackend::default());
        let mut st = test_state();
        st.review_backend = stub.clone();
        let info = ResultInfo {
            task_id: "T-9".into(),
            title: "Deploy".into(),
            rounds: vec![ResultRound {
                round: 1,
                outcome: shelbi_core::ResultOutcome::Failed,
                links: Vec::new(),
                body: "Health checks failed.".into(),
                workspace: Some("alpha".into()),
                saved_at: chrono::Utc::now(),
            }],
            ..Default::default()
        };
        stub.stage_resolve(Ok(ResolvedReview::Result(Box::new(info.clone()))));
        st.begin_review("T-9".into());
        pump_review(&mut st);
        assert!(st.review.is_none() && !matches!(st.main_view, MainView::Review(_)), "no review interface");
        assert!(stub.load_calls.lock().unwrap().is_empty(), "nothing loads onto a slot");
        let Some(ActiveOverlay::ResultReview(_)) = &st.overlay else {
            panic!("the result card is up");
        };
        let mut term = Terminal::new(ratatui::backend::TestBackend::new(120, 40)).unwrap();
        draw_frame(&mut term, &mut st).unwrap();
        let screen = screen_text(&term);
        assert!(screen.contains("✗ Result · failed") && screen.contains("Health checks failed."), "{screen}");

        // Accept asks first; Accept Anyway decides.
        let enter = Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        st.handle_event(enter.clone());
        draw_frame(&mut term, &mut st).unwrap();
        assert!(
            screen_text(&term).contains(shelbi_app::review::result::ACCEPT_FAILED_QUESTION),
            "the card asks"
        );
        assert!(stub.decided.lock().unwrap().is_empty());
        st.handle_event(Event::Key(KeyEvent::new(KeyCode::Left, KeyModifiers::NONE)));
        st.handle_event(enter);
        assert!(st.overlay.is_none(), "the card closes on the decision");
        pump_decision(&mut st);
        let decided = stub.decided.lock().unwrap().clone();
        assert!(
            matches!(&decided[..], [Mutation::ApproveReview { id, .. }] if id == "T-9"),
            "{decided:?}"
        );

        // Send Back: the reject prompt in the card's place.
        stub.stage_resolve(Ok(ResolvedReview::Result(Box::new(info))));
        st.begin_review("T-9".into());
        pump_review(&mut st);
        st.apply_overlay_event(OverlayEvent::ResultSendBack { task_id: "T-9".into() });
        assert!(matches!(st.overlay, Some(ActiveOverlay::RejectReason { ref task_id, .. }) if task_id == "T-9"));
    }

    /// An issue of a project with No Git opens the same card, listing the
    /// files it changed; Open Folder shows the folder and leaves the card up.
    #[test]
    fn a_folder_issue_opens_its_changed_files() {
        use shelbi_app::review::result::{FolderReview, ResultInfo};
        use shelbi_state::folder_listing::{Change, ChangeKind, FolderChanges};
        let stub = Arc::new(StubReviewBackend::default());
        let mut st = test_state();
        st.review_backend = stub.clone();
        stub.stage_resolve(Ok(ResolvedReview::Result(Box::new(ResultInfo {
            task_id: "T-9".into(),
            title: "Update the checklist".into(),
            result_optional: true,
            folder: Some(FolderReview {
                path: "/w/handbook".into(),
                label: "/w/handbook".into(),
                changes: Some(FolderChanges {
                    total: 1,
                    files: vec![Change { path: "checklist.md".into(), kind: ChangeKind::Modified }],
                    gave_up: false,
                }),
            }),
            ..Default::default()
        }))));
        st.begin_review("T-9".into());
        pump_review(&mut st);
        assert!(stub.load_calls.lock().unwrap().is_empty(), "nothing loads onto a slot");
        let mut term = Terminal::new(ratatui::backend::TestBackend::new(120, 40)).unwrap();
        draw_frame(&mut term, &mut st).unwrap();
        let screen = screen_text(&term);
        assert!(screen.contains("Changed files · 1") && screen.contains("M  checklist.md"), "{screen}");

        for code in [KeyCode::Right, KeyCode::Right, KeyCode::Enter] {
            st.handle_event(Event::Key(KeyEvent::new(code, KeyModifiers::NONE)));
        }
        assert_eq!(st.opened_urls, ["/w/handbook"]);
        assert!(matches!(st.overlay, Some(ActiveOverlay::ResultReview(_))), "the card stays");
    }

    #[test]
    fn a_clicked_review_row_hands_its_content_the_keys_once_it_is_up() {
        // nav-click-focuses-content: the click's wish rides the async open to
        // the interface; Enter's open (show alone) leaves the keys on the panel.
        let stub = Arc::new(StubReviewBackend::default());
        let mut st = test_state();
        st.review_backend = stub.clone();
        let serving = |task: &str| {
            Ok(ResolvedReview::Serving(ReviewOpenParams {
                task_id: task.into(),
                slot: "review-1".into(),
                worktree: "/wt".into(),
                editor_name: "Vim".into(),
                apps: Default::default(),
                has_review_url: false,
                task: None,
            }))
        };

        // Enter: no wish.
        stub.stage_resolve(serving("T-1"));
        st.show(RowTarget::Review("T-1".into()));
        pump_review(&mut st);
        assert!(matches!(st.main_view, MainView::Review(ref id) if id == "T-1"));
        assert!(!st.review.as_ref().unwrap().wants_content(), "Enter keeps the panel's keys");

        // A click on the review already shown: its content wants the keys now.
        st.show(RowTarget::Review("T-1".into()));
        st.want_content_on_open();
        assert!(st.review.as_ref().unwrap().wants_content());
        assert!(!st.content_on_open);

        // A click on another review: the wish waits for its interface.
        stub.stage_resolve(serving("T-2"));
        st.show(RowTarget::Review("T-2".into()));
        st.want_content_on_open();
        assert!(st.content_on_open, "the open is still in flight");
        pump_review(&mut st);
        assert!(matches!(st.main_view, MainView::Review(ref id) if id == "T-2"));
        assert!(st.review.as_ref().unwrap().wants_content(), "the new review wants its content");
        assert!(!st.content_on_open, "taken by the interface");

        // A keyboard open after a click starts over.
        st.content_on_open = true;
        stub.stage_resolve(serving("T-3"));
        st.show(RowTarget::Review("T-3".into()));
        pump_review(&mut st);
        assert!(!st.review.as_ref().unwrap().wants_content());
    }

    #[test]
    fn a_background_review_opened_for_another_task_never_steals_the_view() {
        // A ReviewOpened this client did not initiate (another client's load, a
        // poller resume) must not open an interface here — matching the tmux
        // sidebar's no-focus resume.
        let stub = Arc::new(StubReviewBackend::default());
        let mut st = test_state();
        st.review_backend = stub.clone();
        // Not pending anything.
        st.apply_layout_event(shelbi_state::LayoutEvent::ReviewOpened {
            workspace: "review-1".into(),
            task: "someone-elses".into(),
        });
        assert!(st.review.is_none());
        assert!(!matches!(st.main_view, MainView::Review(_)));
        assert!(st.review_rx.is_none(), "no resolve was kicked off");
    }

    #[test]
    fn layout_splits_sidebar_and_main() {
        let area = Rect::new(0, 0, 100, 40);
        let (sb, main) = layout(area, 28);
        assert_eq!(sb, Rect::new(0, 0, 28, 40));
        assert_eq!(main, Rect::new(28, 0, 72, 40));
    }

    #[test]
    fn layout_clamps_a_too_wide_sidebar() {
        let area = Rect::new(0, 0, 10, 5);
        let (sb, main) = layout(area, 28);
        assert_eq!(sb.width, 9, "sidebar leaves at least one column for main");
        assert_eq!(main.width, 1);
    }

    #[test]
    fn keyboard_notice_is_emitted_exactly_once() {
        // Inside tmux with no kitty-protocol round-trip (the shape AC9 names).
        let caps = Caps {
            kitty: false,
            truecolor: true,
            nested: Some(caps::Nesting::Tmux),
            emoji: true,
        };
        let mut st = ShellState::new("proj", Arc::new(NoopConnector), caps);
        // Armed at startup; within the window it paints the tmux-tailored notice.
        let now = Instant::now();
        let text = st.notice_text(now).expect("notice is armed without the kitty protocol");
        assert!(text.contains("extended-keys"), "the tmux fix is named: {text}");
        assert!(st.notice_text(now).is_some(), "still showing within the window");
        // Past the deadline it clears...
        let later = now + Duration::from_secs(NOTICE_SECS + 1);
        assert!(st.notice_text(later).is_none(), "the notice hides after its deadline");
        // ...and never re-arms, even if queried again with an earlier instant:
        // the banner is emitted exactly once per run.
        assert!(st.notice_text(now).is_none(), "the notice is never shown a second time");
    }

    #[test]
    fn no_keyboard_notice_when_the_protocol_round_trips() {
        let caps = Caps {
            kitty: true,
            truecolor: true,
            nested: Some(caps::Nesting::Tmux),
            emoji: true,
        };
        let mut st = ShellState::new("proj", Arc::new(NoopConnector), caps);
        assert!(st.notice_text(Instant::now()).is_none(), "kitty present → no notice");
    }

    #[test]
    fn is_actionable_ignores_releases() {
        use crossterm::event::{KeyEventKind, KeyEventState};
        let press = KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE);
        assert!(terminal_view::is_actionable(&press));
        let release = KeyEvent {
            code: KeyCode::Char('a'),
            modifiers: KeyModifiers::NONE,
            kind: KeyEventKind::Release,
            state: KeyEventState::NONE,
        };
        assert!(!terminal_view::is_actionable(&release));
    }

    // --- Phase 4f: project switching, quit actions, re-exec ------------------

    use std::sync::Mutex;

    /// Records the project/shelbi quit calls the shell makes.
    #[derive(Default)]
    struct RecordingLifecycle {
        calls: Mutex<Vec<String>>,
    }
    impl ShellLifecycle for RecordingLifecycle {
        fn quit_project(&self, project: &str) {
            self.calls.lock().unwrap().push(format!("quit_project:{project}"));
        }
        fn quit_shelbi(&self) {
            self.calls.lock().unwrap().push("quit_shelbi".into());
        }
        fn close_project(&self, project: &str) -> Result<(), String> {
            self.calls.lock().unwrap().push(format!("close_project:{project}"));
            Ok(())
        }
    }

    fn test_state_with(lifecycle: Arc<RecordingLifecycle>) -> ShellState {
        let caps = Caps {
            kitty: true,
            truecolor: true,
            nested: None,
            emoji: true,
        };
        let mut st = ShellState::new_with(
            "proj",
            Arc::new(NoopConnector),
            caps,
            lifecycle,
            Arc::new(ScriptedBootstrap::default()),
        );
        // Hub-free workers so `switch_project` doesn't touch the socket in tests.
        st.make_workers = recording_workers_factory(Arc::new(Mutex::new(Vec::new())));
        st
    }

    /// A bootstrap that blocks until the test releases its gate, standing in for
    /// a slow daemon/dashboard start (`rt-tui-headless-startup-block`).
    struct BlockingBootstrap {
        started: Arc<std::sync::atomic::AtomicBool>,
        gate: Mutex<std::sync::mpsc::Receiver<()>>,
    }
    impl Bootstrap for BlockingBootstrap {
        fn bootstrap(&self, _project: &str) -> Result<(), String> {
            self.started
                .store(true, std::sync::atomic::Ordering::SeqCst);
            // Block here until the test opens the gate — a slow bootstrap.
            let _ = self.gate.lock().unwrap().recv();
            Ok(())
        }
    }

    #[test]
    fn a_slow_bootstrap_never_blocks_the_ui_thread() {
        use std::sync::atomic::{AtomicBool, Ordering};
        // The headless-startup bug was the shell drawing nothing until the
        // daemon/dashboard bootstrap finished. Prove the inverse: with the
        // bootstrap wedged, the shell's event-loop calls stay non-blocking and
        // input is still handled (so the first frame — drawn by the loop before
        // this ever completes — is never gated on it).
        let caps = Caps {
            kitty: true,
            truecolor: true,
            nested: None,
            emoji: true,
        };
        let (open_gate, gate) = std::sync::mpsc::channel();
        let started = Arc::new(AtomicBool::new(false));
        let boot = Arc::new(BlockingBootstrap {
            started: started.clone(),
            gate: Mutex::new(gate),
        });
        let mut st = ShellState::new_with(
            "proj",
            Arc::new(NoopConnector),
            caps,
            Arc::new(RecordingLifecycle::default()),
            boot,
        );

        st.spawn_startup();
        // The bootstrap thread is running (and now wedged on the gate).
        let ran = wait_until(crate::TEST_WAIT, || started.load(Ordering::SeqCst));
        assert!(ran, "the bootstrap runs off the UI thread");

        // Polling it does not block, and reports not-yet-done while wedged.
        assert!(!st.poll_startup(), "a pending bootstrap leaves poll_startup non-blocking");

        // The shell is fully interactive meanwhile: Ctrl+Space opens the palette.
        st.handle_key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::CONTROL));
        assert!(
            matches!(st.overlay, Some(ActiveOverlay::Palette(_))),
            "input is handled while the bootstrap is still running"
        );

        // Release the gate; the job completes and poll_startup folds it in.
        open_gate.send(()).unwrap();
        let done = wait_until(crate::TEST_WAIT, || st.poll_startup());
        assert!(done, "poll_startup reports completion once the bootstrap returns");
    }

    /// A bootstrap whose project needs onboarding until the test says not,
    /// recording what it brought up (`orch-onboarding`).
    #[derive(Default)]
    struct OnboardingBootstrap {
        set_up: std::sync::atomic::AtomicBool,
        launched: Mutex<Vec<String>>,
        held_open: Mutex<Vec<String>>,
    }
    impl Bootstrap for OnboardingBootstrap {
        fn bootstrap(&self, project: &str) -> Result<(), String> {
            self.launched.lock().unwrap().push(project.to_string());
            Ok(())
        }
        fn needs_onboarding(&self, _project: &str) -> bool {
            !self.set_up.load(std::sync::atomic::Ordering::SeqCst)
        }
        fn hold_open(&self, project: &str) {
            self.held_open.lock().unwrap().push(project.to_string());
        }
    }

    #[test]
    fn a_project_that_needs_onboarding_shows_it_and_starts_no_orchestrator() {
        use std::sync::atomic::Ordering;
        let lock = crate::test_support::ENV_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let _home = shelbi_app::settings::agents::fixture::Home::new("shell-onb", "proj", lock);
        let caps = Caps { kitty: true, truecolor: true, nested: None, emoji: true };
        let boot = Arc::new(OnboardingBootstrap::default());
        let mut st = ShellState::new_with(
            "proj",
            Arc::new(NoopConnector),
            caps,
            Arc::new(RecordingLifecycle::default()),
            boot.clone(),
        );
        st.show(RowTarget::Session(SessionRef::Orchestrator));
        st.spawn_startup();
        assert!(wait_until(crate::TEST_WAIT, || st.poll_startup()));
        assert!(st.onboarding_shown(), "the Orchestrator view shows the onboarding");
        assert!(boot.launched.lock().unwrap().is_empty(), "no orchestrator started on its own");
        assert_eq!(*boot.held_open.lock().unwrap(), ["proj"], "recorded open, so the daemon stays up");

        // Its keys reach the page, not a session: Enter is Get started.
        st.client.focus_main();
        st.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(
            st.onboarding.as_ref().map(|p| p.step()),
            Some(shelbi_app::view::OnboardingStep::Harness)
        );
        // Another view hides it; the Orchestrator view shows it again.
        st.show(RowTarget::Native(View::Issues));
        assert!(!st.onboarding_shown());
        st.show(RowTarget::Session(SessionRef::Orchestrator));
        assert!(st.onboarding_shown());

        // Launch Orchestrator's save landed: the startup launches it now.
        boot.set_up.store(true, Ordering::SeqCst);
        st.apply_onboarding_action(onboarding::PageAction::Launch);
        assert!(wait_until(crate::TEST_WAIT, || st.poll_startup()));
        assert_eq!(*boot.launched.lock().unwrap(), ["proj"]);
        assert!(st.onboarding.is_none() && !st.onboarding_shown(), "the terminal shows");
    }

    /// A bootstrap that records every project it was asked to bring up. A project
    /// with a gate registered (see [`ScriptedBootstrap::gate`]) blocks until the
    /// test sends its result; any other returns `Ok(())` at once. Stands in for
    /// the daemon/dashboard bootstrap so a project switch touches no real
    /// orchestrator in tests.
    #[derive(Default)]
    struct ScriptedBootstrap {
        calls: Mutex<Vec<String>>,
        gates: Mutex<std::collections::HashMap<String, Receiver<Result<(), String>>>>,
        /// Projects whose bootstrap has returned (set just before returning).
        finished: Mutex<Vec<String>>,
    }
    impl ScriptedBootstrap {
        /// Gate `project`'s bootstrap; the returned sender releases it with a result.
        fn gate(&self, project: &str) -> std::sync::mpsc::Sender<Result<(), String>> {
            let (tx, rx) = std::sync::mpsc::channel();
            self.gates.lock().unwrap().insert(project.to_string(), rx);
            tx
        }
        fn calls(&self) -> Vec<String> {
            self.calls.lock().unwrap().clone()
        }
        fn finished(&self, project: &str) -> bool {
            self.finished.lock().unwrap().iter().any(|p| p == project)
        }
    }
    impl Bootstrap for ScriptedBootstrap {
        fn bootstrap(&self, project: &str) -> Result<(), String> {
            self.calls.lock().unwrap().push(project.to_string());
            let gate = self.gates.lock().unwrap().remove(project);
            let result = match gate {
                Some(rx) => rx.recv().unwrap_or(Ok(())),
                None => Ok(()),
            };
            self.finished.lock().unwrap().push(project.to_string());
            result
        }
    }

    fn scripted_state(boot: Arc<ScriptedBootstrap>) -> ShellState {
        let caps = Caps {
            kitty: true,
            truecolor: true,
            nested: None,
            emoji: true,
        };
        let mut st = ShellState::new_with(
            "proj",
            Arc::new(NoopConnector),
            caps,
            Arc::new(RecordingLifecycle::default()),
            boot,
        );
        st.make_workers = recording_workers_factory(Arc::new(Mutex::new(Vec::new())));
        st
    }

    #[test]
    fn switching_projects_bootstraps_the_target_projects_orchestrator() {
        // The bug: only the launch project's orchestrator was ever started, so
        // switching into a project whose orchestrator wasn't running left its
        // orchestrator view empty. A switch must run the same off-thread
        // bootstrap a fresh launch in that project runs.
        let boot = Arc::new(ScriptedBootstrap::default());
        let release_beta = boot.gate("beta");
        let mut st = scripted_state(boot.clone());

        st.switch_project("beta");
        // The switch returned while beta's bootstrap is still wedged on its gate:
        // it runs off the UI thread, and the starting status shows meanwhile.
        let ran = wait_until(crate::TEST_WAIT, || boot.calls() == ["beta"]);
        assert!(ran, "a switch bootstraps the target project: {:?}", boot.calls());
        assert_eq!(st.status.as_deref(), Some(STARTUP_STATUS));
        assert!(!st.poll_startup(), "the pending bootstrap never blocks the UI");

        release_beta.send(Ok(())).unwrap();
        let done = wait_until(crate::TEST_WAIT, || st.poll_startup());
        assert!(done, "beta's bootstrap result is folded in");
        assert_eq!(st.status, None, "the starting status clears once it is up");

        // Switching to the already-current project is a no-op: no second
        // bootstrap. Switching back bootstraps `proj` (ensure_dashboard is
        // idempotent for a live orchestrator, so this never double-launches).
        st.switch_project("beta");
        st.switch_project("proj");
        let ran = wait_until(crate::TEST_WAIT, || boot.calls() == ["beta", "proj"]);
        assert!(ran, "one bootstrap per real switch: {:?}", boot.calls());
    }

    #[test]
    fn switching_projects_asks_for_the_tools_the_target_takes() {
        use shelbi_app::prereqs::Needs;
        let mut st = scripted_state(Arc::new(ScriptedBootstrap::default()));
        // Only beta takes one that isn't installed.
        st.check_tools = Some(|project| (project == "beta").then(Needs::default));
        st.switch_project("beta");
        assert!(wait_until(crate::TEST_WAIT, || st.take_tools_needed().is_some()));
        assert!(st.tools_rx.is_none() && st.take_tools_needed().is_none(), "asked once");

        st.switch_project("proj");
        let answered = wait_until(crate::TEST_WAIT, || {
            assert_eq!(st.take_tools_needed(), None);
            st.tools_rx.is_none()
        });
        assert!(answered);
    }

    #[test]
    fn a_late_bootstrap_result_for_a_left_project_is_ignored() {
        // A bootstrap for project A that finishes after the user switched to B
        // must not re-attach or put a status into B's view.
        let boot = Arc::new(ScriptedBootstrap::default());
        let release_proj = boot.gate("proj");
        let release_beta = boot.gate("beta");
        let mut st = scripted_state(boot.clone());

        // The launch project's bootstrap is in flight...
        st.status = Some(STARTUP_STATUS.to_string());
        st.spawn_startup();
        assert!(wait_until(crate::TEST_WAIT, || boot.calls() == ["proj"]));
        // ...when the user switches to beta (whose bootstrap is also pending).
        st.switch_project("beta");
        assert!(wait_until(crate::TEST_WAIT, || boot.calls() == ["proj", "beta"]));

        // proj's bootstrap now fails late. Its result must never surface.
        release_proj.send(Err("proj failed".into())).unwrap();
        assert!(wait_until(crate::TEST_WAIT, || boot.finished("proj")));
        for _ in 0..20 {
            assert!(!st.poll_startup(), "a stale result is not folded into beta");
            std::thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(
            st.status.as_deref(),
            Some(STARTUP_STATUS),
            "beta's status is untouched by proj's late failure"
        );

        // beta's own result still lands.
        release_beta.send(Err("beta failed".into())).unwrap();
        assert!(wait_until(crate::TEST_WAIT, || st.poll_startup()));
        assert_eq!(st.status.as_deref(), Some("beta failed"));
    }

    #[test]
    fn poll_startup_drops_a_job_keyed_to_another_project() {
        // Belt-and-braces for the project key: a finished job whose project isn't
        // the current one is dropped without touching status or the view.
        let boot = Arc::new(ScriptedBootstrap::default());
        let mut st = scripted_state(boot);
        let (tx, rx) = std::sync::mpsc::channel();
        tx.send(Err("other failed".into())).unwrap();
        st.startup_rx = Some(("other".into(), rx));
        st.status = None;
        assert!(!st.poll_startup());
        assert!(st.startup_rx.is_none(), "the stale job is dropped");
        assert_eq!(st.status, None);
    }

    /// Spin until `f` is true or `timeout` elapses (bounded; never a hard hang).
    fn wait_until(timeout: Duration, mut f: impl FnMut() -> bool) -> bool {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if f() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        f()
    }

    #[test]
    fn view_target_mapping_round_trips() {
        for view in [
            View::Issues,
            View::Activity,
            View::Machines,
            View::Session("orch".into()),
            View::Session("alpha".into()),
        ] {
            let rt = view_to_row_target(&view);
            assert_eq!(row_target_to_view(&rt), Some(view));
        }
        // The orchestrator chat maps to the Orchestrator session ref.
        assert_eq!(
            view_to_row_target(&View::Session("orch".into())),
            RowTarget::Session(SessionRef::Orchestrator)
        );
    }

    #[test]
    fn switching_projects_restores_each_projects_last_view() {
        // AC1: switching projects restores each project's last view for this
        // client. Drive the shell as a user would: open views, switch away,
        // switch back, and confirm the main area lands where it was left.
        let mut st = test_state_with(Arc::new(RecordingLifecycle::default()));
        // On `proj`, open the Activity view.
        st.show(RowTarget::Native(View::Activity));
        assert!(matches!(st.main_view, MainView::Native(View::Activity)));

        // Switch to `beta`: lands on beta's default (Issues), not proj's.
        st.switch_project("beta");
        assert_eq!(st.client.project(), Some("beta"));
        assert!(matches!(st.main_view, MainView::Native(View::Issues)));
        // On beta, open Machines.
        st.show(RowTarget::Native(View::Machines));

        // Back to proj: the Activity view is restored.
        st.switch_project("proj");
        assert!(
            matches!(st.main_view, MainView::Native(View::Activity)),
            "proj's last view (Activity) must be restored"
        );
        // Back to beta: Machines is restored.
        st.switch_project("beta");
        assert!(matches!(st.main_view, MainView::Native(View::Machines)));
    }

    #[test]
    fn the_refresh_source_follows_the_current_project_after_a_switch() {
        // AC5: the snapshot refresher (which feeds the sidebar, board, activity
        // and machines views) must be rebuilt for the new project on every switch,
        // not stay pinned to the launch project. A recording factory logs the
        // project each (re)build is asked for, so the log must trace the switches.
        let log = Arc::new(Mutex::new(Vec::new()));
        let mut st = test_state();
        st.make_workers = recording_workers_factory(log.clone());

        // Start the workers for the launch project (as `run_with` does once).
        st.start_project_workers();
        assert_eq!(*log.lock().unwrap(), vec!["proj".to_string()]);

        // Switching rebuilds the refresher for the new project…
        st.switch_project("beta");
        // …and switching back rebuilds it again for the original.
        st.switch_project("proj");
        assert_eq!(
            *log.lock().unwrap(),
            vec!["proj".to_string(), "beta".to_string(), "proj".to_string()],
            "the refresh source must follow the current project across switches"
        );

        // A no-op switch to the already-current project rebuilds nothing.
        st.switch_project("proj");
        assert_eq!(
            log.lock().unwrap().len(),
            3,
            "switching to the current project must not rebuild the workers"
        );
    }

    #[test]
    fn a_switch_discards_a_snapshot_left_in_flight_from_the_old_project() {
        // AC3: a snapshot produced by the old project's refresher but not yet
        // folded in must never be rendered after the switch. The switch drops the
        // old worker bundle (and its snapshot receiver), so `latest_snapshot` only
        // ever sees the new project's refresher.
        let mut st = test_state();
        // Each project's refresher tags its snapshot with the project name.
        st.make_workers = Arc::new(|project: &str| {
            let proj = project.to_string();
            let refresher = refresh::spawn(move |_g| tagged_snapshot(&proj));
            let proj_activity = project.to_string();
            let activity_refresher =
                refresh::spawn(move |_g| ActivityData::tagged_for_test(&proj_activity));
            let closed_refresher = refresh::spawn(|_g| Err("unread".to_string()));
            let (_ctx, change_rx) = std::sync::mpsc::channel();
            let (_ltx, layout_rx) = std::sync::mpsc::channel();
            ProjectWorkers {
                refresher,
                activity_refresher,
                closed_refresher,
                changelog_refresher: refresh::spawn(|_g| None),
                change_rx,
                connected: Arc::new(AtomicBool::new(true)),
                layout_rx,
                _changes: None,
                _layout_sub: None,
            }
        });

        // Start proj's workers (requests a refresh) but do NOT drain it: proj's
        // snapshot is now in flight. Switching drops proj's bundle — and with it
        // that snapshot — and builds beta's.
        st.start_project_workers();
        st.switch_project("beta");

        // Bounded wait (no fixed sleep) for a snapshot to become available; it can
        // only come from beta's refresher, never proj's dropped one.
        let deadline = Instant::now() + crate::TEST_WAIT;
        let snap = loop {
            if let Some(s) = st.latest_snapshot() {
                break s;
            }
            assert!(
                Instant::now() < deadline,
                "the new project's snapshot never arrived"
            );
            std::thread::yield_now();
        };
        assert_eq!(
            snap.sidebar.expect("tagged sidebar").project_label,
            "beta",
            "after the switch latest_snapshot yields only the new project's data; \
             the in-flight proj snapshot was discarded"
        );
    }

    #[test]
    fn the_activity_source_follows_the_current_project_after_a_switch() {
        // Rework (#1631 landed a second, activity-only refresher): the activity
        // feed now also lives in the per-project worker bundle, so after a switch
        // its data must come from the new project — not stay pinned to the launch
        // one. The recording factory's activity refresher tags each read with the
        // project it was built for, so `latest_activity` traces the switches.
        let mut st = test_state();
        let log = Arc::new(Mutex::new(Vec::new()));
        st.make_workers = recording_workers_factory(log);

        st.start_project_workers();
        assert_eq!(
            wait_for_activity_tag(&st).as_deref(),
            Some("proj"),
            "the launch project's activity data"
        );

        st.switch_project("beta");
        assert_eq!(
            wait_for_activity_tag(&st).as_deref(),
            Some("beta"),
            "after the switch the activity data comes from the new project"
        );

        st.switch_project("proj");
        assert_eq!(
            wait_for_activity_tag(&st).as_deref(),
            Some("proj"),
            "switching back follows the original project again"
        );
    }

    /// Bounded wait (no fixed sleep) for the current project's activity refresher
    /// to publish its first read, returning its [`ActivityData::tag_for_test`] tag.
    fn wait_for_activity_tag(st: &ShellState) -> Option<String> {
        let deadline = Instant::now() + crate::TEST_WAIT;
        loop {
            if let Some(a) = st.latest_activity() {
                return a.tag_for_test().map(str::to_string);
            }
            assert!(
                Instant::now() < deadline,
                "the activity refresher never published"
            );
            std::thread::yield_now();
        }
    }

    #[test]
    fn switch_rebuilds_the_embedded_apps_for_the_new_project() {
        // The embedded board / activity / machines apps carry the project their
        // card moves, `load more`, and workspace-open actions target. Before this
        // they stayed pinned to the launch project after a switch; the rebuild
        // moves every one onto the switched-to project.
        let mut st = test_state();
        assert_eq!(st.kanban.project_name, "proj");
        assert_eq!(st.activity.project_name, "proj");
        assert_eq!(st.machines.project_name, "proj");

        st.switch_project("beta");
        assert_eq!(st.kanban.project_name, "beta");
        assert_eq!(st.activity.project_name, "beta");
        assert_eq!(st.machines.project_name, "beta");
    }

    #[test]
    fn a_cold_switch_paints_a_skeleton_sidebar_for_the_target_project() {
        // AC1/AC4: switching into a not-yet-visited project shows the target
        // project's chrome at once — its nav rows plus a board-loading placeholder
        // — never the previous project's rows, and before any off-thread read.
        let mut st = test_state();
        // The launch project's model is populated (test_state applies one).
        assert!(st
            .sidebar_model
            .as_ref()
            .is_some_and(|m| !m.workspaces.is_empty()));

        st.switch_project("beta");
        let model = st.sidebar_model.as_ref().expect("a skeleton model");
        assert_eq!(model.project_label, "beta", "the target project's chrome");
        assert!(model.board_loading, "a visible loading state while data loads");
        assert!(
            model.workspaces.is_empty(),
            "no workspaces are shown from the previous (or any) project yet"
        );
        assert!(!model.nav.is_empty(), "the nav rows paint immediately");
    }

    #[test]
    fn a_warm_switch_restores_the_cached_sidebar_immediately() {
        // AC2: switching back to an already-visited project is visually immediate —
        // the sidebar it had is re-applied on the switch, not a loading skeleton,
        // so there is no flash while the first refresh runs.
        let mut st = test_state();
        // `proj` has a populated model (from test_state). Leaving it stashes that
        // model; returning restores it.
        let proj_workspaces = st
            .sidebar_model
            .as_ref()
            .expect("launch model")
            .workspaces
            .len();
        assert!(proj_workspaces > 0);

        st.switch_project("beta"); // stashes proj's model; beta is a skeleton
        assert!(st.sidebar_model.as_ref().unwrap().board_loading);

        st.switch_project("proj"); // back to proj: restored from cache, not skeleton
        let restored = st.sidebar_model.as_ref().expect("restored model");
        assert_eq!(restored.project_label, "proj");
        assert!(
            !restored.board_loading,
            "the cached model is applied, not a loading skeleton"
        );
        assert_eq!(
            restored.workspaces.len(),
            proj_workspaces,
            "the cached sidebar's workspaces are back at once"
        );
    }

    /// A config-only skeleton for `beta` as the prefetch would build it: its
    /// display label and declared workspace rows, each awaiting its state.
    fn beta_config_skeleton() -> SidebarModel {
        let mut m = SidebarModel::skeleton("beta");
        m.project_label = "Beta Board".into();
        m.board_loading = false;
        m.workspaces = ["gamma", "omega"]
            .iter()
            .map(|n| WorkspaceRow {
                name: (*n).into(),
                machine: "hub".into(),
                is_remote: false,
                current_task: None,
                agent: None,
                badge: shelbi_app::view::WorkspaceBadge::Loading,
                pause_reason: None,
                pause_detail: None,
                waiting_on: None,
            })
            .collect();
        m
    }

    #[test]
    fn a_cold_switch_paints_the_prefetched_config_skeleton_with_workspace_rows() {
        // A cold switch (no cached model) paints the target's prefetched config
        // skeleton: its label and workspace rows, each with the loading badge
        // instead of a claimed state, never the previous project's rows.
        let mut st = test_state();
        st.skeletons
            .lock()
            .unwrap()
            .insert("beta".into(), beta_config_skeleton());

        st.switch_project("beta");
        let model = st.sidebar_model.as_ref().expect("a skeleton model");
        assert_eq!(model.project_label, "Beta Board");
        let names: Vec<_> = model.workspaces.iter().map(|w| w.name.as_str()).collect();
        assert_eq!(names, ["gamma", "omega"], "the target's declared workspaces");

        let buf = render_sidebar_and_divider(&st, Rect::new(0, 0, 40, 30), false);
        let text: String = buf.content.iter().map(|c| c.symbol()).collect();
        assert!(text.contains("Beta Board") && text.contains("gamma"), "{text}");
        assert!(text.contains('…'), "rows show the loading badge: {text}");
        assert!(!text.contains("idle"), "a loading row claims no state: {text}");
        assert!(!text.contains("alpha"), "the previous project's rows are gone: {text}");
    }

    #[test]
    fn a_cached_model_wins_over_the_prefetched_skeleton_on_a_warm_switch() {
        // Warm switches stay as they were: the model the project had when it was
        // left beats its (state-less) config skeleton.
        let mut st = test_state();
        let mut proj_skeleton = beta_config_skeleton();
        proj_skeleton.project_label = "proj skeleton".into();
        st.skeletons.lock().unwrap().insert("proj".into(), proj_skeleton);
        st.switch_project("beta");
        st.switch_project("proj");
        let model = st.sidebar_model.as_ref().unwrap();
        assert_eq!(model.project_label, "proj", "the cached model, not the skeleton");
        assert_eq!(model.workspaces[0].badge, shelbi_app::view::WorkspaceBadge::Idle);
    }

    #[test]
    fn a_cold_switch_never_waits_on_the_previous_projects_in_flight_reads() {
        // The cold-switch stall: the switch retired the old project's worker
        // bundle *inline*, and its `Drop` joins every refresher thread — so a read
        // still in flight (the launch project's cold activity-title hydration,
        // measured ~20s on a large remote board) froze the UI on the previous
        // project until it finished. Wedge every read of the launch project and
        // prove the switch returns at once with the target's skeleton painted.
        use std::sync::atomic::{AtomicUsize, Ordering};
        let gate = Arc::new((Mutex::new(false), std::sync::Condvar::new()));
        let in_flight = Arc::new(AtomicUsize::new(0));
        let (g, started) = (gate.clone(), in_flight.clone());
        let factory: WorkersFactory = Arc::new(move |project: &str| {
            // A reader that blocks (up to 10s) until the gate opens, for the
            // launch project only; the target project's reads return at once.
            let wedge = {
                let (g, started, wedged) = (g.clone(), started.clone(), project == "proj");
                move || {
                    if wedged {
                        started.fetch_add(1, Ordering::SeqCst);
                        let (lock, cvar) = &*g;
                        let open = lock.lock().unwrap();
                        let _ = cvar.wait_timeout_while(open, Duration::from_secs(10), |o| !*o);
                    }
                }
            };
            let (w1, w2, w3) = (wedge.clone(), wedge.clone(), wedge);
            let (_ctx, change_rx) = std::sync::mpsc::channel();
            let (_ltx, layout_rx) = std::sync::mpsc::channel();
            ProjectWorkers {
                refresher: refresh::spawn(move |_g| {
                    w1();
                    ShellSnapshot { sidebar: None, board: None, activity: None, machines: None, jobs: None, reminders: None }
                }),
                activity_refresher: refresh::spawn(move |_g| {
                    w2();
                    ActivityData::tagged_for_test("x")
                }),
                closed_refresher: refresh::spawn(move |_g| {
                    w3();
                    Err("unread".to_string())
                }),
                changelog_refresher: refresh::spawn(|_g| None),
                change_rx,
                connected: Arc::new(AtomicBool::new(true)),
                layout_rx,
                _changes: None,
                _layout_sub: None,
            }
        });
        let mut st = test_state();
        st.make_workers = factory;
        st.start_project_workers();
        assert!(
            wait_until(crate::TEST_WAIT, || in_flight.load(Ordering::SeqCst) == 3),
            "all three launch-project reads are in flight (and wedged)"
        );
        st.skeletons
            .lock()
            .unwrap()
            .insert("beta".into(), beta_config_skeleton());

        let t0 = Instant::now();
        st.switch_project("beta");
        let took = t0.elapsed();
        assert!(
            took < Duration::from_secs(2),
            "the switch must not wait on the old project's reads (took {took:?})"
        );
        let model = st.sidebar_model.as_ref().expect("the switch-frame model");
        assert_eq!(model.project_label, "Beta Board", "the target's skeleton, at once");

        // Release the retired readers so their threads wind down.
        *gate.0.lock().unwrap() = true;
        gate.1.notify_all();
    }

    #[test]
    fn switching_projects_closes_the_previous_projects_review_interface() {
        // An open review interface renders over the sidebar column and main area
        // regardless of `main_view`, so a switch must drop it (and any in-flight
        // open) or the previous project's review stays painted over the new one.
        let mut st = test_state();
        st.main_view = MainView::Review("t-1".into());
        st.review = Some(ReviewInterface::new(
            "proj",
            st.connector.clone(),
            "t-1",
            "review-1",
            "/wt",
            "Vim",
            true,
            None,
        ));
        st.review_opening = Some("t-2".into());
        st.review_open_pending = Some("t-3".into());
        st.workspace_opening = Some("alpha".into());

        st.switch_project("beta");
        assert!(st.review.is_none(), "the old project's review interface is gone");
        assert!(st.workspace.is_none());
        assert!(st.review_opening.is_none() && st.review_open_pending.is_none());
        assert!(st.workspace_opening.is_none());
        assert!(!matches!(st.main_view, MainView::Review(_)));
    }

    #[test]
    fn close_ui_quits_without_touching_sessions() {
        // AC2: `q` closes the UI and every session keeps running. The close-UI
        // path must invoke NO lifecycle (quit-project/quit-shelbi) operation —
        // that is what leaves the agents alive for a reopen to reattach to.
        let life = Arc::new(RecordingLifecycle::default());
        let mut st = test_state_with(life.clone());
        st.quit(QuitAction::CloseUi);
        assert!(st.should_quit, "close-UI ends the loop");
        assert!(!st.should_reexec);
        assert!(
            life.calls.lock().unwrap().is_empty(),
            "close-UI must not end any sessions: {:?}",
            life.calls.lock().unwrap()
        );
    }

    #[test]
    fn q_in_the_sidebar_closes_the_ui() {
        let life = Arc::new(RecordingLifecycle::default());
        let mut st = test_state_with(life.clone());
        st.client.focus_sidebar();
        st.handle_key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE));
        assert!(st.should_quit);
        assert!(life.calls.lock().unwrap().is_empty(), "`q` is close-UI, not a quit-project");
    }

    #[test]
    fn quit_project_and_quit_shelbi_route_through_the_lifecycle() {
        let life = Arc::new(RecordingLifecycle::default());
        let mut st = test_state_with(life.clone());
        st.quit(QuitAction::QuitProject);
        assert!(st.should_quit);
        assert!(
            life.calls.lock().unwrap().is_empty(),
            "the quit waits for the terminal to be restored"
        );
        st.run_pending_quit();
        st.should_quit = false;
        st.quit(QuitAction::QuitShelbi);
        st.run_pending_quit();
        assert_eq!(
            *life.calls.lock().unwrap(),
            vec!["quit_project:proj".to_string(), "quit_shelbi".to_string()],
        );
    }

    #[test]
    fn palette_quit_project_reaches_the_daemon_command() {
        // Rework: selecting "Quit project" in the command palette must reach the
        // daemon lifecycle command, not just set a status note. Drive the exact
        // path the palette takes when a user runs that entry — `run_entry`
        // resolves the id to its command effect and dispatches it — and confirm
        // it lands on the lifecycle seam (the daemon control socket in
        // production). The id↔kind mapping is owned by `shelbi_app::command`.
        let life = Arc::new(RecordingLifecycle::default());
        let mut st = test_state_with(life.clone());
        st.run_entry(&shelbi_palette::Entry {
            id: "action:quit-project".to_string(),
            label: "Quit project".to_string(),
            kind: shelbi_palette::EntryKind::Action,
            subtitle: None,
            shortcut: None,
            decoration: None,
            hidden_until_query: false,
        });
        assert!(st.should_quit, "a palette quit-project ends the loop");
        st.run_pending_quit();
        assert_eq!(
            *life.calls.lock().unwrap(),
            vec!["quit_project:proj".to_string()],
            "the palette's quit-project must reach the daemon lifecycle command",
        );
    }

    #[test]
    fn close_other_projects_asks_once_then_closes_every_other_open_project() {
        struct TwoOpen;
        impl PaletteInputs for TwoOpen {
            fn other_projects(&self, _: &str) -> Vec<shelbi_app::command::ProjectItem> {
                Vec::new()
            }
            fn open_others(&self, _: &str) -> Vec<shelbi_app::command::ProjectItem> {
                ["beta", "gamma"]
                    .map(|p| shelbi_app::command::ProjectItem {
                        slug: p.into(),
                        label: p.to_uppercase(),
                    })
                    .into()
            }
            fn edit_targets(&self, _: &str) -> Vec<shelbi_app::command::EditItem> {
                Vec::new()
            }
            fn projects_column(&self, _: &str) -> Vec<shelbi_app::overlay::palette::ProjectEntry> {
                Vec::new()
            }
        }
        let life = Arc::new(RecordingLifecycle::default());
        let mut st = test_state_with(life.clone());
        st.palette_inputs = Arc::new(TwoOpen);
        st.dispatch_effect(Effect::CloseOtherProjects { keep: "proj".into() });
        let Some(ActiveOverlay::CloseOthers { closing, dialog }) = &st.overlay else {
            panic!("one confirmation opens");
        };
        assert_eq!(closing, &["beta", "gamma"]);
        assert_eq!(dialog.copy().title, "Close 2 other projects?");
        assert!(dialog.copy().detail.contains("BETA and GAMMA"), "{}", dialog.copy().detail);
        // Esc cancels: nothing closes.
        st.handle_event(Event::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)));
        assert!(st.overlay.is_none());
        assert!(life.calls.lock().unwrap().is_empty());
        // Confirmed: both close, the client keeps running on its project.
        st.dispatch_effect(Effect::CloseOtherProjects { keep: "proj".into() });
        st.handle_event(Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)));
        assert!(st.overlay.is_none());
        let deadline = Instant::now() + crate::TEST_WAIT;
        while !st.poll_close_others_job() {
            assert!(Instant::now() < deadline, "the quits come back");
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(
            *life.calls.lock().unwrap(),
            ["close_project:beta", "close_project:gamma"],
        );
        assert!(!st.should_quit, "this client stays");
        assert_eq!(st.client.project(), Some("proj"));
        assert_eq!(st.status.as_deref(), Some("Closed 2 other projects."));
    }

    #[test]
    fn close_other_projects_with_none_open_only_says_so() {
        let life = Arc::new(RecordingLifecycle::default());
        let mut st = test_state_with(life.clone());
        struct NoneOpen;
        impl PaletteInputs for NoneOpen {
            fn other_projects(&self, _: &str) -> Vec<shelbi_app::command::ProjectItem> {
                Vec::new()
            }
            fn open_others(&self, _: &str) -> Vec<shelbi_app::command::ProjectItem> {
                Vec::new()
            }
            fn edit_targets(&self, _: &str) -> Vec<shelbi_app::command::EditItem> {
                Vec::new()
            }
            fn projects_column(&self, _: &str) -> Vec<shelbi_app::overlay::palette::ProjectEntry> {
                Vec::new()
            }
        }
        st.palette_inputs = Arc::new(NoneOpen);
        st.dispatch_effect(Effect::CloseOtherProjects { keep: "proj".into() });
        assert!(st.overlay.is_none());
        assert_eq!(st.status.as_deref(), Some("No other project is open."));
        assert!(life.calls.lock().unwrap().is_empty());
    }

    /// Fixed palette inputs for the smoke test: one other project and every
    /// edit target, read from nowhere.
    struct FixturePaletteInputs;

    impl PaletteInputs for FixturePaletteInputs {
        fn other_projects(&self, _project: &str) -> Vec<shelbi_app::command::ProjectItem> {
            vec![shelbi_app::command::ProjectItem {
                slug: "beta".into(),
                label: "Beta".into(),
            }]
        }
        fn open_others(&self, _project: &str) -> Vec<shelbi_app::command::ProjectItem> {
            vec![shelbi_app::command::ProjectItem {
                slug: "beta".into(),
                label: "Beta".into(),
            }]
        }
        fn edit_targets(&self, _project: &str) -> Vec<shelbi_app::command::EditItem> {
            use shelbi_app::command::EditItem;
            use shelbi_app::EditTarget;
            vec![
                EditItem {
                    target: EditTarget::Project,
                    title: "Edit Project Settings".into(),
                },
                EditItem {
                    target: EditTarget::Agent("developer".into()),
                    title: "Edit developer Settings".into(),
                },
                EditItem {
                    target: EditTarget::ZenMode,
                    title: "Edit Zen Mode".into(),
                },
                EditItem {
                    target: EditTarget::Workflows,
                    title: "Edit Workflows".into(),
                },
                EditItem {
                    target: EditTarget::ChangelogTemplate,
                    title: "Edit Changelog Template".into(),
                },
            ]
        }
        fn projects_column(&self, current: &str) -> Vec<shelbi_app::overlay::palette::ProjectEntry> {
            shelbi_app::command_model::projects_column_from(
                current,
                vec![("proj".into(), "proj".into()), ("beta".into(), "Beta".into())],
                &Default::default(),
            )
        }
    }

    /// A shell whose palette lists every kind of registry command: the nav
    /// views, a workspace, a review (with its approve / reject), another
    /// project, every edit target, and a second attached client. Effects are
    /// tapped, not performed.
    fn smoke_state() -> ShellState {
        let mut st = test_state();
        st.palette_inputs = Arc::new(FixturePaletteInputs);
        st.other_clients.store(1, Ordering::SeqCst);
        if let Some(model) = st.sidebar_model.as_mut() {
            // The shipped nav (Documentation and Changelog in the sidebar,
            // Activity palette-only).
            model.nav = shelbi_app::view::default_nav_items();
            model.reviews = vec![shelbi_app::view::ReviewRow {
                task_id: "T-9".into(),
                title: "Warm the cache".into(),
                branch: "jlong/T-9".into(),
                location: None,
                workspace: None,
                state: shelbi_app::view::ReviewState::Pending,
                number: None,
                pr: None,
                review_path: None,
                result: None,
            }];
        }
        st.effect_tap = Some(Vec::new());
        // Connecting is offered, through a fake (the build has no connector yet).
        st.remote = Some(Arc::new(
            shelbi_app::launch::FakeRemote::new().with_host("devbox", "jlong", &[("web", "~/web")]),
        ));
        st
    }

    fn type_key(st: &mut ShellState, c: char) {
        let mods = if c.is_uppercase() {
            KeyModifiers::SHIFT
        } else {
            KeyModifiers::NONE
        };
        st.handle_event(Event::Key(KeyEvent::new(KeyCode::Char(c), mods)));
    }

    /// Wait (bounded) for an editor launch's failure to reach the toast.
    fn await_toast_change(st: &mut ShellState) {
        let deadline = Instant::now() + crate::TEST_WAIT;
        while !st.poll_toast(Instant::now()) {
            assert!(Instant::now() < deadline, "the launch never reported back");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn edit_in_an_editor_app_floats_a_launching_toast_that_expires() {
        use shelbi_app::toast::TOAST_LIFETIME;
        let mut st = test_state();
        let mut term = Terminal::new(ratatui::backend::TestBackend::new(120, 30)).unwrap();
        draw_frame(&mut term, &mut st).unwrap();
        let focus_main = st.focus_is_main();

        st.launch_editor_app("Zed".into(), || Ok(()));
        draw_frame(&mut term, &mut st).unwrap();
        let screen = screen_text(&term);
        let row = screen
            .lines()
            .position(|l| l.contains("Launching Zed\u{2026}"))
            .expect("the toast shows at once");
        // It floats in the main area's top-right corner, boxed.
        let line = screen.lines().nth(row).unwrap();
        let main = st.main_rect;
        assert_eq!(row as u16, main.top() + 2, "one row below the top margin and the border");
        assert!(line.trim_end().ends_with('\u{2502}'), "boxed: {line:?}");
        let right = line.trim_end().chars().count() as u16;
        assert_eq!(right, main.right() - 2, "two cells in from the right edge");
        // Painted only: focus and overlays are as they were.
        assert_eq!(st.focus_is_main(), focus_main);
        assert!(st.overlay.is_none());

        // A success says nothing more; the toast goes after its lifetime.
        assert!(!st.poll_toast(Instant::now()));
        assert!(st.poll_toast(Instant::now() + TOAST_LIFETIME));
        draw_frame(&mut term, &mut st).unwrap();
        assert!(!screen_text(&term).contains("Launching"), "the toast dismissed itself");
    }

    #[test]
    fn a_failed_editor_launch_replaces_the_toast_with_its_reason() {
        let mut st = test_state();
        let mut term = Terminal::new(ratatui::backend::TestBackend::new(120, 30)).unwrap();
        // Hold the launch until the launching toast has been seen.
        let (go_tx, go_rx) = std::sync::mpsc::channel::<()>();
        st.launch_editor_app("Zed".into(), move || {
            let _ = go_rx.recv();
            Err("Unable to find application named 'Zed'".into())
        });
        draw_frame(&mut term, &mut st).unwrap();
        assert!(screen_text(&term).contains("Launching Zed\u{2026}"));

        go_tx.send(()).unwrap();
        await_toast_change(&mut st);
        draw_frame(&mut term, &mut st).unwrap();
        let screen = screen_text(&term);
        assert!(!screen.contains("Launching Zed"), "the error replaces it");
        assert!(screen.contains("Couldn't launch Zed: Unable to find application named 'Zed'"), "{screen}");
        let toast = st.toast.current(Instant::now()).expect("the error shows");
        assert_eq!(toast.tone, shelbi_app::toast::ToastTone::Error);
    }

    #[test]
    fn a_long_toast_is_cut_to_the_main_area() {
        let mut st = test_state();
        let mut term = Terminal::new(ratatui::backend::TestBackend::new(70, 20)).unwrap();
        draw_frame(&mut term, &mut st).unwrap();
        st.toast.show(
            shelbi_app::toast::Toast::editor_launch_failed("Zed", &"a very long reason ".repeat(10)),
            Instant::now(),
        );
        draw_frame(&mut term, &mut st).unwrap();
        let screen = screen_text(&term);
        let line = screen.lines().find(|l| l.contains("Couldn't launch Zed")).expect("drawn");
        assert!(line.contains('\u{2026}'), "cut with an ellipsis: {line:?}");
        let main = st.main_rect;
        let start = line.chars().position(|c| c == '\u{2502}').unwrap() as u16;
        assert!(start >= main.left(), "stays inside the main area");
    }

    /// Workers whose snapshot reads `model` (inline: a request reads before it
    /// returns) and whose change subscription is up while `connected` is set,
    /// with no hub socket: the daemon link the shell follows, by hand
    /// (`sidebar-unreachable-not-idle`).
    fn link_workers(connected: Arc<AtomicBool>, model: Arc<Mutex<SidebarModel>>) -> ProjectWorkers {
        let (_ctx, change_rx) = std::sync::mpsc::channel();
        let (_ltx, layout_rx) = std::sync::mpsc::channel();
        ProjectWorkers {
            refresher: shelbi_app::refresh::inline_worker(move |_g| ShellSnapshot {
                sidebar: Some(model.lock().unwrap().clone()),
                board: None,
                activity: None,
                machines: None,
                jobs: None,
                reminders: None,
            }),
            activity_refresher: refresh::spawn(|_g| ActivityData::tagged_for_test("proj")),
            closed_refresher: refresh::spawn(|_g| Err("unread".to_string())),
            changelog_refresher: refresh::spawn(|_g| None),
            change_rx,
            connected,
            layout_rx,
            _changes: None,
            _layout_sub: None,
        }
    }

    fn link_model(alpha: shelbi_app::view::WorkspaceBadge) -> SidebarModel {
        use shelbi_app::view::{WorkspaceBadge, WorkspaceRow};
        let row = |name: &str, badge| WorkspaceRow {
            name: name.into(),
            machine: "hub".into(),
            badge,
            ..Default::default()
        };
        SidebarModel {
            workspaces: vec![row("alpha", alpha), row("bravo", WorkspaceBadge::Idle)],
            board_loading: false,
            board_failed: false,
            ..SidebarModel::skeleton("proj")
        }
    }

    /// The sidebar's line for workspace `name`.
    fn ws_line(term: &Terminal<ratatui::backend::TestBackend>, name: &str) -> String {
        screen_text(term)
            .lines()
            .find(|l| l.contains(&format!(" {name} ")))
            .unwrap_or_else(|| panic!("{name}'s row is drawn"))
            .to_string()
    }

    /// With the daemon unreachable (past the grace), no workspace row claims a
    /// live state: each draws `○ … —`, the footer says why, and opening one
    /// says it can't. A blip under the grace changes nothing.
    #[test]
    fn an_unreachable_daemon_draws_unknown_rows_and_refuses_opens() {
        use shelbi_app::daemon_link::{unreachable_open_note, UNREACHABLE_GRACE, UNREACHABLE_NOTE};
        use shelbi_app::view::WorkspaceBadge;
        let mut st = test_state();
        let connected = Arc::new(AtomicBool::new(true));
        let model = Arc::new(Mutex::new(link_model(WorkspaceBadge::Idle)));
        st.workers = Some(link_workers(connected.clone(), model.clone()));
        let mut term = Terminal::new(ratatui::backend::TestBackend::new(90, 24)).unwrap();
        let t0 = Instant::now();
        assert!(!st.observe_link(t0));
        st.request_refresh();
        assert!(st.apply_latest_snapshot());
        draw_frame(&mut term, &mut st).unwrap();
        assert!(ws_line(&term, "alpha").contains("idle"), "{}", ws_line(&term, "alpha"));

        // A blip: the rows keep their state.
        connected.store(false, Ordering::Release);
        assert!(!st.observe_link(t0 + Duration::from_millis(10)));
        assert!(!st.observe_link(t0 + Duration::from_millis(900)));
        draw_frame(&mut term, &mut st).unwrap();
        assert!(ws_line(&term, "alpha").contains("idle"));
        assert!(!screen_text(&term).contains(UNREACHABLE_NOTE));

        // Down past the grace: unknown.
        assert!(!st.observe_link(t0 + Duration::from_millis(10) + UNREACHABLE_GRACE));
        assert!(st.dirty);
        st.request_refresh();
        st.apply_latest_snapshot();
        draw_frame(&mut term, &mut st).unwrap();
        for name in ["alpha", "bravo"] {
            let line = ws_line(&term, name);
            assert!(line.contains("○ ") && line.contains('—') && !line.contains("idle"), "{line:?}");
        }
        // On two lines in the sidebar's width.
        let screen = screen_text(&term);
        let (first, rest) = UNREACHABLE_NOTE.split_once(" · ").unwrap();
        assert!(
            screen.contains(&format!("{first} ·")) && screen.contains(rest),
            "the footer says why: {screen}"
        );

        // Opening one says it can't, and opens nothing.
        st.show(RowTarget::Native(View::Issues));
        st.show(RowTarget::Session(SessionRef::Workspace("alpha".into())));
        assert_eq!(
            st.toast.current(Instant::now()).map(|t| t.text.as_str()),
            Some(unreachable_open_note("alpha").as_str())
        );
        assert!(matches!(st.main_view, MainView::Native(View::Issues)), "nothing opened");
    }

    /// Back from an outage the rows stay unknown until a read made since
    /// lands, then show its live state: never the outage's stale one.
    #[test]
    fn a_reconnect_restores_live_rows_from_a_fresh_read() {
        use shelbi_app::daemon_link::UNREACHABLE_GRACE;
        use shelbi_app::view::WorkspaceBadge;
        let mut st = test_state();
        let connected = Arc::new(AtomicBool::new(true));
        let model = Arc::new(Mutex::new(link_model(WorkspaceBadge::Idle)));
        st.workers = Some(link_workers(connected.clone(), model.clone()));
        let mut term = Terminal::new(ratatui::backend::TestBackend::new(90, 24)).unwrap();
        let t0 = Instant::now();
        st.observe_link(t0);
        connected.store(false, Ordering::Release);
        st.observe_link(t0);
        st.observe_link(t0 + UNREACHABLE_GRACE);
        st.request_refresh();
        st.apply_latest_snapshot();
        assert!(st.link.statuses_unknown());

        // The daemon is back, and alpha is working now.
        *model.lock().unwrap() = link_model(WorkspaceBadge::Working);
        connected.store(true, Ordering::Release);
        assert!(st.observe_link(t0 + 2 * UNREACHABLE_GRACE), "asks for a read");
        draw_frame(&mut term, &mut st).unwrap();
        assert!(ws_line(&term, "alpha").contains('—'), "unknown until the read lands");
        st.request_refresh();
        assert!(st.apply_latest_snapshot());
        assert!(!st.link.statuses_unknown());
        draw_frame(&mut term, &mut st).unwrap();
        let alpha = ws_line(&term, "alpha");
        assert!(alpha.contains(WorkspaceBadge::Working.glyph()) && !alpha.contains('—'), "{alpha:?}");
    }

    fn screen_text(term: &Terminal<ratatui::backend::TestBackend>) -> String {
        let buf = term.backend().buffer();
        let mut out = String::new();
        for y in 0..buf.area.height {
            for x in 0..buf.area.width {
                out.push_str(buf[(x, y)].symbol());
            }
            out.push('\n');
        }
        out
    }

    /// The TUI's palette smoke test: every command the registry offers is
    /// run through the real UI path (Ctrl+Space opens the palette, the title is
    /// typed, the arrows land on the entry, Enter runs it), the frame is drawn
    /// on ratatui's `TestBackend` with the entry on screen, and the command's
    /// effect is what reaches the executor. Tailscale is there but turned off,
    /// and none of it may run `tailscale`.
    #[test]
    fn every_registry_command_runs_from_the_palette() {
        let tailscale = CountedTailscale::off();
        let mut st = smoke_state();
        // `alpha`'s Developer shown, so its Switch Provider is listed.
        if let Some(row) = st.sidebar_model.as_mut().and_then(|m| m.workspaces.iter_mut().find(|w| w.name == "alpha")) {
            row.agent = Some("developer".into());
            row.current_task = Some("t-1".into());
        }
        st.main_view = MainView::Workspace("alpha".into());
        // A split area of two panes, a shell pane focused, so every pane row
        // is listed (its session never starts: the pane says "Starting").
        {
            use shelbi_app::panes::{LaunchKind, Metrics, PaneLaunch, Rect, SplitDir};
            // On the shown page: every page has a layout of its own.
            st.sync_page();
            let layout = st.panes.layout_mut();
            let id = layout
                .split(SplitDir::Right, PathBuf::from("/src/proj"), Rect::new(0u16, 0, 160, 48), &Metrics::cells())
                .unwrap();
            layout.load(&id, PaneLaunch { kind: LaunchKind::Shell, dir: PathBuf::from("/src/proj") }).unwrap();
        }
        let mut model = shelbi_app::command_model::command_model_from(
            "proj",
            st.sidebar_model.as_ref().unwrap(),
            true,
            FixturePaletteInputs.other_projects("proj"),
            FixturePaletteInputs.edit_targets("proj"),
        );
        model.open_others = FixturePaletteInputs.open_others("proj");
        // A worker session shown: its own Switch Provider is listed.
        model.switch_session = Some(shelbi_app::command::SessionSwitchItem {
            workspace: "alpha".into(),
            agent: "developer".into(),
        });
        model.panes = Some(st.panes.layout().pane_model());
        let model = with_launch(model, true);
        let commands = CommandRegistry::new().commands(&model);
        let mut term = Terminal::new(ratatui::backend::TestBackend::new(160, 48)).unwrap();
        let mut ran = Vec::new();
        for command in &commands {
            st.overlay = None;
            st.client.focus_main();
            st.handle_event(Event::Key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::CONTROL)));
            assert!(
                matches!(st.overlay, Some(ActiveOverlay::Palette(_))),
                "Ctrl+Space opens the palette for {}",
                command.id()
            );
            for c in command.title().chars() {
                type_key(&mut st, c);
            }
            // Walk the selection down to the entry (a fuzzy query can rank a
            // sibling first, as it would for a user).
            for _ in 0..commands.len() {
                let Some(ActiveOverlay::Palette(p)) = &st.overlay else {
                    panic!("the palette stays open while typing");
                };
                let results = p.results();
                let at = results
                    .iter()
                    .position(|(e, _)| e.id == command.id())
                    .unwrap_or_else(|| panic!("typing {:?} finds {}", command.title(), command.id()));
                if p.selected() == at {
                    break;
                }
                assert!(p.selected() < at, "{} is below the selection", command.id());
                st.handle_event(Event::Key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE)));
            }
            draw_frame(&mut term, &mut st).unwrap();
            let screen = screen_text(&term);
            let shown: String = command.title().chars().take(16).collect();
            assert!(screen.contains(&shown), "{} is on screen:\n{screen}", command.id());

            st.handle_event(Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)));
            assert!(st.overlay.is_none(), "Enter closes the palette for {}", command.id());
            let tap = st.effect_tap.as_ref().unwrap();
            assert_eq!(
                tap.last(),
                Some(&command.effect("proj")),
                "{} reached the executor",
                command.id()
            );
            ran.push(command.id().to_string());
        }
        // Every registry command, the ones hidden until typed included.
        assert_eq!(ran.len(), commands.len());
        for id in [
            "view:orch",
            "view:tasks",
            "view:changelog",
            "view:activity",
            "view:machines",
            "action:toggle-zen",
            "workspace:alpha",
            "review:T-9",
            "action:approve-review:T-9",
            "action:reject-review:T-9",
            "action:switch-orchestrator",
            "action:switch-session:alpha",
            "action:error-log",
            "action:settings",
            "action:send-feedback",
            "action:about",
            "action:acknowledgements",
            "action:switch-project",
            "action:switch-project:beta",
            "action:add-project",
            "action:connect-remote",
            "action:launch-screen",
            "pane:split-right",
            "pane:split-down",
            "pane:close",
            "pane:zoom",
            "pane:equalize",
            "pane:focus-left",
            "pane:focus-right",
            "pane:focus-up",
            "pane:focus-down",
            "pane:focus-next",
            "pane:focus-previous",
            "pane:resize-left",
            "pane:resize-right",
            "pane:resize-up",
            "pane:resize-down",
            "pane:swap-left",
            "pane:swap-right",
            "pane:swap-up",
            "pane:swap-down",
            "edit:project",
            "edit:agent:developer",
            "edit:zenmode",
            "edit:workflows",
            "edit:changelog-template",
            "action:detach",
            "action:detach-others",
            "action:quit-project",
            "action:close-other-projects",
            "action:quit-shelbi",
        ] {
            assert!(ran.iter().any(|r| r == id), "{id} was walked");
        }
        st.effect_tap = None;
        tailscale.check(&mut st);
    }

    /// A smoke state whose `alpha` works on `t-1` as the Developer, shown in
    /// the main area.
    fn worker_shown() -> ShellState {
        let mut st = smoke_state();
        st.effect_tap = None;
        if let Some(model) = st.sidebar_model.as_mut() {
            model.workspaces = vec![shelbi_app::view::WorkspaceRow {
                name: "alpha".into(),
                machine: "hub".into(),
                agent: Some("developer".into()),
                current_task: Some("t-1".into()),
                ..Default::default()
            }];
        }
        st.main_view = MainView::Workspace("alpha".into());
        st
    }

    fn switch_dialog_target(st: &ShellState) -> Option<shelbi_app::orchestrator_switch::Target> {
        match &st.overlay {
            Some(ActiveOverlay::OrchestratorSwitch(d)) => Some(d.state().target().clone()),
            _ => None,
        }
    }

    fn alpha_t1() -> shelbi_app::orchestrator_switch::Target {
        shelbi_app::orchestrator_switch::Target::Workspace {
            workspace: "alpha".into(),
            agent: "developer".into(),
            task: "t-1".into(),
        }
    }

    fn switch_entries(st: &ShellState) -> Vec<(String, String)> {
        st.palette_entries_from_model()
            .into_iter()
            .filter(|e| e.id.starts_with("action:switch-session") || e.id == "action:switch-orchestrator")
            .map(|e| (e.id, e.label))
            .collect()
    }

    #[test]
    fn the_palette_names_the_shown_sessions_switch_and_opens_its_dialog() {
        let mut st = worker_shown();
        assert_eq!(
            switch_entries(&st),
            [
                ("action:switch-orchestrator".to_string(), "Switch Orchestrator Provider".to_string()),
                ("action:switch-session:alpha".to_string(), "Switch Provider · alpha (Developer)".to_string()),
            ]
        );
        st.run_command(CommandKind::SwitchSession { workspace: "alpha".into() });
        assert_eq!(switch_dialog_target(&st), Some(alpha_t1()), "the shown session's dialog, as its chip opens it");
        assert!(matches!(st.main_view, MainView::Workspace(ref w) if w == "alpha"), "the session stays shown");

        // A review's Review agent.
        st.overlay = None;
        if let Some(model) = st.sidebar_model.as_mut() {
            model.reviews[0].workspace = Some("review-1".into());
        }
        st.main_view = MainView::Review("T-9".into());
        assert_eq!(
            switch_entries(&st)[1],
            ("action:switch-session:review-1".to_string(), "Switch Provider · review-1 (Review)".to_string())
        );

        // The main area moved on: it says so rather than switch another.
        st.main_view = MainView::Workspace("alpha".into());
        st.run_command(CommandKind::SwitchSession { workspace: "review-1".into() });
        assert!(st.overlay.is_none());
        assert_eq!(st.status.as_deref(), Some("review-1's session isn't shown"));

        // Over the Orchestrator view only the orchestrator's switch is listed.
        st.show(RowTarget::Session(SessionRef::Orchestrator));
        assert_eq!(
            switch_entries(&st),
            [("action:switch-orchestrator".to_string(), "Switch Orchestrator Provider".to_string())]
        );
    }

    #[test]
    fn the_switch_provider_key_opens_the_shown_sessions_dialog() {
        let alt_s = || Event::Key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::ALT));
        let mut st = worker_shown();
        st.client.focus_main();
        st.handle_event(alt_s());
        assert_eq!(switch_dialog_target(&st), Some(alpha_t1()), "a worker's, from its focused session");

        // The orchestrator's, over its view.
        st.overlay = None;
        st.show(RowTarget::Session(SessionRef::Orchestrator));
        st.client.focus_sidebar();
        st.handle_event(alt_s());
        assert_eq!(switch_dialog_target(&st), Some(shelbi_app::orchestrator_switch::Target::Orchestrator));

        // No session shows on the board: nothing opens.
        st.overlay = None;
        st.show(RowTarget::Native(View::Issues));
        st.handle_event(alt_s());
        assert!(st.overlay.is_none());

        // It is listed with the other global keys.
        let global = shelbi_state::keymap::CONTEXTS.iter().find(|c| c.mode == "global").unwrap();
        assert!(global.actions.contains(&shelbi_state::keymap::Action::Global(GlobalAction::SwitchProvider)));
        assert_eq!(
            st.keymaps.global.first_chord_for(GlobalAction::SwitchProvider).map(|c| c.to_string()),
            Some("alt-s".to_string())
        );
    }

    #[test]
    fn a_bare_switch_project_opens_the_projects_column() {
        let mut st = smoke_state();
        st.effect_tap = None;
        st.dispatch_effect(Effect::SwitchProject {
            project: String::new(),
        });
        let Some(ActiveOverlay::Palette(p)) = &st.overlay else {
            panic!("the palette opens as the switcher");
        };
        assert!(p.projects_focused(), "on the Projects column");
        assert_eq!(st.client.project(), Some("proj"), "nothing switched yet");
    }

    #[test]
    fn connect_to_remote_session_opens_the_dialog_over_the_shell() {
        let mut st = smoke_state();
        st.effect_tap = None;
        st.dispatch_effect(Effect::ConnectRemote);
        assert!(matches!(st.overlay, Some(ActiveOverlay::ConnectRemote(_))));
        // Typing goes to the host field, not the session underneath.
        type_key(&mut st, 'd');
        st.handle_event(Event::Paste("evbox".into()));
        let Some(ActiveOverlay::ConnectRemote(dialog)) = &st.overlay else {
            panic!("the dialog stays open while typing");
        };
        assert_eq!(dialog.flow().host(), "devbox");
        let mut term = Terminal::new(ratatui::backend::TestBackend::new(100, 30)).unwrap();
        draw_frame(&mut term, &mut st).unwrap();
        assert!(screen_text(&term).contains("Connect to Remote Session"));
        st.handle_event(Event::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)));
        assert!(st.overlay.is_none(), "Esc cancels");
    }

    #[test]
    fn open_in_terminal_view_is_never_listed_and_says_this_is_it() {
        // A native remote window's command: the TUI's model has no remote
        // host, so its palette never lists it.
        let mut st = smoke_state();
        assert!(!st
            .palette_entries_from_model()
            .iter()
            .any(|e| e.id == "action:open-terminal-view"));
        // Arriving anyway, it lands on the terminal view this already is.
        st.effect_tap = None;
        st.client.focus_sidebar();
        st.dispatch_effect(Effect::OpenTerminalView { project: "proj".into() });
        assert_eq!(st.client.focus(), shelbi_app::Focus::Main);
        assert_eq!(st.status.as_deref(), Some("You're in Shelbi's terminal view."));
        assert!(st.opened_remotes.is_empty(), "nothing opens over ssh");
    }

    #[test]
    fn connect_to_remote_session_is_offered_only_with_a_connector() {
        let mut st = smoke_state();
        let listed = |st: &ShellState| st.palette_entries_from_model().iter().any(|e| e.id == "action:connect-remote");
        assert!(listed(&st));
        st.remote = None;
        assert!(!listed(&st), "no connector in this build: not in the palette");
        assert!(st.palette_entries_from_model().iter().any(|e| e.id == "action:launch-screen"));
        st.effect_tap = None;
        st.dispatch_effect(Effect::ConnectRemote);
        assert!(st.overlay.is_none());
    }

    #[test]
    fn a_session_connected_from_the_palette_opens() {
        let mut st = smoke_state();
        st.effect_tap = None;
        let home = tempfile::Builder::new().prefix("sl").tempdir_in(crate::test_support::short_tmp()).unwrap();
        st.dispatch_effect(Effect::ConnectRemote);
        if let Some(ActiveOverlay::ConnectRemote(_)) = &st.overlay {
            // Remember into the temp dir, not the real home.
            let remote = st.remote.clone().unwrap();
            let recents = shelbi_app::launch::RecentRemotes::at(home.path().join("recent.json"));
            st.overlay = Some(ActiveOverlay::connect_remote(remote, recents, false));
        }
        for c in "devbox".chars() {
            type_key(&mut st, c);
        }
        let enter = || Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        st.handle_event(enter());
        let deadline = Instant::now() + crate::TEST_WAIT;
        let choosing = |st: &ShellState| {
            matches!(&st.overlay, Some(ActiveOverlay::ConnectRemote(d)) if d.flow().stage() == shelbi_app::launch::connect::Stage::Choose)
        };
        while !choosing(&st) && Instant::now() < deadline {
            st.poll_launch();
            std::thread::sleep(Duration::from_millis(5));
        }
        st.handle_event(enter());
        while st.overlay.is_some() && Instant::now() < deadline {
            st.poll_launch();
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(st.overlay.is_none(), "the dialog closes");
        assert_eq!(st.opened_remotes.iter().map(|s| s.project.as_str()).collect::<Vec<_>>(), ["web"]);
    }

    #[test]
    fn the_launch_screen_opens_over_the_shell_and_switches_to_a_project() {
        let _lock = crate::test_support::ENV_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let home = tempfile::Builder::new().prefix("sl").tempdir_in(crate::test_support::short_tmp()).unwrap();
        let saved = std::env::var_os("SHELBI_HOME");
        std::env::set_var("SHELBI_HOME", home.path());
        let repo = home.path().join("beta");
        let projects = shelbi_state::projects_dir().unwrap();
        std::fs::create_dir_all(&projects).unwrap();
        std::fs::create_dir_all(&repo).unwrap();
        std::fs::write(
            projects.join("beta.yaml"),
            format!(
                "name: beta\nrepo: {r}\nmachines:\n  - {{ name: hub, kind: local, work_dir: {r} }}\n\
                 orchestrator: {{ runner: claude }}\nagent_runners:\n  claude: {{ command: claude, flags: [] }}\n\
                 workspaces: []\n",
                r = repo.display()
            ),
        )
        .unwrap();

        let mut st = smoke_state();
        st.effect_tap = None;
        let daemon = Arc::new(shelbi_app::launch::FakeDaemon::new());
        st.launch_daemon = daemon.clone();
        st.dispatch_effect(Effect::ShowLaunchScreen);
        assert!(matches!(st.overlay, Some(ActiveOverlay::Launch(_))));
        let mut term = Terminal::new(ratatui::backend::TestBackend::new(100, 30)).unwrap();
        draw_frame(&mut term, &mut st).unwrap();
        let screen = screen_text(&term);
        assert!(screen.contains("Welcome to Shelbi") && screen.contains("beta"), "{screen}");

        // Return on the project: it opens, and the shell switches to it.
        st.handle_event(Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)));
        let deadline = Instant::now() + crate::TEST_WAIT;
        while st.overlay.is_some() && Instant::now() < deadline {
            st.poll_launch();
            std::thread::sleep(Duration::from_millis(5));
        }
        let switched = st.client.project().map(str::to_string);
        match saved {
            Some(v) => std::env::set_var("SHELBI_HOME", v),
            None => std::env::remove_var("SHELBI_HOME"),
        }
        assert!(st.overlay.is_none(), "the launch screen closes");
        assert_eq!(switched.as_deref(), Some("beta"));
        assert_eq!(daemon.starts(), 1);
    }

    #[test]
    fn an_edit_target_queues_the_editor_for_the_run_loop() {
        let mut st = smoke_state();
        st.effect_tap = None;
        st.dispatch_effect(Effect::OpenEditor {
            target: shelbi_app::EditTarget::ZenMode,
        });
        let path = st.pending_editor.clone().expect("the editor is queued");
        assert!(path.ends_with("zenmode.md"), "{}", path.display());
    }

    #[test]
    fn shell_chrome_renders_readable_in_light() {
        use shelbi_app::theme::Appearance;
        crate::theme::with_appearance(Appearance::Light, || {
            let area = Rect::new(0, 0, 60, 6);
            let mut buf = ratatui::buffer::Buffer::empty(area);
            render_session_lost_banner(&mut buf, Rect::new(0, 0, 60, 1), "login session lost");
            render_notice(&mut buf, Rect::new(0, 1, 60, 1), "keyboard protocol notice");
            render_status(&mut buf, Rect::new(0, 2, 60, 2), "starting orchestrator…");
            render_divider(&mut buf, Rect::new(0, 4, 20, 1), false);
            render_divider(&mut buf, Rect::new(0, 5, 20, 1), true);
            crate::theme::assert_light_readable("shell-chrome", &buf);
        });
    }

    // --- Settings (tui-settings-shell), through the real event path ---------

    fn press(st: &mut ShellState, code: KeyCode) {
        st.handle_event(Event::Key(KeyEvent::new(code, KeyModifiers::NONE)));
    }

    /// Drain Settings' background loads until its General page has loaded.
    fn settle_settings(st: &mut ShellState) {
        assert!(
            wait_until(crate::TEST_WAIT, || {
                st.poll_settings();
                st.settings.general().done().is_some()
            }),
            "the General summary loads"
        );
    }

    /// Where `needle` first shows on the screen, as (col, row).
    fn find_on_screen(term: &Terminal<ratatui::backend::TestBackend>, needle: &str) -> Option<(u16, u16)> {
        let buf = term.backend().buffer();
        for y in 0..buf.area.height {
            let mut row = String::new();
            let mut cols = Vec::new();
            for x in 0..buf.area.width {
                let sym = buf[(x, y)].symbol();
                for _ in sym.chars() {
                    cols.push(x);
                }
                row.push_str(sym);
            }
            if let Some(at) = row.find(needle) {
                let char_at = row[..at].chars().count();
                return cols.get(char_at).map(|x| (*x, y));
            }
        }
        None
    }

    /// The test state with a sidebar model and the switcher's palette inputs
    /// faked, on the orchestrator session (focus on main).
    fn settings_state() -> ShellState {
        let mut st = test_state();
        // The built-in width, whatever a concurrent test saved under a
        // shared SHELBI_HOME (the layouts below depend on it).
        st.client.set_sidebar_width(shelbi_app::nav::DEFAULT_SIDEBAR_WIDTH);
        st.palette_inputs = Arc::new(FixturePaletteInputs);
        st.show(RowTarget::Session(SessionRef::Orchestrator));
        st
    }

    #[test]
    fn about_opens_from_the_palette_and_its_links_reach_the_opener() {
        use shelbi_app::about;
        let mut st = settings_state();
        st.handle_event(Event::Key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::CONTROL)));
        for c in "About".chars() {
            type_key(&mut st, c);
        }
        let Some(ActiveOverlay::Palette(p)) = &st.overlay else {
            panic!("the palette is open");
        };
        assert_eq!(p.results()[p.selected()].0.id, "action:about");
        press(&mut st, KeyCode::Enter);
        assert!(matches!(st.overlay, Some(ActiveOverlay::About(_))), "the palette's About opens it");

        let mut term = Terminal::new(ratatui::backend::TestBackend::new(100, 30)).unwrap();
        draw_frame(&mut term, &mut st).unwrap();
        let screen = screen_text(&term);
        assert!(screen.contains(&about::version_line(crate::overlay::about::VERSION)), "{screen}");
        // A click opens its page and leaves About up.
        let (x, y) = find_on_screen(&term, "GitHub").expect("the GitHub link shows");
        st.handle_event(Event::Mouse(left_click(x, y)));
        assert_eq!(st.opened_urls, [about::GITHUB_URL]);
        assert!(matches!(st.overlay, Some(ActiveOverlay::About(_))));
        // The keyboard: the clicked link holds focus; Tab past
        // Acknowledgements, then Enter.
        press(&mut st, KeyCode::Tab);
        press(&mut st, KeyCode::Tab);
        press(&mut st, KeyCode::Enter);
        assert_eq!(st.opened_urls, [about::GITHUB_URL, about::LICENSE_URL]);
        press(&mut st, KeyCode::Esc);
        assert!(st.overlay.is_none(), "Esc closes it");

        // Over Settings (General's About Shelbi row), Settings stays beneath.
        st.dispatch_effect(Effect::OpenSettings);
        st.dispatch_effect(Effect::OpenAbout);
        assert!(st.settings_open());
        assert!(matches!(st.overlay, Some(ActiveOverlay::About(_))));
        draw_frame(&mut term, &mut st).unwrap();
        let (x, y) = find_on_screen(&term, "Close").expect("the Close button shows");
        st.handle_event(Event::Mouse(left_click(x, y)));
        assert!(st.overlay.is_none(), "Close closes it");
        assert!(st.settings_open(), "back on Settings");
    }

    #[test]
    fn acknowledgements_open_from_the_palette_over_the_view_and_done_returns() {
        let mut st = settings_state();
        st.client.focus_sidebar();
        st.handle_event(Event::Key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::CONTROL)));
        for c in "Acknowledgements".chars() {
            type_key(&mut st, c);
        }
        let Some(ActiveOverlay::Palette(p)) = &st.overlay else {
            panic!("the palette is open");
        };
        assert_eq!(p.results()[p.selected()].0.id, "action:acknowledgements");
        press(&mut st, KeyCode::Enter);
        assert!(st.overlay.is_none());
        assert!(st.acknowledgements_open(), "the palette's Acknowledgements opens it");
        let focus = st.client.focus();

        let mut term = Terminal::new(ratatui::backend::TestBackend::new(100, 30)).unwrap();
        draw_frame(&mut term, &mut st).unwrap();
        let screen = screen_text(&term);
        assert!(screen.contains("Acknowledgements") && screen.contains("Alacritty Terminal"), "{screen}");
        assert!(screen.contains("Search acknowledgements"));
        // Full screen: the sidebar's column is its list, not the nav.
        assert!(!screen.contains("Orchestrator"), "the nav sidebar is covered:\n{screen}");

        // It takes every key: typing searches, nothing reaches the view.
        type_key(&mut st, '/');
        for c in "rata".chars() {
            type_key(&mut st, c);
        }
        draw_frame(&mut term, &mut st).unwrap();
        let screen = screen_text(&term);
        assert!(screen.contains(" rata ") && screen.contains("The Ratatui Developers"), "{screen}");
        // A paste types into the search too.
        st.handle_event(Event::Paste("tui".into()));
        draw_frame(&mut term, &mut st).unwrap();
        assert!(screen_text(&term).contains(" ratatui "));
        // View source opens the entry's page.
        let (x, y) = find_on_screen(&term, "View source").expect("View source shows");
        st.handle_event(Event::Mouse(left_click(x, y)));
        assert_eq!(st.opened_urls, ["https://github.com/ratatui/ratatui"]);
        assert!(st.acknowledgements_open(), "and stays");
        // Done returns to the view, as it was.
        let (x, y) = find_on_screen(&term, "Done").expect("Done shows");
        st.handle_event(Event::Mouse(left_click(x, y)));
        assert!(!st.acknowledgements_open());
        assert!(st.overlay.is_none(), "no About: the palette opened it");
        assert_eq!(st.client.focus(), focus);
        draw_frame(&mut term, &mut st).unwrap();
        assert!(!screen_text(&term).contains("Search acknowledgements"));
    }

    #[test]
    fn abouts_acknowledgements_link_opens_it_and_esc_brings_about_back() {
        let mut st = settings_state();
        st.dispatch_effect(Effect::OpenSettings);
        st.dispatch_effect(Effect::OpenAbout);
        let mut term = Terminal::new(ratatui::backend::TestBackend::new(100, 30)).unwrap();
        draw_frame(&mut term, &mut st).unwrap();
        let (x, y) = find_on_screen(&term, "Acknowledgements").expect("About shows the link");
        st.handle_event(Event::Mouse(left_click(x + 1, y)));
        assert!(st.overlay.is_none(), "About gives way");
        assert!(st.acknowledgements_open());
        assert!(st.settings_open(), "Settings stays under it");
        draw_frame(&mut term, &mut st).unwrap();
        let screen = screen_text(&term);
        assert!(screen.contains("Search acknowledgements"), "over Settings:\n{screen}");
        // Keys go to it, not to Settings: ↓ moves its list.
        press(&mut st, KeyCode::Down);
        draw_frame(&mut term, &mut st).unwrap();
        assert!(screen_text(&term).contains("Timon Post"), "Crossterm selected");
        // Esc: About again, on its Acknowledgements link, over Settings.
        press(&mut st, KeyCode::Esc);
        assert!(!st.acknowledgements_open());
        let Some(ActiveOverlay::About(about)) = &st.overlay else {
            panic!("About comes back");
        };
        assert_eq!(
            about.focus(),
            crate::overlay::about::Target::Link(shelbi_app::about::AboutLink::Acknowledgements)
        );
        assert!(st.settings_open());
        // Enter on the focused link opens it again.
        press(&mut st, KeyCode::Enter);
        assert!(st.acknowledgements_open());
    }

    #[test]
    fn settings_opens_from_the_palette_the_sidebar_key_and_the_gear() {
        // The palette: Ctrl+Space, type, Enter.
        let mut st = settings_state();
        st.handle_event(Event::Key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::CONTROL)));
        for c in "Settings".chars() {
            type_key(&mut st, c);
        }
        let Some(ActiveOverlay::Palette(p)) = &st.overlay else {
            panic!("the palette is open");
        };
        assert_eq!(p.results()[p.selected()].0.id, "action:settings");
        press(&mut st, KeyCode::Enter);
        assert!(st.overlay.is_none());
        assert!(st.settings_open(), "the palette's Settings opens it");

        // The sidebar's `,`.
        let mut st = settings_state();
        st.client.focus_sidebar();
        type_key(&mut st, ',');
        assert!(st.settings_open(), "`,` in the sidebar opens Settings");

        // The gear beside the project title.
        let mut st = settings_state();
        let mut term = Terminal::new(ratatui::backend::TestBackend::new(100, 30)).unwrap();
        draw_frame(&mut term, &mut st).unwrap();
        let (x, y) = find_on_screen(&term, "⚙").expect("the gear shows in the sidebar");
        assert!(contains(st.sidebar_rect, x, y), "it is in the sidebar column");
        assert!(y + 5 > st.sidebar_rect.bottom(), "in the footer, not the title row");
        st.handle_event(Event::Mouse(left_click(x, y)));
        assert!(st.settings_open(), "clicking the gear opens Settings");
    }

    /// The footer's toolbar sits bottom-left in the desktop's order: Settings,
    /// Send Feedback, then the unread-errors badge. Feedback and the badge run
    /// their registry commands (the palette's Send Feedback, the error log).
    #[test]
    fn footer_buttons_run_send_feedback_and_the_error_log() {
        let mut st = settings_state();
        st.sidebar_model.as_mut().unwrap().unread_errors = 2;
        let mut term = Terminal::new(ratatui::backend::TestBackend::new(100, 30)).unwrap();
        draw_frame(&mut term, &mut st).unwrap();
        let (gx, gy) = find_on_screen(&term, "⚙").expect("Settings shows");
        let (fx, fy) = find_on_screen(&term, "📣").expect("Send Feedback shows");
        assert_eq!(gy, fy, "one toolbar row");
        assert!(gx < fx, "Settings, then Send Feedback");
        let (ex, ey) = (fx + 6, fy);
        assert_eq!(term.backend().buffer()[(ex, ey)].symbol(), "!", "then the badge");

        st.effect_tap = Some(Vec::new());
        st.handle_event(Event::Mouse(left_click(fx, fy)));
        assert_eq!(st.effect_tap.as_ref().unwrap().last(), Some(&Effect::SendFeedback));
        // The square's rows above and below the glyph are on target too.
        st.handle_event(Event::Mouse(left_click(ex, ey + 1)));
        assert_eq!(
            st.effect_tap.as_ref().unwrap().last(),
            Some(&Effect::OpenErrorLog { project: "proj".into() })
        );
        assert!(!st.settings_open(), "neither opens Settings");

        // Send Feedback opens Contact Us.
        st.effect_tap = None;
        st.dispatch_effect(Effect::SendFeedback);
        assert!(matches!(st.overlay, Some(ActiveOverlay::Feedback(_))));
    }

    /// The header's Search button lights and names its chord under the
    /// pointer, repaints only when that changes, and goes dark off the
    /// button, on focus loss, and under an overlay.
    #[test]
    fn search_button_hover_follows_the_pointer() {
        let mut st = settings_state();
        let mut term = Terminal::new(ratatui::backend::TestBackend::new(100, 30)).unwrap();
        draw_frame(&mut term, &mut st).unwrap();
        let (sx, sy) = find_on_screen(&term, "🔍").expect("the Search button shows");
        assert!(!st.search_hover(), "no hover before any motion");
        assert!(!screen_text(&term).contains("Search ("), "no tooltip at rest");

        st.dirty = false;
        st.handle_event(Event::Mouse(moved(sx, sy)));
        assert!(st.search_hover());
        assert!(st.dirty, "a hover change repaints");
        assert_eq!(st.footer_hover(), None, "the footer stays dark");
        draw_frame(&mut term, &mut st).unwrap();
        assert_eq!(term.backend().buffer()[(sx, sy)].bg, palette().button_hover, "lit");
        assert!(screen_text(&term).contains("Search ("), "the tooltip names the chord");

        st.dirty = false;
        st.handle_event(Event::Mouse(moved(sx, sy - 1)));
        assert!(!st.dirty, "still on the button (its top cap): no repaint");

        st.handle_event(Event::Mouse(moved(3, sy)));
        assert!(!st.search_hover(), "the title is not the button");
        assert!(st.dirty);

        st.handle_event(Event::Mouse(moved(sx, sy)));
        st.handle_event(Event::FocusLost);
        assert!(!st.search_hover(), "the pointer may be anywhere once focus goes");

        st.handle_event(Event::Mouse(moved(sx, sy)));
        st.handle_event(Event::Key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::CONTROL)));
        assert!(st.overlay.is_some());
        assert!(!st.search_hover(), "under the palette");
    }

    /// The footer's hover follows the pointer, repaints only when it changes,
    /// and never outlives what is under the pointer: off the button, focus
    /// lost, an overlay or Settings over the sidebar all clear it.
    #[test]
    fn footer_hover_follows_the_pointer_and_never_goes_stale() {
        let mut st = settings_state();
        let mut term = Terminal::new(ratatui::backend::TestBackend::new(100, 30)).unwrap();
        draw_frame(&mut term, &mut st).unwrap();
        let (gx, gy) = find_on_screen(&term, "⚙").expect("Settings shows");
        let (fx, fy) = find_on_screen(&term, "📣").expect("Send Feedback shows");
        assert_eq!(st.footer_hover(), None, "no hover before any motion");
        let at_rest = screen_text(&term);

        st.dirty = false;
        st.handle_event(Event::Mouse(moved(gx, gy)));
        assert_eq!(st.footer_hover(), Some(FooterButton::Settings));
        assert!(st.dirty, "a hover change repaints");
        draw_frame(&mut term, &mut st).unwrap();
        assert_eq!(term.backend().buffer()[(gx, gy)].bg, palette().button_hover, "lit");
        assert_eq!(screen_text(&term), at_rest, "lit, but no name and no versions");

        st.dirty = false;
        st.handle_event(Event::Mouse(moved(gx, gy - 1)));
        assert!(!st.dirty, "still on the same button: no repaint");

        st.handle_event(Event::Mouse(moved(fx, fy)));
        assert_eq!(st.footer_hover(), Some(FooterButton::Feedback));
        draw_frame(&mut term, &mut st).unwrap();
        assert_eq!(term.backend().buffer()[(gx, gy)].bg, palette().selection, "Settings went back");
        assert_eq!(term.backend().buffer()[(fx, fy)].bg, palette().button_hover, "Send Feedback lit");
        assert_eq!(screen_text(&term), at_rest, "no name for Send Feedback either");

        st.dirty = false;
        st.handle_event(Event::Mouse(moved(st.main_rect.x + 5, fy)));
        assert_eq!(st.footer_hover(), None, "off the buttons");
        assert!(st.dirty);

        st.handle_event(Event::Mouse(moved(gx, gy)));
        st.handle_event(Event::FocusLost);
        assert_eq!(st.footer_hover(), None, "the pointer may be anywhere once focus goes");

        // An overlay over the sidebar hides the hover; closing it shows the
        // hover again only because the pointer is still there.
        st.handle_event(Event::Mouse(moved(gx, gy)));
        st.handle_event(Event::Key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::CONTROL)));
        assert!(st.overlay.is_some());
        assert_eq!(st.footer_hover(), None, "under the palette");
        draw_frame(&mut term, &mut st).unwrap();
        st.handle_event(Event::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)));
        assert!(st.overlay.is_none());
        assert_eq!(st.footer_hover(), Some(FooterButton::Settings));
        // Motion while the overlay is up still moves the pointer.
        st.handle_event(Event::Key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::CONTROL)));
        st.handle_event(Event::Mouse(moved(st.main_rect.x + 5, 3)));
        st.handle_event(Event::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)));
        assert_eq!(st.footer_hover(), None, "the pointer left while the palette was up");

        // Clicking Settings covers the sidebar: no hover while it shows.
        st.handle_event(Event::Mouse(left_click(gx, gy)));
        assert!(st.settings_open());
        assert_eq!(st.footer_hover(), None, "Settings covers the sidebar");
    }

    #[test]
    fn back_and_esc_restore_the_view_selection_and_focus_without_touching_sessions() {
        let mut st = settings_state();
        let count = st.sidebar_view().unwrap().selectable_count();
        st.client.select(2, count);
        st.client.focus_main();
        st.dispatch_effect(Effect::OpenSettings);
        assert!(st.settings_open());
        // Keys inside Settings move its own selection, never the sidebar's.
        press(&mut st, KeyCode::Down);
        press(&mut st, KeyCode::Up);
        press(&mut st, KeyCode::Esc);
        assert!(!st.settings_open());
        assert!(matches!(st.main_view, MainView::Session));
        assert_eq!(st.sessions.current_target(), Some(&SessionRef::Orchestrator), "the session stays bound");
        assert_eq!(st.client.focus(), Focus::Main);
        assert_eq!(st.selection(), 2);

        // The Back row: from the sidebar, up to Back and Enter.
        st.client.focus_sidebar();
        st.client.select(1, count);
        st.dispatch_effect(Effect::OpenSettings);
        press(&mut st, KeyCode::Up);
        assert_eq!(st.settings.stop(), settings::Stop::Back);
        press(&mut st, KeyCode::Enter);
        assert!(!st.settings_open());
        assert_eq!(st.client.focus(), Focus::Sidebar);
        assert_eq!(st.selection(), 1);
    }

    #[test]
    fn settings_reopens_on_the_last_page_and_focus_moves_between_its_columns() {
        let mut st = settings_state();
        st.dispatch_effect(Effect::OpenSettings);
        press(&mut st, KeyCode::Tab);
        assert_eq!(st.settings.region(), settings::Region::Page);
        // The global focus chords step between Settings' sidebar and page.
        st.handle_event(Event::Key(KeyEvent::new(KeyCode::Char('h'), KeyModifiers::CONTROL)));
        assert_eq!(st.settings.region(), settings::Region::Sidebar);
        st.handle_event(Event::Key(KeyEvent::new(KeyCode::Char('l'), KeyModifiers::CONTROL)));
        assert_eq!(st.settings.region(), settings::Region::Page);
        type_key(&mut st, '1');
        assert_eq!(st.settings.page(), shelbi_app::settings::SettingsPage::General);
        press(&mut st, KeyCode::Esc);
        st.dispatch_effect(Effect::OpenSettings);
        assert_eq!(st.settings.page(), shelbi_app::settings::SettingsPage::General);
        assert_eq!(st.settings.region(), settings::Region::Sidebar, "it reopens on its sidebar");
    }

    #[test]
    fn connect_tracker_opens_settings_on_the_issues_page() {
        let mut st = settings_state();
        st.dispatch_effect(Effect::ConnectTracker { project: "app".into() });
        assert!(st.settings_open());
        assert_eq!(st.settings.page(), SettingsPage::Issues, "the tracker's page");
        assert_eq!(st.settings.region(), settings::Region::Page, "the keys go to the page");
        // Already open on another page, it moves there.
        let mut st = settings_state();
        st.dispatch_effect(Effect::OpenSettings);
        assert_eq!(st.settings.page(), SettingsPage::General);
        st.dispatch_effect(Effect::ConnectTracker { project: "app".into() });
        assert_eq!(st.settings.page(), SettingsPage::Issues);
    }

    #[test]
    fn esc_closes_the_innermost_first_and_typing_in_the_switcher_stays_in_it() {
        let mut st = settings_state();
        st.dispatch_effect(Effect::OpenSettings);
        // Down past Appearance, Keybindings, Terminal and Phones to the
        // project switcher; Enter opens the palette's Projects column.
        for _ in 0..5 {
            press(&mut st, KeyCode::Down);
        }
        assert_eq!(st.settings.stop(), settings::Stop::Switcher);
        press(&mut st, KeyCode::Enter);
        assert!(
            matches!(&st.overlay, Some(ActiveOverlay::Palette(p)) if p.projects_focused()),
            "the switcher is the palette's Projects column"
        );
        press(&mut st, KeyCode::Esc);
        assert!(st.overlay.is_none(), "Esc closes the switcher");
        assert!(st.settings_open(), "and leaves Settings up");

        // A text field over Settings takes every typed key: nothing moves in
        // Settings, nothing quits, nothing reaches the session.
        st.handle_event(Event::Key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::CONTROL)));
        for c in "jkq1,".chars() {
            type_key(&mut st, c);
        }
        let Some(ActiveOverlay::Palette(p)) = &st.overlay else {
            panic!("the palette stays open while typing");
        };
        assert_eq!(p.query(), "jkq1,");
        assert_eq!(st.settings.stop(), settings::Stop::Switcher);
        assert!(!st.should_quit);
        press(&mut st, KeyCode::Esc);
        assert!(st.settings_open());
        press(&mut st, KeyCode::Esc);
        assert!(!st.settings_open(), "the next Esc leaves Settings");
    }

    #[test]
    fn switching_project_keeps_the_page_and_reloads_for_the_new_project() {
        let mut st = test_state_with(Arc::new(RecordingLifecycle::default()));
        st.dispatch_effect(Effect::OpenSettings);
        settle_settings(&mut st);
        assert_eq!(st.settings.general().project(), Some("proj"));
        // The palette's switch, over Settings.
        st.dispatch_effect(Effect::SwitchProject {
            project: "beta".into(),
        });
        assert_eq!(st.client.project(), Some("beta"));
        assert!(st.settings_open(), "Settings stays up across the switch");
        assert_eq!(st.settings.page(), shelbi_app::settings::SettingsPage::General);
        settle_settings(&mut st);
        let summary = st.settings.general().done().unwrap();
        assert_eq!(
            summary.project.as_ref().unwrap().as_ref().unwrap().project,
            "beta",
            "the page shows the new project's settings"
        );
        // Back lands on the new project's view, its sidebar focused.
        press(&mut st, KeyCode::Esc);
        assert!(!st.settings_open());
        assert_eq!(st.client.focus(), Focus::Sidebar);
        assert!(matches!(st.main_view, MainView::Native(View::Issues)), "beta's default view");
    }

    #[test]
    fn a_load_for_the_project_left_is_dropped_when_it_lands_late() {
        let mut st = test_state_with(Arc::new(RecordingLifecycle::default()));
        let (release, gate) = std::sync::mpsc::channel::<()>();
        let gate = Mutex::new(gate);
        st.settings_reader = Arc::new(move |project: Option<&str>| {
            if project == Some("proj") {
                let _ = gate.lock().unwrap().recv();
            }
            settings::fixture_summary(project)
        });
        st.dispatch_effect(Effect::OpenSettings);
        // proj's read is stuck; the user switches before it lands.
        st.dispatch_effect(Effect::SwitchProject {
            project: "beta".into(),
        });
        settle_settings(&mut st);
        release.send(()).unwrap();
        assert!(
            wait_until(crate::TEST_WAIT, || {
                st.poll_settings();
                st.settings.dropped() == 1
            }),
            "proj's late read lands and is dropped"
        );
        let summary = st.settings.general().done().unwrap();
        assert_eq!(summary.project.as_ref().unwrap().as_ref().unwrap().project, "beta");
    }

    #[test]
    fn settings_draws_at_80x24_and_wide_over_the_hidden_view() {
        for (w, h) in [(80, 24), (160, 56)] {
            let mut st = settings_state();
            st.dispatch_effect(Effect::OpenSettings);
            settle_settings(&mut st);
            let mut term = Terminal::new(ratatui::backend::TestBackend::new(w, h)).unwrap();
            draw_frame(&mut term, &mut st).unwrap();
            let screen = screen_text(&term);
            // The controls lead; a short terminal scrolls to the summary.
            let mut wants = vec!["Settings", "Global", "General", "Appearance", "Terminal", " proj ", "Editor", "Esc back"];
            if h >= 48 {
                wants.extend(["This computer", "Settings folder", "PROJ", "Open in editor", "Edit Project Settings"]);
            } else {
                wants.push("↓ more");
            }
            for want in wants {
                assert!(screen.contains(want), "{w}x{h} shows {want:?}:\n{screen}");
            }
            // The nav sidebar's Orchestrator row is gone; only Settings' own
            // Orchestrator page row (its glyph and number) may show.
            assert!(
                screen.lines().filter(|l| l.contains("Orchestrator")).all(|l| l.contains("📡") && l.contains('8')),
                "{w}x{h}: the nav sidebar is replaced:\n{screen}"
            );
            // The settings sidebar sits in the sidebar's column, the page in main.
            let (bx, _) = find_on_screen(&term, "Settings").unwrap();
            assert!(contains(st.sidebar_rect, bx, 1), "{w}x{h}");
            let (gx, gy) = find_on_screen(&term, "Editor").unwrap();
            assert!(contains(st.main_rect, gx, gy), "{w}x{h}");
        }
    }

    #[test]
    fn a_short_terminal_scrolls_the_page_to_every_action() {
        let mut st = settings_state();
        st.dispatch_effect(Effect::OpenSettings);
        settle_settings(&mut st);
        let mut term = Terminal::new(ratatui::backend::TestBackend::new(64, 14)).unwrap();
        draw_frame(&mut term, &mut st).unwrap();
        assert!(screen_text(&term).contains("↓ more"), "what's below says so");
        // Tab to the page and walk down to its last action: it scrolls into view.
        press(&mut st, KeyCode::Tab);
        for _ in 0..7 {
            press(&mut st, KeyCode::Down);
        }
        draw_frame(&mut term, &mut st).unwrap();
        let screen = screen_text(&term);
        let (x, y) = find_on_screen(&term, "About Shelbi").expect("the last action is on screen");
        assert_eq!(term.backend().buffer()[(x, y)].bg, palette().button_focus, "and focused:\n{screen}");
        // A resize mid-visit redraws without panicking, down to a sliver.
        for (w, h) in [(30, 8), (12, 3), (200, 60)] {
            term.backend_mut().resize(w, h);
            draw_frame(&mut term, &mut st).unwrap();
        }
        st.handle_event(Event::Resize(200, 60));
        assert!(st.settings_open());
    }

    #[test]
    fn page_actions_run_the_open_in_editor_paths() {
        let mut st = settings_state();
        st.dispatch_effect(Effect::OpenSettings);
        settle_settings(&mut st);
        st.effect_tap = Some(Vec::new());
        press(&mut st, KeyCode::Tab);
        // Past the Editor and Diff tool pickers and Edit config.yaml, then
        // Edit Project Settings, to Edit Zen Mode.
        for _ in 0..4 {
            press(&mut st, KeyCode::Char('j'));
        }
        press(&mut st, KeyCode::Enter);
        assert_eq!(
            st.effect_tap.as_ref().unwrap().last(),
            Some(&Effect::OpenEditor {
                target: shelbi_app::EditTarget::ZenMode
            })
        );
        assert!(st.settings_open(), "the editor opens over Settings, which stays");
    }

    #[test]
    fn mouse_clicks_rows_and_actions_and_the_wheel_moves_and_scrolls() {
        let mut st = settings_state();
        st.dispatch_effect(Effect::OpenSettings);
        settle_settings(&mut st);
        st.effect_tap = Some(Vec::new());
        // Tall enough that the summary's actions show under the controls.
        let mut term = Terminal::new(ratatui::backend::TestBackend::new(80, 60)).unwrap();
        draw_frame(&mut term, &mut st).unwrap();
        let (x, y) = find_on_screen(&term, "Edit Project Settings").unwrap();
        st.handle_event(Event::Mouse(left_click(x, y)));
        assert_eq!(st.settings.region(), settings::Region::Page);
        assert_eq!(
            st.effect_tap.as_ref().unwrap().last(),
            Some(&Effect::OpenEditor {
                target: shelbi_app::EditTarget::Project
            })
        );
        // The wheel over the sidebar moves its selection.
        let side = st.sidebar_content_rect();
        st.handle_event(Event::Mouse(wheel(false, side.x + 2, side.y + 6)));
        assert_eq!(st.settings.stop(), settings::Stop::Page(shelbi_app::settings::SettingsPage::Appearance));
        st.handle_event(Event::Mouse(wheel(false, side.x + 2, side.y + 6)));
        assert_eq!(st.settings.stop(), settings::Stop::Page(shelbi_app::settings::SettingsPage::Keybindings));
        st.handle_event(Event::Mouse(wheel(false, side.x + 2, side.y + 6)));
        assert_eq!(st.settings.stop(), settings::Stop::Page(shelbi_app::settings::SettingsPage::Terminal));
        assert_eq!(st.settings.region(), settings::Region::Sidebar);
        // A click on the back button leaves.
        draw_frame(&mut term, &mut st).unwrap();
        st.handle_event(Event::Mouse(left_click(side.x + 4, side.y + 1)));
        assert!(!st.settings_open());
    }

    #[test]
    fn esc_on_the_leave_prompt_over_a_typed_command_keeps_it_unsaved() {
        let mut st = settings_state();
        st.dispatch_effect(Effect::OpenSettings);
        settle_settings(&mut st);
        press(&mut st, KeyCode::Tab);
        // Editor ▸ Other command….
        press(&mut st, KeyCode::Enter);
        press(&mut st, KeyCode::End);
        press(&mut st, KeyCode::Enter);
        type_key(&mut st, 'x');
        assert!(st.settings.form().draft().is_some(), "typing");
        let mut term = Terminal::new(ratatui::backend::TestBackend::new(120, 40)).unwrap();
        draw_frame(&mut term, &mut st).unwrap();
        let (x, y) = find_on_screen(&term, "Keybindings").unwrap();
        st.handle_event(Event::Mouse(left_click(x, y)));
        assert!(st.settings.prompting(), "leaving asks");
        draw_frame(&mut term, &mut st).unwrap();
        press(&mut st, KeyCode::Esc);
        assert!(!st.settings.prompting(), "Esc closes the prompt");
        assert_eq!(st.settings.form().editor(), None, "nothing saved");
        assert!(st.settings.form().draft().is_some(), "the typed command stays");
    }

    #[test]
    fn unsaved_edits_ask_before_leaving_and_save_then_leave() {
        let mut st = settings_state();
        st.dispatch_effect(Effect::OpenSettings);
        st.settings.test_edits = Some(Ok(()));
        press(&mut st, KeyCode::Esc);
        assert!(st.settings_open() && st.settings.prompting());
        let mut term = Terminal::new(ratatui::backend::TestBackend::new(80, 24)).unwrap();
        draw_frame(&mut term, &mut st).unwrap();
        let screen = screen_text(&term);
        assert!(screen.contains("Save changes to General?") && screen.contains("Discard"), "{screen}");
        press(&mut st, KeyCode::Esc);
        assert!(!st.settings.prompting() && st.settings_open(), "Esc closes the prompt first");
        // A switch over a dirty page asks too, and Cancel keeps the project.
        st.dispatch_effect(Effect::SwitchProject {
            project: "beta".into(),
        });
        assert!(st.settings.prompting());
        type_key(&mut st, 'c');
        assert_eq!(st.client.project(), Some("proj"));
        // Leave again; Save runs off the UI thread, then Settings closes.
        press(&mut st, KeyCode::Esc);
        type_key(&mut st, 's');
        assert!(
            wait_until(crate::TEST_WAIT, || {
                st.poll_settings();
                !st.settings_open()
            }),
            "the save lands and Settings leaves"
        );
        assert!(st.settings.test_edits.is_none(), "the edits were saved");
    }

    // --- Settings ▸ General (tui-settings-general) -----------------------------

    /// Drain Settings' background work until `done` holds.
    fn settle_until(st: &mut ShellState, what: &str, mut done: impl FnMut(&ShellState) -> bool) {
        assert!(
            wait_until(crate::TEST_WAIT, || {
                st.poll_settings();
                done(st)
            }),
            "{what}"
        );
    }

    /// Settings open on General, loaded, the keys on its page (the theme).
    fn on_general_page(st: &mut ShellState) {
        st.dispatch_effect(Effect::OpenSettings);
        settle_settings(st);
        st.poll_settings();
        press(st, KeyCode::Tab);
    }

    /// What Tailscale SSH's part of General asks of the shell: every call that
    /// reaches a machine is made off the UI thread, and the link opens.
    #[test]
    fn general_runs_tailscale_ssh_off_the_ui_thread() {
        use shelbi_app::settings::tailscale::{Reading, Tailscale};
        use shelbi_app::settings::tailscale_ssh::test_support::{every_row, FakeSsh};
        let mut st = settings_state();
        let fake = Arc::new(FakeSsh::default());
        st.settings.set_ssh_actions(fake.clone());
        st.tailscale_reader = Arc::new(|| {
            Some(Reading { found: Tailscale::Running, machines: every_row(), again: Duration::from_secs(60) })
        });
        on_general_page(&mut st);
        settle_until(&mut st, "the machines show", |st| st.settings.focus_on("devbox").is_some());
        let go = |st: &mut ShellState, label: &str| {
            let at = st.settings.focus_on(label).unwrap_or_else(|| panic!("{label} is on the page"));
            (0..60).for_each(|_| press(st, KeyCode::Up));
            (0..at).for_each(|_| press(st, KeyCode::Down));
            press(st, KeyCode::Enter);
        };

        go(&mut st, "Connect with Tailscale SSH");
        settle_until(&mut st, "connections follow the switch", |_| fake.calls() == ["settle"]);

        go(&mut st, "devbox");
        press(&mut st, KeyCode::Down);
        press(&mut st, KeyCode::Enter);
        settle_until(&mut st, "the choice is saved", |_| fake.calls() == ["settle", "choose devbox On"]);

        go(&mut st, "Open Link");
        assert_eq!(st.opened_urls, ["https://login.tailscale.com/a/123"]);
    }

    /// Settings ▸ Appearance, read, with the focus on its Mode row.
    fn on_appearance_page(st: &mut ShellState) {
        st.open_settings_at(Some(SettingsPage::Appearance));
        settle_settings(st);
        st.poll_settings();
    }

    fn pick_theme(st: &mut ShellState, key: KeyCode) {
        press(st, key);
        settle_until(st, "the theme's write lands", |st| !st.settings.form().saving());
    }

    /// Change Theme… from the palette: Settings ▸ Appearance with the
    /// theme list open on the painted (dark) section; ↓ previews a dark
    /// palette across the whole frame (every cell on its ground), Enter
    /// saves `tui.dark_theme`, the desktop's untouched.
    #[test]
    fn change_theme_previews_live_and_saves_the_tuis_own_theme() {
        let mut st = settings_state();
        st.dispatch_effect(Effect::ChangeTheme);
        settle_until(&mut st, "the list opens once config.yaml reads", |st| st.settings.theme_list().is_open());
        let mut term = Terminal::new(ratatui::backend::TestBackend::new(110, 40)).unwrap();
        draw_frame(&mut term, &mut st).unwrap();
        assert!(crate::theme::installed().frame().is_none(), "Roadster to start");

        press(&mut st, KeyCode::Down);
        st.poll_settings();
        let first = shelbi_app::settings::theme_gallery::palettes(shelbi_app::theme::Appearance::Dark)[0];
        assert_eq!(crate::theme::tokens(), &first.theme(), "previewed live");
        draw_frame(&mut term, &mut st).unwrap();
        let buf = term.backend().buffer();
        let bare: Vec<String> = buf
            .content
            .iter()
            .enumerate()
            // The cell after a wide glyph (an emoji) is never sent: the
            // glyph covers it on screen.
            .filter(|(i, _)| *i == 0 || unicode_width::UnicodeWidthStr::width(buf.content[i - 1].symbol()) < 2)
            .filter(|(_, c)| c.bg == Color::Reset || c.fg == Color::Reset)
            .map(|(i, c)| format!("{i} {:?} fg={:?} bg={:?}", c.symbol(), c.fg, c.bg))
            .take(10)
            .collect();
        assert!(bare.is_empty(), "the theme's ground under the whole frame: {bare:?}");

        press(&mut st, KeyCode::Enter);
        settle_until(&mut st, "the theme's write lands", |st| !st.settings.form().saving());
        let cfg = st.settings_store.lock().unwrap().config.clone().unwrap();
        assert_eq!(cfg.tui.dark_theme.as_deref(), Some(first.id));
        assert_eq!(cfg.tui.light_theme.as_deref(), Some("roadster"), "each slot written");
        assert_eq!(cfg.tui.theme, None, "the legacy key isn't written");
        assert_eq!(cfg.desktop.dark_theme, None, "the desktop's theme is its own");
        assert_eq!(crate::theme::tokens(), &first.theme(), "kept");
        crate::theme::uninstall_for_test();
    }

    /// The PR's captures: Settings ▸ Appearance with the theme list open,
    /// previewing Roadster Dark, Tokyo Night, Catppuccin Latte and Matte
    /// Black, written as HTML and text to `$SHELBI_THEME_CAPTURES`. Does
    /// nothing without it.
    #[test]
    fn theme_captures_for_review() {
        use shelbi_app::settings::theme_gallery::CardId;
        use shelbi_app::theme::{Appearance, ThemeChoice};
        let Ok(dir) = std::env::var("SHELBI_THEME_CAPTURES") else {
            return;
        };
        let dir = std::path::PathBuf::from(dir);
        for (name, id) in [
            ("roadster-dark", "roadster"),
            ("tokyo-night", "tokyo-night"),
            ("catppuccin-latte", "catppuccin-latte"),
            ("matte-black", "matte-black"),
        ] {
            let mut st = settings_state();
            st.dispatch_effect(Effect::ChangeTheme);
            settle_until(&mut st, "the list opens", |st| st.settings.theme_list().is_open());
            let choice = ThemeChoice::parse(id).unwrap();
            let mode = match choice {
                ThemeChoice::Palette(p) => p.mode,
                _ => Appearance::Dark,
            };
            let want = CardId::new(mode, choice);
            if mode == Appearance::Light {
                // Auto → Light: the light section paints.
                press(&mut st, KeyCode::Right);
                st.poll_settings();
            }
            // To the top, then down to the card.
            for _ in 0..40 {
                press(&mut st, KeyCode::Up);
            }
            while st.settings.theme_list().cursor() != Some(want) {
                press(&mut st, KeyCode::Down);
            }
            st.poll_settings();
            let mut term = Terminal::new(ratatui::backend::TestBackend::new(120, 40)).unwrap();
            draw_frame(&mut term, &mut st).unwrap();
            let buf = term.backend().buffer();
            crate::theme::dump_dark_html(&dir, name, buf);
            let text: String = (0..buf.area.height)
                .map(|y| {
                    let row: String = (0..buf.area.width).map(|x| buf[(x, y)].symbol().to_string()).collect();
                    format!("{}\n", row.trim_end())
                })
                .collect();
            std::fs::write(dir.join(format!("{name}.txt")), text).unwrap();
            crate::theme::uninstall_for_test();
        }
    }

    #[test]
    fn a_theme_change_repaints_every_surface_live() {
        use shelbi_app::theme::Appearance;
        let mut st = settings_state();
        on_appearance_page(&mut st);
        assert_eq!(crate::theme::appearance(), Appearance::Dark);
        let mut term = Terminal::new(ratatui::backend::TestBackend::new(100, 30)).unwrap();
        draw_frame(&mut term, &mut st).unwrap();
        let dark_canvas = term.backend().buffer().clone();

        // Auto → Light, saved and applied without leaving Settings.
        pick_theme(&mut st, KeyCode::Right);
        assert_eq!(crate::theme::appearance(), Appearance::Light, "applied once saved");
        let tui = |cfg: &shelbi_state::UserConfig| cfg.theme_keys(shelbi_state::ThemeClient::Tui);
        let saved = tui(st.settings_store.lock().unwrap().config.as_ref().unwrap());
        assert_eq!(saved.theme, None, "the legacy key isn't written");
        assert_eq!(saved.appearance, Some(ThemePreference::Light));
        assert_eq!((saved.light_theme.as_deref(), saved.dark_theme.as_deref()), (Some("roadster"), Some("roadster")));
        draw_frame(&mut term, &mut st).unwrap();
        assert_ne!(term.backend().buffer(), &dark_canvas, "Settings itself repainted");
        crate::theme::assert_light_readable("live-light-settings", term.backend().buffer());

        // Every other surface draws light from its next frame: the sidebar
        // and the session chrome, the palette overlay, the board.
        press(&mut st, KeyCode::Esc);
        assert!(!st.settings_open());
        draw_frame(&mut term, &mut st).unwrap();
        crate::theme::assert_light_readable("live-light-session", term.backend().buffer());
        st.open_palette();
        draw_frame(&mut term, &mut st).unwrap();
        let mut palette = term.backend().buffer().clone();
        for cell in palette.content.iter_mut().filter(|c| c.symbol() == "●") {
            // The loaded project's pulse breathes down into the panel by
            // design (the palette's own light test pins it at its peak).
            cell.set_symbol(" ");
        }
        crate::theme::assert_light_readable("live-light-palette", &palette);
        press(&mut st, KeyCode::Esc);
        st.show(RowTarget::Native(View::Issues));
        draw_frame(&mut term, &mut st).unwrap();
        crate::theme::assert_light_readable("live-light-board", term.backend().buffer());

        // Auto goes back to dark: this terminal hasn't said what it is.
        st.show(RowTarget::Session(SessionRef::Orchestrator));
        on_appearance_page(&mut st);
        pick_theme(&mut st, KeyCode::Left);
        assert_eq!(st.settings.form().mode(&crate::theme::environment()), ThemePreference::Auto);
        assert_eq!(crate::theme::appearance(), Appearance::Dark, "Auto is dark until the terminal says");
        crate::theme::uninstall_for_test();
    }

    #[test]
    fn a_failed_theme_write_keeps_the_file_and_the_look() {
        use shelbi_app::theme::Appearance;
        let mut st = settings_state();
        on_appearance_page(&mut st);
        st.settings_store.lock().unwrap().fail_writes = Some("Permission denied (os error 13)".into());
        press(&mut st, KeyCode::Left);
        settle_until(&mut st, "the failed write lands", |st| !st.settings.form().saving());
        assert_eq!(crate::theme::appearance(), Appearance::Dark, "nothing applied");
        assert_eq!(st.settings.form().mode(&crate::theme::environment()), ThemePreference::Auto, "the control went back");
        let store = st.settings_store.lock().unwrap();
        assert!(store.config.as_ref().unwrap().theme_keys(shelbi_state::ThemeClient::Tui).is_empty());
        assert_eq!(store.writes, 0);
        drop(store);
        let mut term = Terminal::new(ratatui::backend::TestBackend::new(100, 30)).unwrap();
        draw_frame(&mut term, &mut st).unwrap();
        assert!(screen_text(&term).contains("Permission denied"), "{}", screen_text(&term));
        crate::theme::uninstall_for_test();
    }

    #[test]
    fn an_outside_edit_is_read_on_entering_settings_and_after_the_editor() {
        use shelbi_app::theme::Appearance;
        let mut st = settings_state();
        on_general_page(&mut st);
        press(&mut st, KeyCode::Esc);
        // config.yaml edited outside Shelbi (another client, a text editor).
        {
            let mut store = st.settings_store.lock().unwrap();
            let cfg = store.config.as_mut().unwrap();
            // The legacy shared key, which the TUI reads until the config
            // upgrade moves it.
            cfg.legacy_theme = Some(ThemePreference::Light);
            cfg.editor = Some("zed --wait".into());
        }
        on_general_page(&mut st);
        settle_until(&mut st, "the fresh read lands", |st| st.settings.form().editor() == Some("zed --wait"));
        assert_eq!(crate::theme::appearance(), Appearance::Light, "the TUI follows the file");

        // Edit config.yaml from Settings: on the editor's return the page
        // reads it again (the run loop's `load_settings(true)`).
        st.settings_store.lock().unwrap().config.as_mut().unwrap().tui.appearance = Some(ThemePreference::Dark);
        st.load_settings(true);
        settle_until(&mut st, "the read after the editor lands", |st| st.settings.form().mode(&crate::theme::environment()) == ThemePreference::Dark);
        assert_eq!(crate::theme::appearance(), Appearance::Dark);

        // A file that doesn't read: the controls go, the file stays as it was.
        st.settings_store.lock().unwrap().config = Err("mapping values are not allowed here".into());
        st.load_settings(true);
        settle_until(&mut st, "the failed read lands", |st| st.settings.form().unreadable().is_some());
        let mut term = Terminal::new(ratatui::backend::TestBackend::new(100, 30)).unwrap();
        draw_frame(&mut term, &mut st).unwrap();
        let text = screen_text(&term);
        assert!(text.contains("config.yaml doesn't read: mapping values"), "{text}");
        assert!(!text.contains("Auto   Dark   Light"), "no theme control over a broken file:\n{text}");
        assert_eq!(crate::theme::appearance(), Appearance::Dark, "the look stays");
        crate::theme::uninstall_for_test();
    }

    #[test]
    fn the_editor_command_saves_with_its_arguments_and_clears_to_the_fallback() {
        let mut st = settings_state();
        on_general_page(&mut st);
        // The Editor picker's list, its last entry: Other command….
        press(&mut st, KeyCode::Enter);
        press(&mut st, KeyCode::End);
        press(&mut st, KeyCode::Enter);
        for c in "code --wait".chars() {
            press(&mut st, KeyCode::Char(c));
        }
        assert_eq!(st.settings_store.lock().unwrap().writes, 0, "no write per keystroke");
        press(&mut st, KeyCode::Enter);
        settle_until(&mut st, "the editor's write lands", |st| !st.settings.form().saving());
        assert_eq!(
            st.settings_store.lock().unwrap().config.as_ref().unwrap().editor.as_ref().and_then(shelbi_state::ToolChoice::command),
            Some("code --wait")
        );
        // Default clears the editor setting: the list's first entry.
        press(&mut st, KeyCode::Enter);
        press(&mut st, KeyCode::Home);
        press(&mut st, KeyCode::Enter);
        settle_until(&mut st, "the clear lands", |st| !st.settings.form().saving());
        assert_eq!(st.settings_store.lock().unwrap().config.as_ref().unwrap().editor, None);
        let mut term = Terminal::new(ratatui::backend::TestBackend::new(100, 30)).unwrap();
        draw_frame(&mut term, &mut st).unwrap();
        assert!(screen_text(&term).contains("vim (the default)"), "{}", screen_text(&term));
    }

    #[test]
    fn the_pickers_list_the_detected_tools_and_an_app_pick_reaches_the_open_panel() {
        let mut st = settings_state();
        st.workspace = Some(WorkspaceInterface::new(
            "proj",
            st.connector.clone(),
            "alpha",
            "/wt/alpha",
            "Vim",
            "Developer",
            default_ws_status(),
            None,
        ));
        on_general_page(&mut st);
        settle_until(&mut st, "the tools are detected", |st| !st.settings.form().detected().editors.is_empty());
        // Editor ▸ Zed (Default, Neovim, Helix, Visual Studio Code, Zed).
        press(&mut st, KeyCode::Enter);
        for _ in 0..4 {
            press(&mut st, KeyCode::Down);
        }
        press(&mut st, KeyCode::Enter);
        settle_until(&mut st, "the pick lands", |st| !st.settings.form().saving());
        let zed = shelbi_state::ToolChoice::app("/Applications/Zed.app");
        assert_eq!(st.settings_store.lock().unwrap().config.as_ref().unwrap().editor, Some(zed));
        let w = st.workspace.as_ref().unwrap();
        assert_eq!(w.editor_label(), "Edit in Zed", "the open panel follows the setting");
        assert_eq!(w.apps(), shelbi_state::AppTools { editor: true, diff: false, builtin_diff: true });
    }

    // --- Settings ▸ Workflows (tui-settings-workflows), through the shell ---

    /// A throwaway `SHELBI_HOME` holding the Workflows fixture as projects
    /// `proj` and `beta`, held under `ENV_LOCK` for the test.
    struct WorkflowsHome {
        root: std::path::PathBuf,
        _lock: std::sync::MutexGuard<'static, ()>,
    }

    impl WorkflowsHome {
        fn new(tag: &str) -> WorkflowsHome {
            let lock = crate::test_support::ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            let root = std::env::temp_dir().join(format!("shb-shell-wf-{tag}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&root);
            std::env::set_var("SHELBI_HOME", &root);
            for project in ["proj", "beta"] {
                shelbi_app::settings::workflows::fixture::write_project(&root.join("projects"), project);
            }
            WorkflowsHome { root, _lock: lock }
        }

        fn file(&self, project: &str, file: &str) -> std::path::PathBuf {
            self.root.join("projects").join(project).join("workflows").join(file)
        }
    }

    impl Drop for WorkflowsHome {
        fn drop(&mut self) {
            std::env::remove_var("SHELBI_HOME");
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    /// Settings open on Workflows (two past Issues, `9`) over the test state,
    /// reading the real files under `_home`, loaded.
    fn workflows_state(_home: &WorkflowsHome) -> ShellState {
        let mut st = settings_state();
        st.workflows_reader = Arc::new(shelbi_app::settings::workflows::load);
        st.dispatch_effect(Effect::OpenSettings);
        // Workflows has no number: Agents' (9), then four down (Issues,
        // Documentation, Changelog).
        type_key(&mut st, '9');
        press(&mut st, KeyCode::Down);
        press(&mut st, KeyCode::Down);
        press(&mut st, KeyCode::Down);
        press(&mut st, KeyCode::Down);
        press(&mut st, KeyCode::Enter);
        settle_workflows(&mut st);
        st
    }

    /// Drain Settings until the Workflows page has its config and no save
    /// runs.
    fn settle_workflows(st: &mut ShellState) {
        assert!(
            wait_until(crate::TEST_WAIT, || {
                st.poll_settings();
                st.settings
                    .workflows()
                    .state()
                    .is_some_and(|s| s.config().is_some() && !s.saving())
            }),
            "the Workflows page loads and settles"
        );
    }

    #[test]
    fn workflows_opens_by_its_number_and_draws_at_80x24_and_wide() {
        let home = WorkflowsHome::new("draw");
        let mut st = workflows_state(&home);
        assert_eq!(st.settings.page(), shelbi_app::settings::SettingsPage::Workflows);
        for (w, h) in [(80, 24), (160, 48)] {
            let mut term = Terminal::new(ratatui::backend::TestBackend::new(w, h)).unwrap();
            draw_frame(&mut term, &mut st).unwrap();
            let screen = screen_text(&term);
            for want in ["Settings", "proj", "📑", "task  Default", "subtask", "New workflow"] {
                assert!(screen.contains(want), "{w}x{h} shows {want:?}:\n{screen}");
            }
            let (x, y) = find_on_screen(&term, "task  Default").unwrap();
            assert!(contains(st.main_rect, x, y), "{w}x{h}: the page is in the main area");
        }
        // Down the page: it scrolls the statuses into view at 80x24.
        press(&mut st, KeyCode::Tab);
        // From task: subtask, the Statuses heading's two buttons, then the
        // statuses down to Canceled.
        for _ in 0..9 {
            press(&mut st, KeyCode::Down);
        }
        let mut term = Terminal::new(ratatui::backend::TestBackend::new(80, 24)).unwrap();
        draw_frame(&mut term, &mut st).unwrap();
        let screen = screen_text(&term);
        assert!(screen.contains("▐ ● Canceled"), "the selection's pill:\n{screen}");
        assert!(screen.contains("⏎ rename · m actions"), "the hints name the row's keys:\n{screen}");
    }

    /// The screen rows a table row is lit on for the pointer.
    fn hover_lit(term: &Terminal<ratatui::backend::TestBackend>) -> Vec<u16> {
        let buf = term.backend().buffer();
        (0..buf.area.height)
            .filter(|&y| (0..buf.area.width).any(|x| buf[(x, y)].bg == palette().row_hover))
            .collect()
    }

    /// A Settings button lifts to its hover fill under the pointer (all
    /// three of its rows), repaints as the pointer comes and goes, and a
    /// click on it runs it.
    #[test]
    fn a_settings_button_lifts_under_the_pointer_and_runs_on_a_click() {
        let home = WorkflowsHome::new("button-hover");
        let mut st = workflows_state(&home);
        let mut term = Terminal::new(ratatui::backend::TestBackend::new(120, 40)).unwrap();
        draw_frame(&mut term, &mut st).unwrap();
        let (x, y) = find_on_screen(&term, "New workflow").expect("the heading's button");
        assert_eq!(term.backend().buffer()[(x, y)].bg, palette().button, "at rest");
        st.dirty = false;
        st.handle_event(Event::Mouse(moved(x + 2, y - 1)));
        assert!(st.dirty, "onto a button repaints");
        draw_frame(&mut term, &mut st).unwrap();
        let buf = term.backend().buffer();
        assert_eq!(buf[(x, y)].bg, palette().button_lit, "lit");
        assert_eq!(buf[(x, y - 1)].fg, palette().button_lit, "its cap too");
        // Off it: back to rest.
        st.dirty = false;
        st.handle_event(Event::Mouse(moved(x, y + 4)));
        assert!(st.dirty, "off a button repaints");
        draw_frame(&mut term, &mut st).unwrap();
        assert_eq!(term.backend().buffer()[(x, y)].bg, palette().button);
        // A click on its bottom cap runs it: the new workflow's name field.
        st.handle_event(Event::Mouse(left_click(x, y + 1)));
        assert!(st.settings.workflows().modal_open(), "New workflow opened its draft");
    }

    /// A Settings table row lights under the pointer (all its lines, capped
    /// with half blocks), repaints only when the row changes, and never
    /// outlives what's under the pointer: off the table, a scroll, a page
    /// switch and focus loss all leave nothing stale lit.
    #[test]
    fn settings_table_hover_follows_the_pointer_and_never_goes_stale() {
        let home = WorkflowsHome::new("hover");
        let mut st = workflows_state(&home);
        let mut term = Terminal::new(ratatui::backend::TestBackend::new(100, 30)).unwrap();
        draw_frame(&mut term, &mut st).unwrap();
        assert!(hover_lit(&term).is_empty(), "nothing lit before any motion");
        let (x, y) = find_on_screen(&term, "subtask").expect("the subtask row shows");

        st.dirty = false;
        st.handle_event(Event::Mouse(moved(x, y)));
        assert!(st.dirty, "a row under the pointer repaints");
        draw_frame(&mut term, &mut st).unwrap();
        assert_eq!(hover_lit(&term), vec![y, y + 1], "both of the row's lines light");
        let buf = term.backend().buffer();
        let cap = (0..buf.area.width).find(|&cx| buf[(cx, y)].symbol() == "▐").expect("a left cap");
        assert_eq!(buf[(cap, y)].fg, palette().row_hover, "the cap carries the hover fill");
        assert!(cap < x, "the cap is left of the row's text");

        // The row's second line is the same row: its hover doesn't move.
        assert!(!st.settings.hover_moved(Some((x + 3, y + 1))), "still on the same row");
        assert!(st.settings.hover_moved(Some((x, y + 2))), "the next line is another row");

        // The selected row keeps the selection's fill under the pointer.
        let (tx, ty) = find_on_screen(&term, "task  Default").unwrap();
        st.handle_event(Event::Mouse(moved(tx, ty)));
        draw_frame(&mut term, &mut st).unwrap();
        assert!(hover_lit(&term).is_empty(), "the selection wins");
        assert_eq!(term.backend().buffer()[(tx, ty)].bg, palette().selection);

        // Off the table: dark again.
        st.handle_event(Event::Mouse(moved(x, y)));
        draw_frame(&mut term, &mut st).unwrap();
        let (hx, hy) = find_on_screen(&term, "The statuses, agents and").unwrap();
        assert!(st.settings.hover_moved(Some((hx, hy))), "leaving the table moves the hover");
        st.handle_event(Event::Mouse(moved(hx, hy)));
        draw_frame(&mut term, &mut st).unwrap();
        assert!(hover_lit(&term).is_empty(), "leaving the table clears it");

        // A scroll moves the rows under a still pointer: only the row now
        // under it lights, never the one it was on.
        st.handle_event(Event::Mouse(moved(x, y)));
        draw_frame(&mut term, &mut st).unwrap();
        for _ in 0..3 {
            st.handle_event(Event::Mouse(wheel(false, x, y)));
        }
        draw_frame(&mut term, &mut st).unwrap();
        let lit = hover_lit(&term);
        assert!(lit.is_empty() || lit.contains(&y), "only the row under the pointer: {lit:?}");
        if let Some((_, sy)) = find_on_screen(&term, "subtask") {
            assert!(sy == y || !lit.contains(&sy), "subtask scrolled off the pointer and went dark");
        }

        // Another page under the same pointer: nothing of the last one stays.
        st.handle_event(Event::Key(KeyEvent::new(KeyCode::Char('3'), KeyModifiers::NONE)));
        assert_eq!(st.settings.page(), shelbi_app::settings::SettingsPage::Keybindings);
        draw_frame(&mut term, &mut st).unwrap();
        let lit = hover_lit(&term);
        assert!(lit.iter().all(|&ly| ly == y), "lit only under the pointer: {lit:?}");

        // Focus lost: the pointer may be anywhere.
        let (kx, ky) = find_on_screen(&term, "Open command palette").expect("the Global table shows");
        st.handle_event(Event::Mouse(moved(kx, ky)));
        draw_frame(&mut term, &mut st).unwrap();
        assert_eq!(hover_lit(&term), vec![ky], "a keybinding row lights");
        // An overlay over Settings takes the pointer; closing it lights the
        // row still under it.
        st.handle_event(Event::Key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::CONTROL)));
        assert!(st.overlay.is_some());
        draw_frame(&mut term, &mut st).unwrap();
        assert!(hover_lit(&term).is_empty(), "nothing lit under the palette");
        st.handle_event(Event::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)));
        draw_frame(&mut term, &mut st).unwrap();
        assert_eq!(hover_lit(&term), vec![ky], "lit again once it closes");
        st.dirty = false;
        st.handle_event(Event::FocusLost);
        assert!(st.dirty, "losing focus repaints the lit row");
        draw_frame(&mut term, &mut st).unwrap();
        assert!(hover_lit(&term).is_empty(), "nothing lit once focus goes");
    }

    #[test]
    fn a_workflow_created_from_the_keys_saves_off_the_ui_thread() {
        let home = WorkflowsHome::new("create");
        let mut st = workflows_state(&home);
        press(&mut st, KeyCode::Tab);
        type_key(&mut st, 'n');
        // Inside the name field digits and Esc belong to the field.
        for c in "hotfix4".chars() {
            type_key(&mut st, c);
        }
        assert_eq!(st.settings.page(), shelbi_app::settings::SettingsPage::Workflows, "4 typed, no page switch");
        press(&mut st, KeyCode::Backspace);
        st.handle_event(Event::Paste("-2".into()));
        press(&mut st, KeyCode::Enter);
        settle_workflows(&mut st);
        assert!(home.file("proj", "hotfix-2.yaml").exists());
        assert!(st.settings_open());
        // Esc in a field closes the field first, then Settings.
        type_key(&mut st, 'n');
        press(&mut st, KeyCode::Esc);
        assert!(st.settings_open() && !st.settings.workflows().modal_open());
        press(&mut st, KeyCode::Esc);
        assert!(!st.settings_open());
    }

    #[test]
    fn edit_yaml_hands_the_editor_the_file_and_its_return_reloads_the_page() {
        let home = WorkflowsHome::new("yaml");
        let mut st = workflows_state(&home);
        press(&mut st, KeyCode::Tab);
        st.settings.workflows_mut().select(&settings::workflows_item_status("todo"));
        type_key(&mut st, 'y');
        let path = st.pending_editor.take().expect("the editor is queued");
        assert_eq!(path, home.file("proj", "statuses.yaml"));
        // The user's edit, then the run loop's return path.
        let text = std::fs::read_to_string(&path).unwrap().replace("name: To Do", "name: Next up");
        std::fs::write(&path, text).unwrap();
        st.load_settings(true);
        assert!(wait_until(crate::TEST_WAIT, || {
            st.poll_settings();
            st.settings
                .workflows()
                .state()
                .and_then(|s| s.config())
                .is_some_and(|c| c.status("todo").is_some_and(|s| s.name == "Next up"))
        }));
        // A missing workflow file says so at its row rather than opening.
        std::fs::remove_file(home.file("proj", "subtask.yaml")).unwrap();
        st.settings.workflows_mut().select(&settings::workflows_item_workflow("subtask"));
        type_key(&mut st, 'y');
        assert!(st.pending_editor.is_none());
        let state = st.settings.workflows().state().unwrap();
        assert_eq!(
            state.error_at(&shelbi_app::settings::workflows::Target::Workflow("subtask".into())),
            Some("Couldn't find subtask.yaml.")
        );
    }

    #[test]
    fn a_project_switch_over_workflows_shows_the_new_projects_files() {
        let home = WorkflowsHome::new("switch");
        std::fs::write(
            home.file("beta", "statuses.yaml"),
            shelbi_app::settings::workflows::fixture::STATUSES.replace("name: Review", "name: QA"),
        )
        .unwrap();
        let mut st = workflows_state(&home);
        st.dispatch_effect(Effect::SwitchProject {
            project: "beta".into(),
        });
        assert!(st.settings_open(), "Settings stays up");
        settle_workflows(&mut st);
        let state = st.settings.workflows().state().unwrap();
        assert_eq!(state.project(), "beta");
        assert_eq!(state.config().unwrap().status("review").unwrap().name, "QA");
    }

    #[test]
    fn the_workflows_page_renders_readable_in_light() {
        use shelbi_app::theme::Appearance;
        let home = WorkflowsHome::new("light");
        let mut st = workflows_state(&home);
        press(&mut st, KeyCode::Tab);
        crate::theme::with_appearance(Appearance::Light, || {
            let mut term = Terminal::new(ratatui::backend::TestBackend::new(160, 48)).unwrap();
            draw_frame(&mut term, &mut st).unwrap();
            crate::theme::assert_light_readable("settings-workflows-shell", term.backend().buffer());
        });
    }

    // --- The workflow editor (tui-workflow-editor-form), through the shell ---

    /// Settings ▸ Workflows with workflow `name`'s editor open and loaded.
    fn editor_state(home: &WorkflowsHome, name: &str) -> ShellState {
        let mut st = workflows_state(home);
        press(&mut st, KeyCode::Tab);
        st.settings.workflows_mut().select(&settings::workflows_item_workflow(name));
        press(&mut st, KeyCode::Enter);
        assert!(st.settings.editor().is_some(), "Enter on a workflow opens its editor");
        settle_editor(&mut st);
        st
    }

    /// Drain Settings until the editor's draft is loaded and nothing runs.
    fn settle_editor(st: &mut ShellState) {
        assert!(
            wait_until(crate::TEST_WAIT, || {
                st.poll_settings();
                st.settings.editor().is_some_and(|e| e.state().is_some() && !e.busy())
            }),
            "the editor loads and settles"
        );
    }

    fn select_in_editor(st: &mut ShellState, item: settings::EditorItem) {
        assert!(st.settings.editor_mut().unwrap().select(&item), "{item:?}");
    }

    /// Type `text` into the editor's description, Enter to stop.
    fn type_description(st: &mut ShellState, text: &str) {
        select_in_editor(st, settings::EditorItem::Text(settings::EditorText::Description));
        press(st, KeyCode::Enter);
        for c in text.chars() {
            type_key(st, c);
        }
        press(st, KeyCode::Enter);
    }

    #[test]
    fn the_editor_takes_both_columns_at_80x24() {
        let home = WorkflowsHome::new("ed-draw");
        let mut st = editor_state(&home, "task");
        for (w, h) in [(80, 24), (160, 48)] {
            let mut term = Terminal::new(ratatui::backend::TestBackend::new(w, h)).unwrap();
            draw_frame(&mut term, &mut st).unwrap();
            let screen = screen_text(&term);
            for want in ["←", "task   Default", "Save changes", "⋮", "Workflow", "Name"] {
                assert!(screen.contains(want), "{w}x{h} shows {want:?}:\n{screen}");
            }
            // Discard changes gives way to the ⋮ menu at 80 columns.
            assert_eq!(screen.contains("Discard changes"), w > 80, "{w}x{h}:\n{screen}");
            assert!(!screen.contains("Global"), "the settings sidebar is hidden:\n{screen}");
            let (x, _) = find_on_screen(&term, "←").unwrap();
            assert!(x < st.main_rect.x, "{w}x{h}: the editor starts in the sidebar's column");
            for line in screen.lines() {
                assert!(crate::panel::display_width(line) <= w as usize);
            }
        }
    }

    #[test]
    fn a_save_runs_off_the_ui_thread_refreshes_and_back_lands_on_its_row() {
        let home = WorkflowsHome::new("ed-save");
        let mut st = editor_state(&home, "subtask");
        let before = std::fs::read_to_string(home.file("proj", "subtask.yaml")).unwrap();
        type_description(&mut st, " Saved.");
        assert_eq!(std::fs::read_to_string(home.file("proj", "subtask.yaml")).unwrap(), before, "not before Save");
        let refreshes = st.refresh_requests.get();
        st.handle_key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL));
        settle_editor(&mut st);
        assert!(std::fs::read_to_string(home.file("proj", "subtask.yaml")).unwrap().contains("parent task. Saved."));
        assert!(st.refresh_requests.get() > refreshes, "the board refreshes after a save");
        // Back: the Workflows page, its row selected, the index current.
        press(&mut st, KeyCode::Esc);
        assert!(st.settings_open() && st.settings.editor().is_none());
        assert!(
            wait_until(crate::TEST_WAIT, || {
                st.poll_settings();
                st.settings.workflows().state().is_some_and(|s| {
                    s.workflows().into_iter().any(|w| w.name == "subtask" && w.description.is_some_and(|d| d.ends_with("Saved.")))
                })
            }),
            "the index reads again and shows the save"
        );
        assert_eq!(st.settings.workflows().cursor_item(), Some(settings::workflows_item_workflow("subtask")));
    }

    #[test]
    fn edit_yaml_from_the_editor_reloads_it_on_return() {
        let home = WorkflowsHome::new("ed-yaml");
        let mut st = editor_state(&home, "task");
        type_key(&mut st, 'y');
        let path = st.pending_editor.take().expect("the editor is queued");
        assert_eq!(path, home.file("proj", "task.yaml"));
        let text = std::fs::read_to_string(&path).unwrap().replace("Branch work", "Edited by hand");
        std::fs::write(&path, text).unwrap();
        // The run loop's return path.
        st.load_settings(true);
        assert!(wait_until(crate::TEST_WAIT, || {
            st.poll_settings();
            st.settings
                .editor()
                .and_then(|e| e.state())
                .is_some_and(|s| s.workflow().description.as_deref().is_some_and(|d| d.starts_with("Edited by hand")))
        }));
        assert_eq!(st.client.project(), Some("proj"), "the project stays");
    }

    #[test]
    fn a_project_switch_with_unsaved_edits_asks_and_save_goes_on() {
        let home = WorkflowsHome::new("ed-switch");
        let mut st = editor_state(&home, "subtask");
        type_description(&mut st, " Before the switch.");
        st.dispatch_effect(Effect::SwitchProject { project: "beta".into() });
        assert!(st.settings.prompting(), "Save / Discard / Cancel first");
        assert_eq!(st.client.project(), Some("proj"));
        let mut term = Terminal::new(ratatui::backend::TestBackend::new(80, 24)).unwrap();
        draw_frame(&mut term, &mut st).unwrap();
        assert!(screen_text(&term).contains("Save changes to subtask?"), "{}", screen_text(&term));
        // Cancel stays with the edits.
        press(&mut st, KeyCode::Esc);
        assert!(!st.settings.prompting() && st.settings.editor().is_some_and(|e| e.is_dirty()));
        // Save: it saves, then switches; the editor (the old project's) goes.
        st.dispatch_effect(Effect::SwitchProject { project: "beta".into() });
        type_key(&mut st, 's');
        assert!(wait_until(crate::TEST_WAIT, || {
            st.poll_settings();
            st.client.project() == Some("beta")
        }));
        assert!(std::fs::read_to_string(home.file("proj", "subtask.yaml")).unwrap().contains("Before the switch."));
        assert!(st.settings_open() && st.settings.editor().is_none());
    }

    #[test]
    fn an_agents_assignment_opens_the_editor_on_its_status() {
        let home = WorkflowsHome::new("ed-link");
        let mut st = workflows_state(&home);
        st.apply_settings_action(settings::SettingsAction::EditWorkflow {
            name: "task".into(),
            status: Some("review".into()),
        });
        settle_editor(&mut st);
        let editor = st.settings.editor().unwrap();
        assert_eq!(editor.cursor_item(), Some(settings::EditorItem::Status("review".into())));
        assert_eq!(st.settings.page(), shelbi_app::settings::SettingsPage::Workflows, "Back lands on Workflows");
    }

    #[test]
    fn the_editor_renders_readable_in_light() {
        use shelbi_app::theme::Appearance;
        let home = WorkflowsHome::new("ed-light");
        let mut st = editor_state(&home, "task");
        crate::theme::with_appearance(Appearance::Light, || {
            let mut term = Terminal::new(ratatui::backend::TestBackend::new(160, 48)).unwrap();
            draw_frame(&mut term, &mut st).unwrap();
            crate::theme::assert_light_readable("settings-workflow-editor", term.backend().buffer());
        });
    }

    // --- The workflow editor's Builder (tui-workflow-editor-builder), through
    // the shell's real key and mouse path ---

    fn builder_state(home: &WorkflowsHome, name: &str) -> ShellState {
        let mut st = editor_state(home, name);
        type_key(&mut st, 'v');
        let editor = st.settings.editor().unwrap();
        assert_eq!(editor.state().unwrap().mode, shelbi_app::settings::workflow_editor::Mode::Builder);
        st
    }

    #[test]
    fn the_builder_adds_a_transition_by_keys_through_the_shell_and_saves_it() {
        let home = WorkflowsHome::new("bld-shell");
        let mut st = builder_state(&home, "task");
        let mut term = Terminal::new(ratatui::backend::TestBackend::new(80, 24)).unwrap();
        draw_frame(&mut term, &mut st).unwrap();
        let screen = screen_text(&term);
        for want in ["Builder", "Form", "◌ Backlog", "○ To Do", "◐ In Progress", "Initial"] {
            assert!(screen.contains(want), "{want}:\n{screen}");
        }
        assert!(!screen.contains("Global"), "it covers both columns:\n{screen}");
        // Backlog (the keyboard's first node), Add transition, → Canceled.
        press(&mut st, KeyCode::Down);
        type_key(&mut st, 'a');
        press(&mut st, KeyCode::Right);
        draw_frame(&mut term, &mut st).unwrap();
        assert!(screen_text(&term).contains("Transition from Backlog to Canceled"), "{}", screen_text(&term));
        press(&mut st, KeyCode::Enter);
        // Configure: the panel takes the canvas's place at 80x24.
        draw_frame(&mut term, &mut st).unwrap();
        let screen = screen_text(&term);
        assert!(screen.contains("New transition") && screen.contains("← Backlog"), "{screen}");
        press(&mut st, KeyCode::Enter);
        press(&mut st, KeyCode::Enter);
        select_in_editor(&mut st, settings::EditorItem::ConfirmNew);
        press(&mut st, KeyCode::Enter);
        let before = std::fs::read_to_string(home.file("proj", "task.yaml")).unwrap();
        let editor = st.settings.editor().unwrap();
        assert!(editor.is_dirty());
        assert!(editor.state().unwrap().transitions().iter().any(|t| t.from == "backlog" && t.to == "canceled"));
        // Save, off the UI thread, as the Form's.
        st.handle_key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL));
        settle_editor(&mut st);
        let after = std::fs::read_to_string(home.file("proj", "task.yaml")).unwrap();
        assert_ne!(after, before);
        assert!(after.contains("from: backlog") && after.contains("to: canceled"), "{after}");
        // The Form shows it, from the same (now saved) draft.
        type_key(&mut st, 'v');
        draw_frame(&mut term, &mut st).unwrap();
        let editor = st.settings.editor().unwrap();
        assert!(editor.items().iter().any(|i| matches!(i, settings::EditorItem::Transition(4))));
    }

    #[test]
    fn the_builder_selects_with_the_mouse_through_the_shell() {
        use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
        let home = WorkflowsHome::new("bld-mouse");
        let mut st = builder_state(&home, "task");
        let mut term = Terminal::new(ratatui::backend::TestBackend::new(140, 40)).unwrap();
        draw_frame(&mut term, &mut st).unwrap();
        let (x, y) = find_on_screen(&term, "◑ Review").expect("Review on the canvas");
        st.handle_event(Event::Mouse(MouseEvent { kind: MouseEventKind::Down(MouseButton::Left), column: x, row: y + 1, modifiers: KeyModifiers::NONE }));
        draw_frame(&mut term, &mut st).unwrap();
        let screen = screen_text(&term);
        assert!(screen.contains("Outgoing transitions") && screen.contains("→ Done · Push branch, Merge"), "{screen}");
    }

    #[test]
    fn the_builder_renders_readable_in_light_and_dark() {
        use shelbi_app::theme::Appearance;
        let home = WorkflowsHome::new("bld-light");
        let mut st = builder_state(&home, "task");
        // A selection, so the panel and the emphasis show too.
        press(&mut st, KeyCode::Down);
        press(&mut st, KeyCode::Enter);
        for appearance in [Appearance::Light, Appearance::Dark] {
            crate::theme::with_appearance(appearance, || {
                for (w, h) in [(80, 24), (160, 48)] {
                    let mut term = Terminal::new(ratatui::backend::TestBackend::new(w, h)).unwrap();
                    draw_frame(&mut term, &mut st).unwrap();
                    let screen = screen_text(&term);
                    assert!(screen.contains("Status") && screen.contains("Backlog"), "{appearance:?} {w}x{h}:\n{screen}");
                    if appearance == Appearance::Light {
                        crate::theme::assert_light_readable(&format!("workflow-builder-{w}x{h}"), term.backend().buffer());
                    }
                }
            });
        }
    }

    #[test]
    fn settings_renders_readable_in_light() {
        use shelbi_app::theme::Appearance;
        let mut st = settings_state();
        st.dispatch_effect(Effect::OpenSettings);
        settle_settings(&mut st);
        crate::theme::with_appearance(Appearance::Light, || {
            let mut term = Terminal::new(ratatui::backend::TestBackend::new(100, 30)).unwrap();
            draw_frame(&mut term, &mut st).unwrap();
            crate::theme::assert_light_readable("settings", term.backend().buffer());
        });
    }

    // --- Settings ▸ Agents (tui-settings-agents), through the real event path

    /// A fixture project `proj` (and `beta`) in a throwaway `SHELBI_HOME`.
    fn agents_home(tag: &str) -> shelbi_app::settings::agents::fixture::Home {
        let lock = crate::test_support::ENV_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let home = shelbi_app::settings::agents::fixture::Home::new(&format!("shell-{tag}"), "proj", lock);
        home.add_project("beta");
        home
    }

    /// Drain Settings' background work until `done` holds.
    fn settle_agents(st: &mut ShellState, what: &str, mut done: impl FnMut(&ShellState) -> bool) {
        assert!(
            wait_until(Duration::from_secs(10), || {
                st.poll_settings();
                done(st)
            }),
            "{what}"
        );
    }

    #[test]
    fn the_agents_page_loads_edits_yaml_and_saves_shared_instructions_off_the_ui_thread() {
        let home = agents_home("page");
        let mut st = test_state_with(Arc::new(RecordingLifecycle::default()));
        st.dispatch_effect(Effect::OpenSettings);
        // Its number opens it, from the sidebar.
        type_key(&mut st, '9');
        assert_eq!(st.settings.page(), shelbi_app::settings::SettingsPage::Agents);
        settle_agents(&mut st, "the agents load", |st| st.settings.agents_page().state().config().is_some());
        let mut term = Terminal::new(ratatui::backend::TestBackend::new(160, 48)).unwrap();
        draw_frame(&mut term, &mut st).unwrap();
        let text = screen_text(&term);
        assert!(text.contains("orchestrator") && text.contains("Customized"), "{text}");

        // Edit YAML hands the user's editor agent.yaml, and the page reads
        // again when it returns (the run loop's reload).
        press(&mut st, KeyCode::Tab);
        press(&mut st, KeyCode::Down);
        type_key(&mut st, 'y');
        let path = st.pending_editor.take().expect("the editor is queued");
        assert_eq!(path, home.agents().join("orchestrator/agent.yaml"));

        // The shared instructions: open the editor, paste (a dropped file's
        // path goes there too, never to the session), save with Ctrl+S.
        for _ in 0..20 {
            press(&mut st, KeyCode::Down);
        }
        press(&mut st, KeyCode::Enter);
        st.handle_event(Event::Paste("Pasted.\r\n".into()));
        st.handle_event(Event::Key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL)));
        let preamble = home.agents().join("_shared/preamble.md");
        settle_agents(&mut st, "the save lands", |st| !st.settings.agents_page().state().saving());
        assert!(std::fs::read_to_string(&preamble).unwrap().starts_with("Pasted.\nYou are working"));
        assert!(st.settings.agents_page().editor_text().is_none(), "the editor closed");

        // A switch over Settings keeps the page, now for beta.
        st.dispatch_effect(Effect::SwitchProject { project: "beta".into() });
        assert!(st.settings_open());
        assert_eq!(st.settings.page(), shelbi_app::settings::SettingsPage::Agents);
        settle_agents(&mut st, "beta's agents load", |st| {
            st.settings.agents_page().project() == Some("beta") && st.settings.agents_page().state().config().is_some()
        });
        assert_eq!(
            st.settings.agents_page().state().shared_instructions(),
            shelbi_app::settings::agents::fixture::PREAMBLE,
            "beta's own preamble"
        );
    }

    // --- Settings ▸ Orchestrator (awareness-setting), through the real event path --

    #[test]
    fn the_orchestrator_page_saves_the_event_delivery_and_restarts_the_orchestrator() {
        use shelbi_app::settings::orchestrator::{RestartStatus, SaveStatus};
        use shelbi_core::AwarenessMode;
        let _home = agents_home("orchestrator");
        let mut st = test_state_with(Arc::new(RecordingLifecycle::default()));
        st.workflows_reader = Arc::new(shelbi_app::settings::workflows::load);
        let restarts = Arc::new(Mutex::new(Vec::<String>::new()));
        let recorded = restarts.clone();
        st.orchestrator_restarter = Arc::new(move |project: &str| {
            recorded.lock().unwrap().push(project.to_string());
            Ok(())
        });
        st.dispatch_effect(Effect::OpenSettings);
        // Its number opens it, from the sidebar.
        type_key(&mut st, '8');
        assert_eq!(st.settings.page(), shelbi_app::settings::SettingsPage::Orchestrator);
        settle_agents(&mut st, "the config loads", |st| st.settings.orchestrator().has_config());

        let mut term = Terminal::new(ratatui::backend::TestBackend::new(110, 32)).unwrap();
        draw_frame(&mut term, &mut st).unwrap();
        let text = screen_text(&term);
        for want in [
            "Event delivery",
            "( ) Heartbeat",
            "Checks in on a timer.",
            "(•) Awareness",
            "The default.",
            "Restart orchestrator",
            "Takes effect when the orchestrator restarts.",
        ] {
            assert!(text.contains(want), "{want:?} on the page:\n{text}");
        }
        let yaml = || std::fs::read_to_string(shelbi_state::projects_dir().unwrap().join("proj.yaml")).unwrap();
        assert!(!yaml().contains("awareness"), "a new project carries no key");

        // The keys: into the page, on v1, Enter picks it and saves.
        press(&mut st, KeyCode::Tab);
        press(&mut st, KeyCode::Enter);
        assert_eq!(st.settings.orchestrator().mode(), AwarenessMode::Heartbeat, "shown at once, pending");
        settle_agents(&mut st, "the save lands", |st| st.settings.orchestrator().status() == &SaveStatus::Saved);
        let project = shelbi_state::load_project("proj").unwrap();
        assert_eq!(project.orchestrator.awareness, AwarenessMode::Heartbeat);
        assert!(yaml().contains("  awareness: heartbeat\n"), "{}", yaml());
        draw_frame(&mut term, &mut st).unwrap();
        assert!(screen_text(&term).contains("(•) Heartbeat"));

        // ←/→ step the radio, saving each choice; the default leaves no key.
        press(&mut st, KeyCode::Right);
        settle_agents(&mut st, "the second save lands", |st| {
            st.settings.orchestrator().status() == &SaveStatus::Saved
                && st.settings.orchestrator().mode() == AwarenessMode::Awareness
        });
        assert_eq!(shelbi_state::load_project("proj").unwrap().orchestrator.awareness, AwarenessMode::Awareness);
        assert!(!yaml().contains("awareness"), "{}", yaml());

        // Restart orchestrator, below the radio (the focus followed the choice
        // onto Awareness), runs off the UI thread.
        press(&mut st, KeyCode::Down);
        press(&mut st, KeyCode::Enter);
        settle_agents(&mut st, "the restart lands", |st| {
            st.settings.orchestrator().restart_status() == &RestartStatus::Restarted
        });
        assert_eq!(*restarts.lock().unwrap(), vec!["proj".to_string()]);
    }

    // --- Settings ▸ Navigation (nav-items-settings), through the real event path --

    #[test]
    fn the_navigation_page_toggles_the_sidebars_views() {
        use shelbi_app::settings::navigation::SaveStatus;
        use shelbi_core::NavView;
        let _home = agents_home("navigation");
        let mut st = test_state_with(Arc::new(RecordingLifecycle::default()));
        st.workflows_reader = Arc::new(shelbi_app::settings::workflows::load);
        st.sidebar_model = Some(SidebarModel::skeleton("proj"));
        st.dispatch_effect(Effect::OpenSettings);
        // Right under Project, at the top of the project section: walk to it.
        for _ in 0..7 {
            press(&mut st, KeyCode::Down);
        }
        press(&mut st, KeyCode::Enter);
        assert_eq!(st.settings.page(), shelbi_app::settings::SettingsPage::Navigation);
        settle_agents(&mut st, "the config loads", |st| st.settings.navigation().has_config());

        let mut term = Terminal::new(ratatui::backend::TestBackend::new(110, 32)).unwrap();
        draw_frame(&mut term, &mut st).unwrap();
        let text = screen_text(&term);
        for want in ["Navigation", "Choose which views show in the sidebar.", "Jobs & Reminders", "Documentation"] {
            assert!(text.contains(want), "{want:?} on the page:\n{text}");
        }
        assert!(!text.contains("(Wiki)"), "Documentation's row drops \"(Wiki)\":\n{text}");

        // Into the page, down to Jobs & Reminders (last), Enter turns it on.
        press(&mut st, KeyCode::Tab);
        for _ in 0..4 {
            press(&mut st, KeyCode::Down);
        }
        press(&mut st, KeyCode::Enter);
        assert!(st.settings.navigation().is_on(NavView::JobsReminders), "shown at once, pending");
        settle_agents(&mut st, "the save lands", |st| st.settings.navigation().status() == &SaveStatus::Saved);
        assert_eq!(
            shelbi_state::workflow_config::project_nav("proj"),
            [NavView::Orchestrator, NavView::Issues, NavView::Docs, NavView::Changelog, NavView::JobsReminders]
        );
        // The sidebar lists it without waiting for a refresh.
        let labels: Vec<String> = st.sidebar_model.as_ref().unwrap().nav.iter().map(|n| n.label.clone()).collect();
        assert_eq!(labels, ["Orchestrator", "Issues", "Documentation", "Changelog", "Jobs & Reminders"]);

        // ← turns it off again.
        press(&mut st, KeyCode::Left);
        settle_agents(&mut st, "the second save lands", |st| {
            st.settings.navigation().status() == &SaveStatus::Saved && !st.settings.navigation().is_on(NavView::JobsReminders)
        });
        assert_eq!(shelbi_state::workflow_config::project_nav("proj"), NavView::DEFAULTS.to_vec());

        // Up to Changelog, Shift+↑ twice: it moves above Issues, the
        // focus going with it, and the sidebar follows.
        press(&mut st, KeyCode::Up);
        let shift = |st: &mut ShellState, code| st.handle_event(Event::Key(KeyEvent::new(code, KeyModifiers::SHIFT)));
        shift(&mut st, KeyCode::Up);
        settle_agents(&mut st, "the move lands", |st| st.settings.navigation().status() == &SaveStatus::Saved);
        shift(&mut st, KeyCode::Up);
        settle_agents(&mut st, "the second move lands", |st| {
            st.settings.navigation().status() == &SaveStatus::Saved && st.settings.navigation().rows()[1] == NavView::Changelog
        });
        assert_eq!(
            st.settings.navigation().rows(),
            [NavView::Orchestrator, NavView::Changelog, NavView::Issues, NavView::Docs, NavView::JobsReminders]
        );
        assert_eq!(
            shelbi_state::workflow_config::project_nav("proj"),
            [NavView::Orchestrator, NavView::Changelog, NavView::Issues, NavView::Docs]
        );
        let labels: Vec<String> = st.sidebar_model.as_ref().unwrap().nav.iter().map(|n| n.label.clone()).collect();
        assert_eq!(labels, ["Orchestrator", "Changelog", "Issues", "Documentation"]);
        // The page draws the new order.
        draw_frame(&mut term, &mut st).unwrap();
        let text = screen_text(&term);
        // Row by row: each screen line holds the settings sidebar (which
        // has an Issues page too), then the page: a label padded to its
        // toggle.
        let at = |label: &str| {
            text.lines()
                .position(|l| l.contains(&format!("{label:<18}[")))
                .unwrap_or_else(|| panic!("{label:?} on the page:\n{text}"))
        };
        assert!(at("Changelog") < at("Issues") && at("Issues") < at("Jobs & Reminders"), "{text}");
        // Enter on the moved row (the focus followed it) turns Changelog off.
        press(&mut st, KeyCode::Enter);
        assert!(!st.settings.navigation().is_on(NavView::Changelog));
    }

    // --- Settings ▸ Project (settings-properties-page), through the real event path --

    #[test]
    fn the_properties_page_edits_the_project_yaml_and_refuses_bad_values() {
        use shelbi_app::settings::orchestrator::SaveStatus;
        use shelbi_app::settings::properties::Text;
        let home = agents_home("properties");
        let yaml = shelbi_state::projects_dir().unwrap().join("proj.yaml");
        let commented = format!("# Proj's own notes.\n{}", std::fs::read_to_string(&yaml).unwrap());
        std::fs::write(&yaml, &commented).unwrap();
        let mut st = test_state_with(Arc::new(RecordingLifecycle::default()));
        st.workflows_reader = Arc::new(shelbi_app::settings::workflows::load);
        st.dispatch_effect(Effect::OpenSettings);
        // Its number opens it, from the sidebar: 6, the project section's first.
        type_key(&mut st, '6');
        assert_eq!(st.settings.page(), shelbi_app::settings::SettingsPage::Properties);
        settle_agents(&mut st, "the config loads", |st| st.settings.properties().form().editable());

        let mut term = Terminal::new(ratatui::backend::TestBackend::new(110, 60)).unwrap();
        draw_frame(&mut term, &mut st).unwrap();
        let text = screen_text(&term);
        for want in [
            "Project",
            "Settings for this project, stored in",
            "Name",
            "My project",
            "Repository",
            "Default branch",
            "Default workflow",
            "task",
            "Code host",
            "Automatic",
            "▸ Advanced",
        ] {
            assert!(text.contains(want), "{want:?} on the page:\n{text}");
        }
        assert!(
            !text.contains("Where this project's issues live") && !text.contains("(•) Local board"),
            "the issue tracker has its own page:\n{text}"
        );
        assert!(!text.contains("Default ($EDITOR or vim)") && !text.contains("editor:"), "no Editor field:\n{text}");

        // Into the page; Enter types in Name, Enter saves it.
        press(&mut st, KeyCode::Tab);
        press(&mut st, KeyCode::Enter);
        for _ in 0.."My project".len() {
            press(&mut st, KeyCode::Backspace);
        }
        for c in "Proj 4".chars() {
            type_key(&mut st, c);
        }
        assert_eq!(st.settings.page(), shelbi_app::settings::SettingsPage::Properties, "4 is typed, not a page");
        press(&mut st, KeyCode::Enter);
        settle_agents(&mut st, "the save lands", |st| st.settings.properties().form().status() == &SaveStatus::Saved);
        let text = std::fs::read_to_string(&yaml).unwrap();
        assert!(text.starts_with("# Proj's own notes.\n") && text.contains("name: Proj 4"), "{text}");
        assert_eq!(shelbi_state::load_project("proj").unwrap().display_label(), "Proj 4");

        // ←/→ on Default workflow picks the next one and saves it.
        for _ in 0..3 {
            press(&mut st, KeyCode::Down);
        }
        press(&mut st, KeyCode::Right);
        settle_agents(&mut st, "the workflow saves", |st| {
            st.settings.properties().form().status() == &SaveStatus::Saved
                && st.settings.properties().form().default_workflow() == "subtask"
        });
        assert_eq!(shelbi_state::load_project("proj").unwrap().default_workflow.as_deref(), Some("subtask"));

        // Code host is next: ← from Automatic wraps to No Git and saves
        // `git.host: none`.
        press(&mut st, KeyCode::Down);
        press(&mut st, KeyCode::Left);
        settle_agents(&mut st, "the code host saves", |st| {
            st.settings.properties().form().status() == &SaveStatus::Saved
                && st.settings.properties().form().git_host() == Some(shelbi_core::GitHost::NoGit)
        });
        assert!(shelbi_state::load_project("proj").unwrap().no_git());
        draw_frame(&mut term, &mut st).unwrap();
        assert!(screen_text(&term).contains("No Git"));

        // Advanced is the next stop after Code host; it opens, and a bad
        // interval is refused in red and not written.
        press(&mut st, KeyCode::Down);
        press(&mut st, KeyCode::Enter);
        assert!(st.settings.properties().form().advanced_open());
        press(&mut st, KeyCode::Down);
        press(&mut st, KeyCode::Enter);
        press(&mut st, KeyCode::Backspace);
        type_key(&mut st, '0');
        press(&mut st, KeyCode::Enter);
        assert_eq!(st.settings.properties().form().error(Text::PollInterval), Some("Use 1 to 3600 seconds."));
        let before = std::fs::read_to_string(&yaml).unwrap();
        draw_frame(&mut term, &mut st).unwrap();
        assert!(screen_text(&term).contains("Use 1 to 3600 seconds."));
        assert_eq!(std::fs::read_to_string(&yaml).unwrap(), before, "nothing was written");
        drop(home);
    }

    #[test]
    fn the_properties_page_warns_about_the_code_host_until_it_is_fixed() {
        use shelbi_app::settings::properties::CodeHost;
        use shelbi_state::git_host::{Capabilities, Cause, Problem};
        let home = agents_home("properties-code-host");
        let mut st = test_state_with(Arc::new(RecordingLifecycle::default()));
        st.workflows_reader = Arc::new(shelbi_app::settings::workflows::load);
        let signed_in = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let gh = signed_in.clone();
        st.code_host_reader = Arc::new(move |project: &str| {
            assert_eq!(project, "proj");
            let found = if gh.load(std::sync::atomic::Ordering::SeqCst) {
                Capabilities::Github
            } else {
                Capabilities::Problem(Problem { cause: Cause::NotSignedIn, folder: "/work".into(), on_github: true })
            };
            Some(CodeHost { setting: None, found })
        });
        st.dispatch_effect(Effect::OpenSettings);
        type_key(&mut st, '6');
        let warned = |st: &ShellState| {
            matches!(
                st.settings.properties().form().git_host_note(),
                shelbi_app::settings::properties::GitHostNote::Warning(_)
            )
        };
        settle_agents(&mut st, "the config loads and the code host is looked at", |st| {
            st.settings.properties().form().editable() && warned(st)
        });
        let mut term = Terminal::new(ratatui::backend::TestBackend::new(130, 60)).unwrap();
        draw_frame(&mut term, &mut st).unwrap();
        let text = screen_text(&term);
        assert!(text.contains("⚠ Not signed in to GitHub. Run `gh auth login`, then check"), "{text}");
        assert!(text.contains("Press r to check again."), "{text}");
        assert!(!text.contains("Automatic reads the repository"), "it takes the help's place:\n{text}");

        // Signed in since: r looks again.
        signed_in.store(true, std::sync::atomic::Ordering::SeqCst);
        press(&mut st, KeyCode::Tab);
        type_key(&mut st, 'r');
        settle_agents(&mut st, "the look lands", |st| !warned(st));
        draw_frame(&mut term, &mut st).unwrap();
        let text = screen_text(&term);
        assert!(!text.contains('⚠') && text.contains("Automatic reads the repository"), "{text}");
        drop(home);
    }

    // --- Settings ▸ Issues (linear-settings-ui, settings-issues-page) ----------

    /// A tracker service over canned Linear answers that records each
    /// connection and refuses the first (the board has issues).
    fn recording_tracker(
        asked: Arc<std::sync::Mutex<Vec<shelbi_app::tracker_connect::ConnectTracker>>>,
    ) -> TrackerServiceFor {
        use shelbi_app::tracker_connect::{ConnectError, Connected, StatusSync};
        Arc::new(move |_: &str| {
            let asked = asked.clone();
            shelbi_app::settings::tracker::TrackerService {
                connect: Arc::new(move |req| {
                    let mut asked = asked.lock().unwrap();
                    asked.push(req);
                    if asked.len() == 1 {
                        return Err(ConnectError::NotEmpty {
                            from: shelbi_core::IssueTrackerBackend::FileSystem,
                            to: shelbi_core::IssueTrackerBackend::Linear,
                            issues: 2,
                            message: "project `proj` has 2 issues on the local file system; switching to Linear \
                                      (ENG) would leave them behind. Move them first with `shelbi issue-store \
                                      migrate --to linear`, or switch anyway."
                                .into(),
                        });
                    }
                    Ok(Connected {
                        backend: shelbi_core::IssueTrackerBackend::Linear,
                        previous: shelbi_core::IssueTrackerBackend::FileSystem,
                        file: "proj.yaml".into(),
                        summary: "Linear: ENG (Engineering)".into(),
                        statuses: StatusSync::Synced("6 statuses from the Linear team".into()),
                    })
                }),
                linear: Arc::new(shelbi_app::linear_setup::fixture::answer),
                github: Arc::new(shelbi_app::github_setup::fixture::answer),
                sync_statuses: Arc::new(|| StatusSync::Synced("6 statuses from the Linear team".into())),
                preview: Arc::new(shelbi_app::tracker_connect::fixture::answer),
                local_issues: Arc::new(|| Ok(Default::default())),
                move_issues: Arc::new(shelbi_app::tracker_connect::fixture::moved),
                rules: Arc::new(shelbi_app::settings::board_rules::fixture::answer),
            }
        })
    }

    /// A config store that refuses everything and a hub that answers
    /// nothing: the Documentation page's ports unless a test gives it its own.
    pub(super) fn refusing_docs_ports() -> (shelbi_app::settings::store::Store, shelbi_app::settings::docs::Ask) {
        use shelbi_app::settings::store::{ConfigStore, WriteFailure};
        struct Refusing;
        impl ConfigStore for Refusing {
            fn write(&self, _: &shelbi_state::config_write::Plan) -> Result<(), WriteFailure> {
                Err(WriteFailure::Failed("tests write no ~/.shelbi".into()))
            }
            fn workflows(&self) -> Result<WorkflowConfig, String> {
                Err("tests read no ~/.shelbi".into())
            }
            fn agents(&self) -> Result<shelbi_state::agents_config::AgentsConfig, String> {
                Err("tests read no ~/.shelbi".into())
            }
        }
        let ask: shelbi_app::settings::docs::Ask = Arc::new(|_| {
            shelbi_app::docs::DocsReply::failed(shelbi_app::docs::FailureKind::Failed, "tests reach no hub")
        });
        (Arc::new(Refusing), ask)
    }

    /// The Documentation page over the test home's project files, and a hub that
    /// answers from `status` (Init sets it up) and records what it's asked.
    fn fake_docs_ports(
        status: Arc<std::sync::Mutex<shelbi_app::docs::DocsStatus>>,
        asked: Arc<std::sync::Mutex<Vec<shelbi_app::docs::DocsRequest>>>,
    ) -> DocsPortsFor {
        use shelbi_app::docs::{SyncState, DocsReply, DocsRequest};
        Arc::new(move |project: &str| {
            let (status, asked) = (status.clone(), asked.clone());
            let ask: shelbi_app::settings::docs::Ask = Arc::new(move |req: DocsRequest| {
                asked.lock().unwrap().push(req.clone());
                let mut s = status.lock().unwrap();
                if matches!(req, DocsRequest::Init) {
                    s.set_up = true;
                    s.state = SyncState::Synced;
                    s.root = "/home/u/.shelbi/projects/proj/docs".into();
                }
                DocsReply::Status(s.clone())
            });
            (shelbi_app::settings::store::Disk::store(project), ask)
        })
    }

    #[test]
    fn the_phones_page_opens_from_its_number_and_a_test_touches_no_authorized_keys() {
        use shelbi_app::settings::phones::{PhonesDone, PhonesWork};
        let mut st = settings_state();
        st.dispatch_effect(Effect::OpenSettings);
        // 5: the last Global page.
        type_key(&mut st, '5');
        assert_eq!(st.settings.page(), shelbi_app::settings::SettingsPage::Phones);
        // The list is read off the UI thread, and a test's port refuses it.
        settle_agents(&mut st, "the refusal lands", |st| {
            matches!(st.settings.phones().list(), shelbi_app::settings::phones::List::Failed(_))
        });
        let text = capture_screen(&mut st, "settings-phones-refused");
        assert!(text.contains("tests touch no authorized_keys"), "{text}");

        // A paired phone's row, with its Remove.
        let page = st.settings.phones_mut();
        page.visit();
        assert_eq!(page.take_work(), vec![PhonesWork::List]);
        page.done(PhonesDone::Listed(Ok(vec![shelbi_app::phones::Phone {
            id: "johns-iphone".into(),
            name: "John's iPhone".into(),
            key: "ssh-ed25519 AAAA".into(),
            fingerprint: "SHA256:abc".into(),
            paired_at: chrono::Utc::now(),
            authorized_keys: "/nowhere/authorized_keys".into(),
            line: String::new(),
            last_used: None,
        }])));
        let text = capture_screen(&mut st, "settings-phones-one");
        assert!(text.contains("John's iPhone") && text.contains("[ Remove ]") && text.contains("[ Add Phone ]"), "{text}");
    }

    #[test]
    fn the_changelog_settings_page_moves_the_entries_to_a_branch() {
        use crate::shell::changelog_storage::{Item, Press};
        use shelbi_app::changelog_storage::{StorageReply, StorageRequest, StorageStatus};
        use shelbi_core::{ChangelogConfig, ChangelogSource};
        let _home = agents_home("changelog");
        let mut st = test_state_with(Arc::new(RecordingLifecycle::default()));
        // An existing project: 3 entries in its state folder.
        let status = Arc::new(std::sync::Mutex::new(StorageStatus {
            config: Some(ChangelogConfig::state()),
            entries: 3,
            ..StorageStatus::default()
        }));
        let asked = Arc::new(std::sync::Mutex::new(Vec::new()));
        let (st_status, st_asked) = (status.clone(), asked.clone());
        st.changelog_ask = Arc::new(move |_: &str| {
            let (status, asked) = (st_status.clone(), st_asked.clone());
            Arc::new(move |req: StorageRequest| {
                asked.lock().unwrap().push(req.clone());
                let mut s = status.lock().unwrap();
                if let StorageRequest::Configure { config, move_entries, .. } = req {
                    s.moved = move_entries.then_some(s.entries);
                    s.block = Some(config.clone());
                    s.config = Some(config);
                }
                StorageReply::Status(s.clone())
            })
        });
        st.dispatch_effect(Effect::OpenSettings);
        // No number: Agents' (9), then three down.
        type_key(&mut st, '9');
        press(&mut st, KeyCode::Down);
        press(&mut st, KeyCode::Down);
        press(&mut st, KeyCode::Down);
        press(&mut st, KeyCode::Enter);
        assert_eq!(st.settings.page(), shelbi_app::settings::SettingsPage::Changelog);
        settle_agents(&mut st, "the hub answers", |st| st.settings.changelog().editor().form().loaded());
        press(&mut st, KeyCode::Tab);
        let text = capture_screen(&mut st, "settings-changelog");
        for want in [
            "🚀  Changelog  ",
            "Where the changelog is stored",
            "( ) A branch of the repository",
            "(•) Shelbi's project settings",
            "3 entries, on",
        ] {
            assert!(text.contains(want), "missing {want:?}:\n{text}");
        }
        // Up to the branch and pick it: the move is offered.
        let editor = |st: &ShellState| st.settings.changelog().editor().clone();
        while editor(&st).cursor() > 0 {
            press(&mut st, KeyCode::Up);
        }
        press(&mut st, KeyCode::Enter);
        assert_eq!(editor(&st).form().source(), ChangelogSource::Branch);
        let text = capture_screen(&mut st, "settings-changelog-move");
        assert!(text.contains("3 entries will be moved to the new location."), "{text}");
        assert!(text.contains("[ Switch without moving ]") && text.contains("[ Move ]"), "{text}");
        // Down to Move, and press it.
        while editor(&st).items().get(editor(&st).cursor()) != Some(&Item::Button(Press::Move)) {
            press(&mut st, KeyCode::Down);
        }
        press(&mut st, KeyCode::Enter);
        settle_agents(&mut st, "the move lands", |st| st.settings.changelog().editor().form().notice().is_some());
        let configure = asked.lock().unwrap().iter().find(|r| matches!(r, StorageRequest::Configure { .. })).cloned();
        assert_eq!(
            configure,
            Some(StorageRequest::Configure {
                config: ChangelogConfig { source: ChangelogSource::Branch, branch: Some("docs/changelog".into()), path: None },
                move_entries: true,
                shown: None, // no block yet
            })
        );
        assert!(!editor(&st).form().can_apply(), "it is on the branch now");
    }

    #[test]
    fn the_docs_page_sets_up_the_docs_edits_its_block_and_syncs_now() {
        use settings::docs::Item;
        use shelbi_app::docs::{SyncOp, DocsRequest, DocsStatus};
        use shelbi_core::{DocsSource, DocsSyncMode};
        let _home = agents_home("docs");
        let mut st = test_state_with(Arc::new(RecordingLifecycle::default()));
        let status = Arc::new(std::sync::Mutex::new(DocsStatus::not_set_up()));
        let asked = Arc::new(std::sync::Mutex::new(Vec::new()));
        st.docs_ports = fake_docs_ports(status.clone(), asked.clone());
        st.dispatch_effect(Effect::OpenSettings);
        // No number: Agents' (9), then two down.
        type_key(&mut st, '9');
        press(&mut st, KeyCode::Down);
        press(&mut st, KeyCode::Down);
        press(&mut st, KeyCode::Enter);
        assert_eq!(st.settings.page(), shelbi_app::settings::SettingsPage::Docs);
        settle_agents(&mut st, "the config and the status load", |st| {
            let f = st.settings.docs().form();
            f.config().is_some() && f.hub().is_some()
        });
        press(&mut st, KeyCode::Tab);
        let text = capture_screen(&mut st, "settings-docs-not-set-up");
        for want in [
            "📖  Documentation  ",
            "Plans, designs and decisions",
            "(•) Orphan branch",
            "( ) Repo folder",
            "Branch",
            "docs/planning",
            "[x] Auto-sync",
            "Not set up. This project has no docs yet.",
            "[ Set up docs ]",
        ] {
            assert!(text.contains(want), "missing {want:?}:\n{text}");
        }

        // → picks the folder (a draft: nothing is written before setup).
        let cursor_to = |st: &mut ShellState, item: Item| {
            for _ in 0..20 {
                let p = st.settings.docs();
                let at = p.items().iter().position(|i| *i == item).unwrap();
                match at.cmp(&p.cursor()) {
                    std::cmp::Ordering::Equal => return,
                    std::cmp::Ordering::Greater => press(st, KeyCode::Down),
                    std::cmp::Ordering::Less => press(st, KeyCode::Up),
                }
            }
            panic!("the cursor never reached {item:?}");
        };
        cursor_to(&mut st, Item::Source(DocsSource::Branch));
        press(&mut st, KeyCode::Right);
        assert_eq!(st.settings.docs().form().source(), DocsSource::Folder);
        assert!(shelbi_state::load_project("proj").unwrap().docs.is_none());

        // Set up writes the block and asks the hub.
        cursor_to(&mut st, Item::Button);
        press(&mut st, KeyCode::Enter);
        settle_agents(&mut st, "the docs are set up", |st| st.settings.docs().form().set_up());
        let block = shelbi_state::load_project("proj").unwrap().docs.unwrap();
        assert_eq!((block.source, block.path.as_deref()), (DocsSource::Folder, Some("docs")));
        assert!(asked.lock().unwrap().contains(&DocsRequest::Init));
        let text = capture_screen(&mut st, "settings-docs-set-up");
        assert!(text.contains("● Synced") && text.contains("[ Sync now ]"), "{text}");

        // The folder field: a path out of the repo is refused, a good one saves.
        cursor_to(&mut st, Item::Location);
        press(&mut st, KeyCode::Enter);
        assert!(st.settings.docs().typing());
        press(&mut st, KeyCode::End);
        for _ in 0..4 {
            press(&mut st, KeyCode::Backspace);
        }
        for c in "../out".chars() {
            type_key(&mut st, c);
        }
        press(&mut st, KeyCode::Enter);
        let text = capture_screen(&mut st, "settings-docs-refused");
        assert!(text.contains("inside the repo"), "{text}");
        assert_eq!(shelbi_state::load_project("proj").unwrap().docs.unwrap().path.as_deref(), Some("docs"));
        press(&mut st, KeyCode::Enter);
        press(&mut st, KeyCode::End);
        for _ in 0..6 {
            press(&mut st, KeyCode::Backspace);
        }
        for c in "handbook".chars() {
            type_key(&mut st, c);
        }
        press(&mut st, KeyCode::Enter);
        settle_agents(&mut st, "the folder saves", |st| !st.settings.docs().form().saving());
        assert_eq!(shelbi_state::load_project("proj").unwrap().docs.unwrap().path.as_deref(), Some("handbook"));

        // Space turns Auto-sync off.
        cursor_to(&mut st, Item::AutoSync);
        type_key(&mut st, ' ');
        settle_agents(&mut st, "auto-sync saves", |st| !st.settings.docs().form().saving());
        assert_eq!(shelbi_state::load_project("proj").unwrap().docs.unwrap().sync, DocsSyncMode::Manual);

        // Sync now asks the hub.
        asked.lock().unwrap().clear();
        cursor_to(&mut st, Item::Button);
        press(&mut st, KeyCode::Enter);
        settle_agents(&mut st, "the sync lands", |st| !st.settings.docs().form().syncing());
        assert!(asked.lock().unwrap().contains(&DocsRequest::Sync(SyncOp::Now)));

        // Shelbi's folder: once the hub has the docs there, only the choices
        // and where the folder is are left.
        cursor_to(&mut st, Item::Source(DocsSource::Folder));
        {
            let mut s = status.lock().unwrap();
            (s.source, s.root) = ("state".into(), "/srv/proj/docs-state".into());
        }
        press(&mut st, KeyCode::Right);
        settle_agents(&mut st, "the source saves", |st| {
            let f = st.settings.docs().form();
            !f.saving() && f.state_folder().is_some()
        });
        assert_eq!(shelbi_state::load_project("proj").unwrap().docs.unwrap().source, DocsSource::State);
        let text = capture_screen(&mut st, "settings-docs-state");
        assert!(text.contains("(•) Shelbi's folder") && text.contains("/srv/proj/docs-state"), "{text}");
        for gone in ["Auto-sync", "Synced", "Sync now", "handbook"] {
            assert!(!text.contains(gone), "{gone:?} still shows:\n{text}");
        }
        assert_eq!(st.settings.docs().items(), DocsSource::ALL.map(Item::Source));
    }

    /// Move the Issues page's cursor onto `item`.
    fn cursor_to(st: &mut ShellState, item: settings::issues::Item) {
        for _ in 0..40 {
            let p = st.settings.issues();
            let at = p.items().iter().position(|i| *i == item).unwrap_or_else(|| panic!("{item:?} isn't a stop"));
            match at.cmp(&p.cursor()) {
                std::cmp::Ordering::Equal => return,
                std::cmp::Ordering::Greater => press(st, KeyCode::Down),
                std::cmp::Ordering::Less => press(st, KeyCode::Up),
            }
        }
        panic!("the cursor never reached {item:?}");
    }

    fn capture_screen(st: &mut ShellState, name: &str) -> String {
        // Tall enough for the whole page: the captures show it unscrolled.
        let mut term = Terminal::new(ratatui::backend::TestBackend::new(110, 150)).unwrap();
        draw_frame(&mut term, st).unwrap();
        let text = screen_text(&term);
        if let Some(dir) = std::env::var_os("SHELBI_TUI_CAPTURE") {
            let _ = std::fs::create_dir_all(&dir);
            let _ = std::fs::write(std::path::Path::new(&dir).join(format!("{name}.txt")), &text);
        }
        text
    }

    #[test]
    fn the_issue_tracker_section_connects_linear_from_the_keys_and_forces_a_refused_switch() {
        use settings::issues::Item;
        use shelbi_app::new_project::Tracker;
        let home = agents_home("tracker");
        use shelbi_app::tracker_connect::starter::StarterKind;
        let mut st = test_state_with(Arc::new(RecordingLifecycle::default()));
        st.workflows_reader = Arc::new(shelbi_app::settings::workflows::load);
        let asked = Arc::new(std::sync::Mutex::new(Vec::new()));
        st.tracker_service = recording_tracker(asked.clone());
        st.dispatch_effect(Effect::OpenSettings);
        // Issues has no number: Agents' (9), then one down.
        type_key(&mut st, '9');
        press(&mut st, KeyCode::Down);
        press(&mut st, KeyCode::Enter);
        settle_agents(&mut st, "the config loads", |st| st.settings.issues().tracker().loaded());
        press(&mut st, KeyCode::Tab);

        // →→ on the boards: GitHub, then Linear (the cursor follows).
        cursor_to(&mut st, Item::Choice(Tracker::FileSystem));
        press(&mut st, KeyCode::Right);
        press(&mut st, KeyCode::Right);
        assert_eq!(st.settings.issues().tracker().tracker(), Tracker::Linear);
        settle_agents(&mut st, "the teams and the account load", |st| {
            st.settings.issues().tracker().linear().account().is_some()
        });

        // The team with →. No Project, Label or Assignee pickers: Board
        // rules choose the team's issues (they show once it's connected).
        cursor_to(&mut st, Item::Team);
        press(&mut st, KeyCode::Right);
        assert_eq!(st.settings.issues().tracker().linear().team(), "ENG");
        assert!(!st.settings.issues().items().iter().any(|i| matches!(i, Item::Rule(_))));
        let text = capture_screen(&mut st, "settings-tracker-linear");
        assert!(!text.contains("Assignee") && !text.contains("Board rules"), "{text}");
        for want in [
            "Issues",
            "Where this project's issues live",
            "(•) Linear",
            "Linear account  Ada Lovelace <ada@example.com>",
            "Change key…",
            "ENG  Engineering",
            "Shelbi shows and creates issues in ENG",
            "[ ] Require review before work starts",
            "Agents wait until someone moves an issue",
            "[x] Only issues assigned to me",
            "Agents start only issues assigned to",
            "[ Connect ]",
        ] {
            assert!(text.contains(want), "{want:?} on the page:\n{text}");
        }
        // The board rule it starts with: everything, until another is
        // picked. Labelled… types its label at once.
        assert!(text.contains("Which issues belong on this board?") && text.contains("(•) Everything in ENG"), "{text}");
        cursor_to(&mut st, Item::Starter(StarterKind::Everything));
        press(&mut st, KeyCode::Right);
        assert_eq!(st.settings.issues().tracker().starter().kind(), StarterKind::Mine);
        cursor_to(&mut st, Item::Starter(StarterKind::Labelled));
        press(&mut st, KeyCode::Enter);
        for c in "shelbi".chars() {
            press(&mut st, KeyCode::Char(c));
        }
        press(&mut st, KeyCode::Enter);
        let text = capture_screen(&mut st, "settings-tracker-starter");
        assert!(text.contains("(•) Labelled shelbi") && text.contains("You can add and change rules"), "{text}");
        // The rules toggle with Enter and ride with the connection.
        cursor_to(&mut st, Item::RequireReview);
        press(&mut st, KeyCode::Enter);
        cursor_to(&mut st, Item::AssignedOnly);
        press(&mut st, KeyCode::Enter);
        let text = capture_screen(&mut st, "settings-tracker-rules");
        assert!(text.contains("[x] Require review before work starts"), "{text}");
        assert!(text.contains("[ ] Only issues assigned to me"), "{text}");

        // Connect: refused, with the migrate hint and Switch anyway.
        cursor_to(&mut st, Item::Primary);
        press(&mut st, KeyCode::Enter);
        settle_agents(&mut st, "the connection is refused", |st| st.settings.issues().tracker().offers_force());
        let text = capture_screen(&mut st, "settings-tracker-refused");
        assert!(text.contains("migrate --to linear") && text.contains("[ Switch anyway ]"), "{text}");
        cursor_to(&mut st, Item::Force);
        press(&mut st, KeyCode::Enter);
        settle_agents(&mut st, "the forced connection lands", |st| {
            st.settings.issues().tracker().last_connected().is_some()
        });
        let asked = asked.lock().unwrap().clone();
        assert_eq!(asked.len(), 2);
        assert!(!asked[0].force && asked[1].force);
        let shelbi_app::tracker_connect::TrackerChoice::Linear(conn) = &asked[1].choice else { panic!("{asked:?}") };
        assert_eq!((conn.team.as_str(), conn.has_legacy_filters()), ("ENG", false));
        assert_eq!(conn.rules.iter().map(|r| r.name.as_str()).collect::<Vec<_>>(), ["Labelled shelbi"]);
        assert!(!st.settings.issues().tracker().shows_starter(), "connected: the Board rules take over");
        assert_eq!(
            asked[1].rules,
            Some(shelbi_core::AgentRules { require_review: true, assigned_only: false })
        );
        drop(home);
    }

    #[test]
    fn the_tracker_sections_rules_name_the_github_account_and_hide_for_the_local_board() {
        use settings::issues::Item;
        use shelbi_app::new_project::Tracker;
        let home = agents_home("tracker-rules");
        let mut st = test_state_with(Arc::new(RecordingLifecycle::default()));
        st.workflows_reader = Arc::new(shelbi_app::settings::workflows::load);
        let asked = Arc::new(std::sync::Mutex::new(Vec::new()));
        st.tracker_service = recording_tracker(asked);
        st.dispatch_effect(Effect::OpenSettings);
        // Issues has no number: Agents' (9), then one down.
        type_key(&mut st, '9');
        press(&mut st, KeyCode::Down);
        press(&mut st, KeyCode::Enter);
        settle_agents(&mut st, "the config loads", |st| st.settings.issues().tracker().loaded());
        press(&mut st, KeyCode::Tab);
        // The local board has no rules to show.
        assert!(!st.settings.issues().items().contains(&Item::AssignedOnly));
        cursor_to(&mut st, Item::Choice(Tracker::FileSystem));
        press(&mut st, KeyCode::Right);
        assert_eq!(st.settings.issues().tracker().tracker(), Tracker::Github);
        settle_agents(&mut st, "the gh login loads", |st| st.settings.issues().tracker().account().is_some());
        let text = capture_screen(&mut st, "settings-tracker-github-rules");
        assert!(text.contains("[x] Only issues assigned to me"), "{text}");
        assert!(text.contains("assigned to @octocat."), "{text}");
        assert!(text.contains("[ ] Require review before work starts"), "{text}");
        drop(home);
    }

    #[test]
    fn the_tracker_sections_key_field_masks_a_pasted_key_and_verifies_it() {
        use settings::issues::Item;
        use shelbi_app::new_project::Tracker;
        let home = agents_home("tracker-key");
        let mut st = test_state_with(Arc::new(RecordingLifecycle::default()));
        st.workflows_reader = Arc::new(shelbi_app::settings::workflows::load);
        st.tracker_service = Arc::new(|_: &str| shelbi_app::settings::tracker::TrackerService {
            connect: Arc::new(|_| Err(shelbi_app::tracker_connect::ConnectError::Failed("unused".into()))),
            linear: Arc::new(shelbi_app::linear_setup::fixture::no_key),
            github: Arc::new(shelbi_app::github_setup::fixture::answer),
            sync_statuses: Arc::new(|| shelbi_app::tracker_connect::StatusSync::NotNeeded),
            preview: Arc::new(shelbi_app::tracker_connect::fixture::answer),
            local_issues: Arc::new(|| Ok(Default::default())),
            move_issues: Arc::new(shelbi_app::tracker_connect::fixture::moved),
            rules: Arc::new(shelbi_app::settings::board_rules::fixture::answer),
        });
        st.dispatch_effect(Effect::OpenSettings);
        // Issues has no number: Agents' (9), then one down.
        type_key(&mut st, '9');
        press(&mut st, KeyCode::Down);
        press(&mut st, KeyCode::Enter);
        settle_agents(&mut st, "the config loads", |st| st.settings.issues().tracker().loaded());
        press(&mut st, KeyCode::Tab);
        cursor_to(&mut st, Item::Choice(Tracker::Linear));
        press(&mut st, KeyCode::Enter);
        settle_agents(&mut st, "no key", |st| st.settings.issues().tracker().linear().needs_key());
        let text = capture_screen(&mut st, "settings-tracker-no-key");
        for want in ["Not connected. Paste a personal API key.", "Linear API key", "Verify an API key first"] {
            assert!(text.contains(want), "{want:?} on the page:\n{text}");
        }
        cursor_to(&mut st, Item::Key);
        press(&mut st, KeyCode::Enter);
        assert!(st.settings.paste("lin_api_secret"));
        let text = capture_screen(&mut st, "settings-tracker-key-typed");
        assert!(text.contains("••••••••••••••") && !text.contains("lin_api_secret"), "masked:\n{text}");
        // Once the key is stored, Linear answers with it.
        st.tracker_service = Arc::new(|_: &str| shelbi_app::settings::tracker::TrackerService {
            connect: Arc::new(|_| Err(shelbi_app::tracker_connect::ConnectError::Failed("unused".into()))),
            linear: Arc::new(shelbi_app::linear_setup::fixture::answer),
            github: Arc::new(shelbi_app::github_setup::fixture::answer),
            sync_statuses: Arc::new(|| shelbi_app::tracker_connect::StatusSync::NotNeeded),
            preview: Arc::new(shelbi_app::tracker_connect::fixture::answer),
            local_issues: Arc::new(|| Ok(Default::default())),
            move_issues: Arc::new(shelbi_app::tracker_connect::fixture::moved),
            rules: Arc::new(shelbi_app::settings::board_rules::fixture::answer),
        });
        press(&mut st, KeyCode::Enter);
        settle_agents(&mut st, "the key is stored and the teams load", |st| {
            !st.settings.issues().tracker().linear().needs_key()
                && st.settings.issues().tracker().linear().teams().loaded().is_some()
        });
        drop(home);
    }

    #[test]
    fn a_linear_managed_catalog_is_read_only_but_its_categories_and_sync_now() {
        let home = agents_home("managed");
        shelbi_app::settings::workflows::fixture::write_linear_project(&shelbi_state::projects_dir().unwrap(), "proj");
        let mut st = test_state_with(Arc::new(RecordingLifecycle::default()));
        st.workflows_reader = Arc::new(shelbi_app::settings::workflows::load);
        st.tracker_service = recording_tracker(Arc::new(std::sync::Mutex::new(Vec::new())));
        st.dispatch_effect(Effect::OpenSettings);
        // Workflows has no number: Agents' (9), then four down (Issues,
        // Documentation, Changelog).
        type_key(&mut st, '9');
        press(&mut st, KeyCode::Down);
        press(&mut st, KeyCode::Down);
        press(&mut st, KeyCode::Down);
        press(&mut st, KeyCode::Down);
        press(&mut st, KeyCode::Enter);
        settle_agents(&mut st, "the workflows load", |st| {
            st.settings.workflows().state().is_some_and(|s| s.config().is_some())
        });
        let text = capture_screen(&mut st, "settings-statuses-managed");
        assert!(text.contains("Linear manages these statuses (team ENG)."), "{text}");
        assert!(text.contains("Sync now") && !text.contains("New status") && !text.contains("Renaming a status"), "{text}");

        // Into the page, onto the review row: Enter changes its category,
        // not its name.
        press(&mut st, KeyCode::Tab);
        for _ in 0..30 {
            if st.settings.workflows().cursor_item() == Some(settings::WorkflowsItem::Status("review".into())) {
                break;
            }
            press(&mut st, KeyCode::Down);
        }
        press(&mut st, KeyCode::Char('e'));
        press(&mut st, KeyCode::Char('x'));
        assert!(!st.settings.workflows().modal_open(), "no rename, no delete");
        press(&mut st, KeyCode::Enter);
        assert!(st.settings.workflows().modal_open(), "the category picker");
        press(&mut st, KeyCode::Up);
        press(&mut st, KeyCode::Enter);
        settle_agents(&mut st, "the category saves", |st| {
            st.settings.workflows().state().and_then(|s| s.config()).and_then(|c| c.status("review")).map(|s| s.category)
                == Some(shelbi_core::StatusCategory::Active)
        });

        // S syncs now.
        press(&mut st, KeyCode::Char('S'));
        settle_agents(&mut st, "the sync lands", |st| {
            st.settings.workflows().state().is_some_and(|s| s.sync_note().is_some())
        });
        let text = capture_screen(&mut st, "settings-statuses-synced");
        assert!(text.contains("Synced: 6 statuses from the Linear team."), "{text}");
        drop(home);
    }

    // --- the agent editor (tui-agent-editor), through the real event path --

    fn settle_agent_editor(st: &mut ShellState, what: &str) {
        settle_agents(st, what, |st| st.settings.agent_editor().is_some_and(|e| e.state().is_some() && !e.busy()));
    }

    /// Open Settings ▸ Agents and the agent editor on the page's first
    /// agent (the orchestrator), through the keys.
    fn open_agent_editor(st: &mut ShellState) {
        st.dispatch_effect(Effect::OpenSettings);
        type_key(st, '9');
        settle_agents(st, "the agents load", |st| st.settings.agents_page().state().config().is_some());
        press(st, KeyCode::Tab);
        press(st, KeyCode::Down);
        press(st, KeyCode::Enter);
        settle_agent_editor(st, "the editor loads");
    }

    /// Type `text` at the end of the editor's description, Enter to stop.
    fn type_agent_description(st: &mut ShellState, text: &str) {
        let item = settings::AgentItem::Text(settings::AgentText::Description);
        assert!(st.settings.agent_editor_mut().unwrap().select(&item));
        press(st, KeyCode::Enter);
        for c in text.chars() {
            type_key(st, c);
        }
        press(st, KeyCode::Enter);
    }

    #[test]
    fn the_agent_editor_saves_off_the_ui_thread_and_a_project_switch_asks_first() {
        let home = agents_home("agent-editor");
        let mut st = test_state_with(Arc::new(RecordingLifecycle::default()));
        open_agent_editor(&mut st);
        assert_eq!(st.settings.agent_editor().map(|e| e.name()), Some("orchestrator"));
        // It takes both columns, at 80x24.
        assert!(st.settings.covers_columns());
        let mut term = Terminal::new(ratatui::backend::TestBackend::new(80, 24)).unwrap();
        draw_frame(&mut term, &mut st).unwrap();
        let text = screen_text(&term);
        assert!(text.contains("orchestrator   Customized") && text.contains("Agent"), "{text}");

        // A typed description saves with Ctrl+S, off the UI thread.
        type_agent_description(&mut st, " Edited.");
        st.handle_event(Event::Key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL)));
        settle_agents(&mut st, "the save lands", |st| st.settings.agent_editor().is_some_and(|e| !e.busy() && !e.is_dirty()));
        let manifest = std::fs::read_to_string(home.agents().join("orchestrator/agent.yaml")).unwrap();
        assert!(manifest.contains("Edited."), "{manifest}");

        // Unsaved edits, then a switch: Settings asks; Save writes, then switches.
        type_agent_description(&mut st, " Again.");
        st.dispatch_effect(Effect::SwitchProject { project: "beta".into() });
        assert!(st.settings.prompting(), "the switch asks first");
        assert_eq!(st.client.project(), Some("proj"));
        type_key(&mut st, 's');
        settle_agents(&mut st, "saved, then switched", |st| st.client.project() == Some("beta"));
        let manifest = std::fs::read_to_string(home.agents().join("orchestrator/agent.yaml")).unwrap();
        assert!(manifest.contains("Edited. Again."), "{manifest}");
        assert!(st.settings.agent_editor().is_none(), "the old project's editor went with the switch");
    }

    #[test]
    fn the_agent_editor_reads_its_files_again_back_from_the_users_editor() {
        let home = agents_home("agent-editor-yaml");
        let mut st = test_state_with(Arc::new(RecordingLifecycle::default()));
        // The workflow editor reads the fixture's workflows.
        st.workflows_reader = Arc::new(shelbi_app::settings::workflows::load);
        open_agent_editor(&mut st);
        // `e`: instructions.md in the user's editor (nothing unsaved: at once).
        type_key(&mut st, 'e');
        let path = st.pending_editor.take().expect("the editor is queued");
        assert_eq!(path, home.agents().join("orchestrator/instructions.md"));
        std::fs::write(&path, "# Edited outside\n").unwrap();
        // The run loop's reload when the editor returns.
        st.load_settings(true);
        settle_agents(&mut st, "the editor reads again", |st| {
            st.settings.agent_editor().and_then(|e| e.state()).is_some_and(|s| s.agent().instructions() == "# Edited outside\n")
        });
        // An assignment row opens that workflow's editor on its status.
        let assignment = st.settings.agent_editor().unwrap().state().unwrap().assignments()[0].clone();
        assert!(st.settings.agent_editor_mut().unwrap().select(&settings::AgentItem::Assignment(0)));
        press(&mut st, KeyCode::Enter);
        assert!(st.settings.agent_editor().is_none());
        settle_editor(&mut st);
        let editor = st.settings.editor().unwrap();
        assert_eq!(editor.name(), assignment.workflow);
        assert_eq!(editor.cursor_item(), Some(settings::EditorItem::Status(assignment.status)));
    }

    // --- Settings ▸ Workspaces (tui-settings-workspaces), end to end --------

    /// A scripted [`pool_admin::PoolOps`]: worktrees are a set keyed by
    /// (machine, workspace) that materialize / move / remove update, and
    /// every call is recorded. The config is real: `pool_admin` reads and
    /// writes it under the test's `SHELBI_HOME`.
    #[derive(Default)]
    struct FakeOps {
        calls: Mutex<Vec<String>>,
        present: Mutex<std::collections::HashSet<(String, String)>>,
        active: Mutex<HashMap<String, String>>,
        hooks_merge: Mutex<bool>,
    }

    impl FakeOps {
        fn calls(&self) -> Vec<String> {
            self.calls.lock().unwrap().clone()
        }

        fn record(&self, call: String) {
            self.calls.lock().unwrap().push(call);
        }
    }

    impl shelbi_orchestrator::pool_admin::PoolOps for FakeOps {
        fn check_version(&self) -> Result<(), String> {
            Ok(())
        }
        fn active_task(&self, _: &shelbi_core::Project, ws: &str) -> Result<Option<String>, String> {
            Ok(self.active.lock().unwrap().get(ws).cloned())
        }
        fn open_assignments(&self, _: &shelbi_core::Project, _: &str) -> Result<Vec<String>, String> {
            Ok(Vec::new())
        }
        fn session(&self, _: &shelbi_core::Project, _: &shelbi_core::WorkspaceSpec) -> shelbi_orchestrator::pool_admin::SessionState {
            shelbi_orchestrator::pool_admin::SessionState::Dead
        }
        fn worktree(&self, m: &shelbi_core::Machine, w: &shelbi_core::WorkspaceSpec) -> shelbi_orchestrator::pool_admin::WorktreeState {
            if self.present.lock().unwrap().contains(&(m.name.clone(), w.name.clone())) {
                shelbi_orchestrator::pool_admin::WorktreeState::Clean
            } else {
                shelbi_orchestrator::pool_admin::WorktreeState::Missing
            }
        }
        fn materialize(&self, _: &shelbi_core::Project, m: &shelbi_core::Machine, w: &shelbi_core::WorkspaceSpec) -> Result<(), String> {
            self.record(format!("materialize {} {}", m.name, w.name));
            self.present.lock().unwrap().insert((m.name.clone(), w.name.clone()));
            Ok(())
        }
        fn wire_hooks(&self, _: &shelbi_core::Project, _: &shelbi_core::Machine, w: &shelbi_core::WorkspaceSpec) -> Result<shelbi_orchestrator::pool_admin::HookWiring, String> {
            self.record(format!("wire {}", w.name));
            Ok(if *self.hooks_merge.lock().unwrap() {
                shelbi_orchestrator::pool_admin::HookWiring::MergeRequired("merge Shelbi's hooks into .claude/settings.local.json".into())
            } else {
                shelbi_orchestrator::pool_admin::HookWiring::Wired
            })
        }
        fn move_worktree(&self, _: &shelbi_core::Project, m: &shelbi_core::Machine, from: &shelbi_core::WorkspaceSpec, to: &shelbi_core::WorkspaceSpec) -> Result<(), String> {
            self.record(format!("move {} {} {}", m.name, from.name, to.name));
            let mut present = self.present.lock().unwrap();
            present.remove(&(m.name.clone(), from.name.clone()));
            present.insert((m.name.clone(), to.name.clone()));
            Ok(())
        }
        fn remove_worktree(&self, _: &shelbi_core::Project, m: &shelbi_core::Machine, w: &shelbi_core::WorkspaceSpec) -> Result<(), String> {
            self.record(format!("remove {} {}", m.name, w.name));
            self.present.lock().unwrap().remove(&(m.name.clone(), w.name.clone()));
            Ok(())
        }
        fn kill_session(&self, _: &shelbi_core::Project, w: &shelbi_core::WorkspaceSpec) -> Result<(), String> {
            self.record(format!("kill {}", w.name));
            Ok(())
        }
    }

    const POOL_YAML: &str = "\
# The pool, as a person wrote it.
machines:
  - name: hub
    kind: local
    work_dir: /tmp/shelbi-tui-pool-hub
  - name: devbox
    kind: ssh
    host: devbox.lan
    work_dir: /home/u/proj
    tags: [linux]
    forward: tcp
workspaces:
  - name: alpha
    machine: hub
  - name: bravo
    machine: devbox
    tags: [gpu]
";

    const PROJECT_HEAD: &str = "name: Proj\ndefault_branch: main\norchestrator:\n  runner: claude\n\
                                agent_runners:\n  claude:\n    command: claude\n    flags: []\n";

    /// A temp `SHELBI_HOME` holding project `proj`, its pool in the global
    /// YAML or (in-repo) in `projects/proj/local.yaml`. Holds the env lock.
    struct PoolHome {
        root: PathBuf,
        /// The file the pool is declared in.
        file: PathBuf,
        /// In-repo only: the shared project file, which a pool edit leaves
        /// alone.
        shared: Option<PathBuf>,
        _lock: std::sync::MutexGuard<'static, ()>,
    }

    impl PoolHome {
        fn new(in_repo: bool) -> PoolHome {
            let lock = crate::test_support::ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            let root = std::env::temp_dir().join(format!(
                "shelbi-tui-pool-{}-{}",
                std::process::id(),
                std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
            ));
            std::env::set_var("SHELBI_HOME", &root);
            let projects = root.join("projects");
            std::fs::create_dir_all(&projects).unwrap();
            let (file, shared) = if in_repo {
                let repo = root.join("repo");
                std::fs::create_dir_all(repo.join(".shelbi")).unwrap();
                let shared = repo.join(".shelbi/project.yaml");
                std::fs::write(&shared, PROJECT_HEAD).unwrap();
                std::fs::create_dir_all(projects.join("proj")).unwrap();
                let local = projects.join("proj/local.yaml");
                std::fs::write(&local, format!("repo: {}\n{POOL_YAML}", repo.display())).unwrap();
                (local, Some(shared))
            } else {
                let global = projects.join("proj.yaml");
                std::fs::write(&global, format!("{PROJECT_HEAD}repo: ''\n{POOL_YAML}")).unwrap();
                (global, None)
            };
            PoolHome {
                root,
                file,
                shared,
                _lock: lock,
            }
        }

        fn text(&self) -> String {
            std::fs::read_to_string(&self.file).unwrap()
        }
    }

    impl Drop for PoolHome {
        fn drop(&mut self) {
            std::env::remove_var("SHELBI_HOME");
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    /// Settings open on Workspaces over the real reader and `pool_admin`
    /// over `ops`, the page focused and read.
    fn workspaces_state(ops: Arc<FakeOps>) -> ShellState {
        let mut st = settings_state();
        st.pool_reader = Arc::new(shelbi_app::settings::workspaces::read);
        st.pool_service = shelbi_orchestrator::pool_admin::workspace_service_with(ops);
        st.dispatch_effect(Effect::OpenSettings);
        settle_settings(&mut st);
        // The tenth page has no number key: the sidebar reaches it.
        let open = st.settings.request(settings::Leave::Page(shelbi_app::settings::SettingsPage::Workspaces));
        st.apply_settings_action(open);
        assert_eq!(st.settings.page(), shelbi_app::settings::SettingsPage::Workspaces);
        assert!(
            wait_until(crate::TEST_WAIT, || {
                st.poll_settings();
                st.settings.workspaces().state().and_then(|s| s.index()).is_some()
            }),
            "the pool reads"
        );
        press(&mut st, KeyCode::Tab);
        st
    }

    /// Drain Settings until the page's form or confirmation has an answer.
    fn settle_pool(st: &mut ShellState) {
        assert!(
            wait_until(crate::TEST_WAIT, || {
                st.poll_settings();
                let page = st.settings.workspaces();
                !page.form().is_some_and(|f| f.busy()) && !page.confirm().is_some_and(|c| c.busy())
            }),
            "the request lands"
        );
    }

    /// Wait for the page's rows to show `name` (or, `present` false, not).
    fn settle_rows(st: &mut ShellState, name: &str, present: bool) {
        assert!(
            wait_until(crate::TEST_WAIT, || {
                st.poll_settings();
                st.settings
                    .workspaces()
                    .state()
                    .and_then(|s| s.index())
                    .is_some_and(|i| i.workspaces.iter().any(|w| w.name == name) == present)
            }),
            "the page reads the pool again ({name} present: {present})"
        );
    }

    fn create_from_the_keyboard(in_repo: bool) {
        let home = PoolHome::new(in_repo);
        let ops = Arc::new(FakeOps::default());
        let mut st = workspaces_state(ops.clone());
        let mut term = Terminal::new(ratatui::backend::TestBackend::new(120, 40)).unwrap();
        draw_frame(&mut term, &mut st).unwrap();
        let screen = format!("{:?}", term.backend().buffer());
        assert!(screen.contains("alpha") && screen.contains("devbox"), "the page draws the pool");
        let before = home.text();
        let refreshes = st.refresh_requests.get();
        type_key(&mut st, 'n');
        for c in "zeta".chars() {
            type_key(&mut st, c);
        }
        press(&mut st, KeyCode::Tab); // Machine
        press(&mut st, KeyCode::Down);
        press(&mut st, KeyCode::Down);
        press(&mut st, KeyCode::Enter); // devbox
        press(&mut st, KeyCode::Tab); // Tags
        for c in "web".chars() {
            type_key(&mut st, c);
        }
        draw_frame(&mut term, &mut st).unwrap();
        let screen = format!("{:?}", term.backend().buffer());
        assert!(screen.contains("Also gets linux from devbox"), "inherited tags show apart");
        assert!(screen.contains("/home/u/proj/.shelbi/wt/zeta"), "the derived location");
        assert_eq!(home.text(), before, "nothing written before Create");
        press(&mut st, KeyCode::Enter);
        press(&mut st, KeyCode::Enter); // a second Enter is swallowed while busy
        settle_pool(&mut st);
        assert!(st.settings.workspaces().form().is_none(), "success closes the form");
        assert_eq!(
            ops.calls().iter().filter(|c| c.starts_with("materialize")).collect::<Vec<_>>(),
            ["materialize devbox zeta"],
            "one request, through the shared service"
        );
        let after = home.text();
        assert!(after.contains("- name: zeta") && after.contains("machine: devbox"), "{after}");
        assert!(after.contains("# The pool, as a person wrote it."), "comments survive: {after}");
        if let Some(shared) = &home.shared {
            assert_eq!(std::fs::read_to_string(shared).unwrap(), PROJECT_HEAD, "the shared file is untouched");
        }
        settle_rows(&mut st, "zeta", true);
        let page = st.settings.workspaces();
        let zeta = page.state().unwrap().index().unwrap().workspaces.iter().position(|w| w.name == "zeta").unwrap();
        assert_eq!(
            page.items()[page.cursor()],
            settings::workspaces::Item::Workspace(zeta),
            "the selection follows the new workspace"
        );
        assert!(st.refresh_requests.get() > refreshes, "the sidebar refreshes too");
        assert_eq!(st.settings.workspaces().state().unwrap().notice(), Some("Created zeta."));
    }

    #[test]
    fn creating_a_workspace_writes_the_global_config_through_the_shared_service() {
        create_from_the_keyboard(false);
    }

    #[test]
    fn creating_a_workspace_writes_the_in_repo_local_config_through_the_shared_service() {
        create_from_the_keyboard(true);
    }

    #[test]
    fn edit_and_rename_go_through_the_lifecycle_and_cancel_writes_nothing() {
        let home = PoolHome::new(false);
        let ops = Arc::new(FakeOps::default());
        ops.present.lock().unwrap().insert(("hub".into(), "alpha".into()));
        let mut st = workspaces_state(ops.clone());
        let before = home.text();
        // Down to alpha, edit, type, Esc: nothing written.
        press(&mut st, KeyCode::Down);
        press(&mut st, KeyCode::Enter);
        assert_eq!(st.settings.workspaces().form().unwrap().title(), "Edit alpha");
        type_key(&mut st, 'x');
        press(&mut st, KeyCode::Esc);
        assert!(st.settings.workspaces().form().is_none());
        assert_eq!(home.text(), before, "Cancel preserves the config");
        // Rename alpha to alpha2: the worktree moves, the config follows.
        type_key(&mut st, 'e');
        type_key(&mut st, '2');
        press(&mut st, KeyCode::Enter);
        settle_pool(&mut st);
        assert!(ops.calls().contains(&"move hub alpha alpha2".to_string()), "{:?}", ops.calls());
        assert!(home.text().contains("- name: alpha2"));
        settle_rows(&mut st, "alpha2", true);
        assert_eq!(st.settings.workspaces().state().unwrap().notice(), Some("Renamed alpha to alpha2."));
    }

    #[test]
    fn removal_honors_the_active_task_guard_then_removes_when_idle() {
        let home = PoolHome::new(false);
        let ops = Arc::new(FakeOps::default());
        ops.active.lock().unwrap().insert("alpha".into(), "fix-login".into());
        let mut st = workspaces_state(ops.clone());
        press(&mut st, KeyCode::Down); // alpha
        type_key(&mut st, 'd');
        press(&mut st, KeyCode::Tab); // Remove workspace
        press(&mut st, KeyCode::Enter);
        settle_pool(&mut st);
        let confirm = st.settings.workspaces().confirm().expect("the refusal stays up");
        assert!(confirm.error().unwrap().contains("fix-login"), "{:?}", confirm.error());
        assert!(home.text().contains("- name: alpha"), "nothing removed");
        assert!(!ops.calls().iter().any(|c| c.starts_with("remove")), "{:?}", ops.calls());
        // The task finishes; the same confirmation retries.
        ops.active.lock().unwrap().clear();
        press(&mut st, KeyCode::Enter);
        settle_pool(&mut st);
        assert!(st.settings.workspaces().confirm().is_none());
        assert!(!home.text().contains("- name: alpha"), "{}", home.text());
        settle_rows(&mut st, "alpha", false);
    }

    #[test]
    fn a_hook_merge_refusal_keeps_the_draft_and_writes_nothing() {
        let home = PoolHome::new(false);
        let ops = Arc::new(FakeOps::default());
        *ops.hooks_merge.lock().unwrap() = true;
        let mut st = workspaces_state(ops.clone());
        let before = home.text();
        type_key(&mut st, 'n');
        press(&mut st, KeyCode::Enter);
        settle_pool(&mut st);
        let form = st.settings.workspaces().form().expect("the form stays");
        assert_eq!(form.name(), "charlie", "the suggested name the draft kept");
        assert!(form.errors().general.as_deref().unwrap().contains("settings.local.json"));
        assert_eq!(home.text(), before, "the workspace wasn't declared");
    }

    #[test]
    fn a_request_still_running_at_a_project_switch_lands_without_touching_the_new_project() {
        let _home = PoolHome::new(false);
        let gate = Arc::new((Mutex::new(false), std::sync::Condvar::new()));
        let mut st = workspaces_state(Arc::new(FakeOps::default()));
        // A service that waits for the test before it answers.
        let g = gate.clone();
        let mut service = settings::unavailable_pool_service();
        service.add = Arc::new(move |_, req| {
            let (open, cv) = &*g;
            let mut open = open.lock().unwrap();
            while !*open {
                open = cv.wait(open).unwrap();
            }
            Ok(shelbi_core::pool::WorkspaceChange {
                workspace: shelbi_core::WorkspaceSpec {
                    name: req.name.clone(),
                    machine: "hub".into(),
                    tags: Vec::new(),
                    slot: None,
                },
                previous_name: None,
                previous_machine: None,
                slot: 0,
                worktree: PathBuf::new(),
                hooks: shelbi_core::pool::HooksOutcome::Skipped,
                warnings: Vec::new(),
            })
        });
        st.pool_service = service;
        type_key(&mut st, 'n');
        press(&mut st, KeyCode::Enter);
        assert!(st.settings.workspaces().form().unwrap().busy());
        st.switch_project("beta");
        assert!(st.settings.workspaces().form().is_none(), "the draft goes with the project");
        let refreshes = st.refresh_requests.get();
        {
            let (open, cv) = &*gate;
            *open.lock().unwrap() = true;
            cv.notify_all();
        }
        assert!(
            wait_until(crate::TEST_WAIT, || {
                st.poll_settings();
                st.settings.dropped() > 0
            }),
            "the old project's result lands and is dropped"
        );
        assert_eq!(st.refresh_requests.get(), refreshes, "beta isn't refreshed for proj's change");
        assert!(st.settings.workspaces().form().is_none());
    }

    // --- Settings ▸ Workspaces ▸ machines (tui-settings-machine-forms) ------

    use shelbi_app::settings::machine_form::{Field as MachineField, Focus as MachineFocus};

    /// [`workspaces_state`] with the machine form saving through
    /// `pool_admin` over `ops` too.
    fn machines_state(ops: Arc<FakeOps>) -> ShellState {
        let mut st = workspaces_state(ops.clone());
        st.machine_service = shelbi_orchestrator::pool_admin::machine_service_with(ops);
        st
    }

    /// Drain Settings until the machine form's save lands.
    fn settle_machine(st: &mut ShellState) {
        assert!(
            wait_until(crate::TEST_WAIT, || {
                st.poll_settings();
                !st.settings.workspaces().machine_form().is_some_and(|f| f.saving())
            }),
            "the save lands"
        );
    }

    /// Wait for the page's machine rows to show `name`.
    fn settle_machine_rows(st: &mut ShellState, name: &str) {
        assert!(
            wait_until(crate::TEST_WAIT, || {
                st.poll_settings();
                st.settings
                    .workspaces()
                    .state()
                    .and_then(|s| s.index())
                    .is_some_and(|i| i.machines.iter().any(|m| m.name == name))
            }),
            "the page reads the pool again ({name})"
        );
    }

    fn type_str(st: &mut ShellState, text: &str) {
        for c in text.chars() {
            type_key(st, c);
        }
    }

    fn ctrl(st: &mut ShellState, c: char) {
        st.handle_event(Event::Key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL)));
    }

    /// Open Configure on machine row `m` (0 = hub, 1 = devbox) from the
    /// page's first row.
    fn configure(st: &mut ShellState, m: usize) {
        // New, alpha, bravo, Add machine, then the machines.
        for _ in 0..(4 + m) {
            press(st, KeyCode::Down);
        }
        press(st, KeyCode::Enter);
        assert!(st.settings.workspaces().machine_form().expect("the form opens").title().starts_with("Configure "));
    }

    fn add_machine_from_the_keyboard(in_repo: bool) {
        let home = PoolHome::new(in_repo);
        let ops = Arc::new(FakeOps::default());
        let mut st = machines_state(ops.clone());
        let mut term = Terminal::new(ratatui::backend::TestBackend::new(120, 44)).unwrap();
        let before = home.text();
        let refreshes = st.refresh_requests.get();
        type_key(&mut st, 'm');
        type_str(&mut st, "gpu");
        press(&mut st, KeyCode::Tab);
        type_str(&mut st, "gpu.lan");
        press(&mut st, KeyCode::Tab);
        type_str(&mut st, "/srv/proj");
        press(&mut st, KeyCode::Tab);
        type_str(&mut st, "cuda, big-ram");
        draw_frame(&mut term, &mut st).unwrap();
        let screen = format!("{:?}", term.backend().buffer());
        assert!(screen.contains("Add machine") && screen.contains("Not checked"), "the form draws over the page");
        assert_eq!(home.text(), before, "nothing written before Add machine");
        press(&mut st, KeyCode::Enter);
        press(&mut st, KeyCode::Enter); // swallowed while saving
        settle_machine(&mut st);
        assert!(st.settings.workspaces().machine_form().is_none(), "success closes the form");
        let after = home.text();
        for want in ["- name: gpu", "host: gpu.lan", "work_dir: /srv/proj", "cuda", "big-ram", "# The pool, as a person wrote it."] {
            assert!(after.contains(want), "{want:?}: {after}");
        }
        assert_eq!(after.matches("- name: gpu").count(), 1, "saved once: {after}");
        if let Some(shared) = &home.shared {
            assert_eq!(std::fs::read_to_string(shared).unwrap(), PROJECT_HEAD, "the committed file is untouched");
        }
        assert!(ops.calls().is_empty(), "adding provisions nothing: {:?}", ops.calls());
        settle_machine_rows(&mut st, "gpu");
        let page = st.settings.workspaces();
        assert_eq!(page.state().unwrap().notice(), Some("Added gpu."));
        let gpu = page.state().unwrap().index().unwrap().machines.iter().position(|m| m.name == "gpu").unwrap();
        assert_eq!(page.items()[page.cursor()], settings::workspaces::Item::Machine(gpu), "the cursor follows");
        assert!(st.refresh_requests.get() > refreshes, "the sidebar and runtime views refresh");
    }

    /// Ctrl+T reaches both forms through the shell: none of its own keys
    /// takes it first, and its tick reads the machines.
    #[test]
    fn ctrl_t_lists_the_tailnets_machines_in_both_forms() {
        use crate::tailnet_picker::tests::{plan_peers, reader};
        let _home = PoolHome::new(false);
        let mut st = machines_state(Arc::new(FakeOps::default()));
        let mut term = Terminal::new(ratatui::backend::TestBackend::new(120, 50)).unwrap();
        let mut pick = |st: &mut ShellState| {
            let hinted = wait_until(crate::TEST_WAIT, || {
                st.poll_settings();
                st.poll_launch();
                draw_frame(&mut term, st).unwrap();
                screen_text(&term).contains("Ctrl+T: pick from your tailnet")
            });
            assert!(hinted, "the machines are read");
            ctrl(st, 't');
            press(st, KeyCode::Down);
            draw_frame(&mut term, st).unwrap();
            assert!(screen_text(&term).contains("offline · last seen 2h ago"));
            press(st, KeyCode::Enter);
        };
        st.settings.workspaces_mut().set_peers(|_| reader(plan_peers()));
        type_key(&mut st, 'm');
        pick(&mut st);
        assert_eq!(st.settings.workspaces().machine_form().unwrap().text(MachineField::Host), "ohmacky");
        press(&mut st, KeyCode::Esc);

        st.effect_tap = None;
        let recents = shelbi_app::launch::RecentRemotes::live();
        let dialog = crate::launch::ConnectDialog::new(st.remote.clone().unwrap(), recents, false);
        st.overlay = Some(ActiveOverlay::ConnectRemote(Box::new(dialog.with_peers(reader(plan_peers())))));
        pick(&mut st);
        assert!(matches!(&st.overlay, Some(ActiveOverlay::ConnectRemote(d)) if d.flow().host() == "ohmacky"));
    }

    #[test]
    fn adding_a_machine_writes_the_global_config_through_the_shared_service() {
        add_machine_from_the_keyboard(false);
    }

    #[test]
    fn adding_a_machine_writes_the_in_repo_local_config_through_the_shared_service() {
        add_machine_from_the_keyboard(true);
    }

    /// The machine form's readiness check and setup from real key
    /// events: the work runs on its own thread (the loop keeps taking keys,
    /// which stay in the form), nothing is written to the project's config
    /// until Add machine, and the binary the check verified is recorded once
    /// the save commits it.
    #[test]
    fn a_machine_check_and_install_run_off_the_loop_and_save_nothing() {
        use shelbi_orchestrator::machine_readiness::fake::{self, installed, out, Remote, Script};
        use std::sync::atomic::Ordering;
        let home = PoolHome::new(false);
        let ops = Arc::new(FakeOps::default());
        let mut st = machines_state(ops);
        let missing = Remote { path_bin: None, ..Remote::default() };
        let script = Arc::new(Script::new(vec![missing.reply()]));
        script.hold.store(true, Ordering::Release);
        let records = Arc::new(std::sync::Mutex::new(Vec::new()));
        let seen = records.clone();
        st.readiness_service = shelbi_orchestrator::machine_readiness::service_with(
            fake::connector(script.clone()),
            Arc::new(fake::Fetch::none()),
            Arc::new(move |r: &shelbi_app::settings::machine_check::Record| seen.lock().unwrap().push(r.clone())),
            shelbi_orchestrator::machine::parse_version("0.9.0").unwrap(),
        );
        let mut term = Terminal::new(ratatui::backend::TestBackend::new(120, 60)).unwrap();
        let before = home.text();
        type_key(&mut st, 'm');
        type_str(&mut st, "gpu");
        press(&mut st, KeyCode::Tab);
        type_str(&mut st, "gpu.lan");
        press(&mut st, KeyCode::Tab);
        type_str(&mut st, "/srv/proj");
        press(&mut st, KeyCode::Tab);
        press(&mut st, KeyCode::Tab);
        assert_eq!(
            st.settings.workspaces().machine_form().unwrap().focus(),
            shelbi_app::settings::machine_form::Focus::Test
        );

        // The check holds on the remote; the loop goes on taking keys.
        press(&mut st, KeyCode::Enter);
        assert!(st.settings.workspaces().checking(), "the check runs off the loop");
        press(&mut st, KeyCode::BackTab);
        type_str(&mut st, "cuda");
        let page = st.settings.workspaces();
        assert_eq!(page.machine_form().unwrap().text(shelbi_app::settings::machine_form::Field::Tags), "cuda", "keys reach the form");
        assert!(page.checking(), "a tag edit doesn't touch the check");
        draw_frame(&mut term, &mut st).unwrap();
        let screen = format!("{:?}", term.backend().buffer());
        assert!(screen.contains("Checking…") && screen.contains("Stop check"), "progress shows");

        script.hold.store(false, Ordering::Release);
        assert!(
            wait_until(crate::TEST_WAIT, || {
                st.poll_settings();
                !st.settings.workspaces().checking()
            }),
            "the check lands"
        );
        let form_now = st.settings.workspaces().machine_form().unwrap();
        assert_eq!(form_now.panel().title, "Shelbi CLI needed");
        assert!(form_now.offers_install());

        // Set Up, already checked: the install, then the check again.
        let after = Remote {
            path_bin: None,
            home_bin: Some(("/home/me/.shelbi/bin/shelbi", "shelbi 0.9.0")),
            ..Remote::default()
        };
        script.push(vec![missing.reply(), Ok(out(0, &installed("0.9.0"), "")), after.reply()]);
        press(&mut st, KeyCode::Tab); // Test
        press(&mut st, KeyCode::Tab); // Set Up
        press(&mut st, KeyCode::Enter);
        assert!(
            wait_until(crate::TEST_WAIT, || {
                st.poll_settings();
                !st.settings.workspaces().checking()
            }),
            "the install lands"
        );
        let form_now = st.settings.workspaces().machine_form().unwrap();
        assert_eq!(form_now.panel().title, "Connection successful");
        assert_eq!(home.text(), before, "neither the check nor the install wrote the config");
        assert!(records.lock().unwrap().is_empty(), "an unsaved draft records nothing");

        // Add machine saves it, and records what the check verified.
        for _ in 0..3 {
            press(&mut st, KeyCode::Tab);
            if st.settings.workspaces().machine_form().unwrap().focus() == shelbi_app::settings::machine_form::Focus::Submit {
                break;
            }
        }
        press(&mut st, KeyCode::Enter);
        settle_machine(&mut st);
        assert!(st.settings.workspaces().machine_form().is_none(), "saved");
        assert!(home.text().contains("host: gpu.lan"), "{}", home.text());
        assert!(
            wait_until(crate::TEST_WAIT, || records.lock().unwrap().len() == 1),
            "the verified binary is recorded"
        );
        let record = records.lock().unwrap()[0].clone();
        assert_eq!((record.machine.as_str(), record.host.as_str()), ("gpu", "gpu.lan"));
        assert_eq!(record.cli.path, "/home/me/.shelbi/bin/shelbi");
    }

    #[test]
    fn a_rename_carries_its_workspaces_and_keeps_forwarding() {
        let home = PoolHome::new(true);
        let mut st = machines_state(Arc::new(FakeOps::default()));
        configure(&mut st, 1);
        // Esc first: nothing is written.
        let before = home.text();
        type_str(&mut st, "-x");
        press(&mut st, KeyCode::Esc);
        assert!(st.settings.workspaces().machine_form().is_none());
        assert_eq!(home.text(), before, "Cancel returns unchanged");
        press(&mut st, KeyCode::Enter); // the same row again
        ctrl(&mut st, 'u');
        type_str(&mut st, "gpubox");
        press(&mut st, KeyCode::Enter);
        settle_machine(&mut st);
        let after = home.text();
        assert!(after.contains("- name: gpubox") && !after.contains("name: devbox"), "{after}");
        assert!(after.contains("machine: gpubox") && !after.contains("machine: devbox"), "bravo follows: {after}");
        assert!(after.contains("forward: tcp") && after.contains("host: devbox.lan"), "unowned fields kept: {after}");
        assert_eq!(std::fs::read_to_string(home.shared.as_ref().unwrap()).unwrap(), PROJECT_HEAD);
        settle_machine_rows(&mut st, "gpubox");
        assert_eq!(
            st.settings.workspaces().state().unwrap().notice(),
            Some("Renamed devbox to gpubox; its workspace moved with it.")
        );
        let bravo = &st.settings.workspaces().state().unwrap().index().unwrap().workspaces[1];
        assert_eq!((bravo.name.as_str(), bravo.machine.as_str()), ("bravo", "gpubox"), "the rows follow too");
    }

    #[test]
    fn a_guarded_directory_change_reports_the_refusal_then_saves_once_idle() {
        let home = PoolHome::new(false);
        let ops = Arc::new(FakeOps::default());
        ops.active.lock().unwrap().insert("bravo".into(), "fix-login".into());
        let mut st = machines_state(ops.clone());
        configure(&mut st, 1);
        let before = home.text();
        press(&mut st, KeyCode::Tab); // SSH host
        press(&mut st, KeyCode::Tab); // Project directory
        assert_eq!(
            st.settings.workspaces().machine_form().unwrap().focus(),
            MachineFocus::Field(MachineField::WorkDir)
        );
        ctrl(&mut st, 'u');
        type_str(&mut st, "/srv/elsewhere");
        press(&mut st, KeyCode::Enter);
        settle_machine(&mut st);
        let form = st.settings.workspaces().machine_form().expect("the refusal keeps the draft");
        assert!(form.error().unwrap().contains("fix-login"), "{:?}", form.error());
        assert_eq!(form.text(MachineField::WorkDir), "/srv/elsewhere");
        assert_eq!(home.text(), before, "nothing orphaned, nothing written");
        // The task finishes: the same draft saves.
        ops.active.lock().unwrap().clear();
        press(&mut st, KeyCode::Enter);
        settle_machine(&mut st);
        assert!(st.settings.workspaces().machine_form().is_none());
        assert!(home.text().contains("work_dir: /srv/elsewhere"), "{}", home.text());
    }

    #[test]
    fn duplicate_and_invalid_drafts_are_refused_beside_their_field() {
        let home = PoolHome::new(false);
        let mut st = machines_state(Arc::new(FakeOps::default()));
        let before = home.text();
        type_key(&mut st, 'm');
        type_str(&mut st, "HUB");
        press(&mut st, KeyCode::Tab);
        type_str(&mut st, "x.lan");
        press(&mut st, KeyCode::Tab);
        type_str(&mut st, "/srv/p");
        press(&mut st, KeyCode::Enter);
        settle_machine(&mut st);
        let form = st.settings.workspaces().machine_form().unwrap();
        assert!(form.field_error(MachineField::Name).unwrap().contains("already exists"), "{:?}", form.field_error(MachineField::Name));
        // A remote `~` must be written out in full, on the remote.
        ctrl(&mut st, 'u');
        type_str(&mut st, "gpu");
        press(&mut st, KeyCode::Tab);
        press(&mut st, KeyCode::Tab);
        ctrl(&mut st, 'u');
        type_str(&mut st, "~/proj");
        press(&mut st, KeyCode::Enter);
        settle_machine(&mut st);
        let form = st.settings.workspaces().machine_form().unwrap();
        assert!(form.field_error(MachineField::WorkDir).unwrap().contains("home directory out in full"), "{:?}", form.field_error(MachineField::WorkDir));
        assert_eq!(home.text(), before, "nothing written");
    }

    #[test]
    fn configuring_the_local_machine_expands_its_home_directory() {
        let home = PoolHome::new(false);
        let mut st = machines_state(Arc::new(FakeOps::default()));
        configure(&mut st, 0);
        assert!(!st.settings.workspaces().machine_form().unwrap().remote());
        press(&mut st, KeyCode::Tab); // Project directory: no SSH host here
        ctrl(&mut st, 'u');
        type_str(&mut st, "~/proj-elsewhere");
        press(&mut st, KeyCode::Enter);
        settle_machine(&mut st);
        assert!(st.settings.workspaces().machine_form().is_none());
        let after = home.text();
        let expanded = format!("{}proj-elsewhere", std::path::MAIN_SEPARATOR);
        assert!(after.contains(&expanded) && !after.contains("~/proj-elsewhere"), "{after}");
        assert!(after.contains("kind: local"), "{after}");
    }

    #[test]
    fn a_machine_save_still_running_at_a_project_switch_lands_without_touching_the_new_project() {
        let _home = PoolHome::new(false);
        let gate = Arc::new((Mutex::new(false), std::sync::Condvar::new()));
        let mut st = machines_state(Arc::new(FakeOps::default()));
        let g = gate.clone();
        let mut service = settings::unavailable_machine_service();
        service.add = Arc::new(move |_, fields| {
            let (open, cv) = &*g;
            let mut open = open.lock().unwrap();
            while !*open {
                open = cv.wait(open).unwrap();
            }
            Ok(shelbi_core::pool::MachineChange {
                machine: shelbi_core::Machine {
                    name: fields.name.clone(),
                    kind: fields.kind,
                    work_dir: PathBuf::from("/srv/p"),
                    host: None,
                    tags: Vec::new(),
                    forward: None,
                },
                previous_name: None,
                workspaces: Vec::new(),
            })
        });
        st.machine_service = service;
        type_key(&mut st, 'm');
        type_str(&mut st, "gpu");
        press(&mut st, KeyCode::Enter);
        assert!(st.settings.workspaces().machine_form().unwrap().saving());
        st.switch_project("beta");
        assert!(st.settings.workspaces().machine_form().is_none(), "the draft goes with the project");
        let refreshes = st.refresh_requests.get();
        {
            let (open, cv) = &*gate;
            *open.lock().unwrap() = true;
            cv.notify_all();
        }
        assert!(
            wait_until(crate::TEST_WAIT, || {
                st.poll_settings();
                st.settings.dropped() > 0
            }),
            "the old project's result lands and is dropped"
        );
        assert_eq!(st.refresh_requests.get(), refreshes, "beta isn't refreshed for proj's change");
        assert!(st.settings.workspaces().machine_form().is_none());
    }

    #[test]
    fn the_tui_has_no_whole_project_serializer_for_the_pool() {
        // The pool is written only by `pool_admin` (comment-preserving,
        // conflict-checked): no TUI settings code serializes a project.
        for (name, src) in [
            ("settings.rs", include_str!("settings.rs")),
            ("settings/workspaces.rs", include_str!("settings/workspaces.rs")),
        ] {
            for banned in ["save_project", "write_project", "yaml_serde::to_string", "to_yaml_string", "fs::write("] {
                let hits: Vec<&str> = src
                    .lines()
                    .filter(|l| l.contains(banned) && !l.trim_start().starts_with("//"))
                    .collect();
                assert!(hits.is_empty(), "{name} uses {banned}: {hits:?}");
            }
        }
    }

    // --- Changelog (changelog-tui) -------------------------------------------

    /// The shipped nav with the sample changelog read in, on the Changelog
    /// page with the keys in the main area.
    fn changelog_state() -> ShellState {
        let mut st = smoke_state();
        // Run effects for real (the smoke state only records them).
        st.effect_tap = None;
        st.client.set_sidebar_width(shelbi_app::nav::DEFAULT_SIDEBAR_WIDTH);
        st.changelog
            .set_data(changelog::tests::data(changelog::tests::sample()));
        st.show(RowTarget::Native(View::Changelog));
        st
    }

    fn sample_issue(id: &str, title: &str) -> shelbi_state::IssueFile {
        let ts = chrono::Utc::now();
        shelbi_state::IssueFile {
            task: shelbi_core::Issue {
                id: id.into(),
                title: title.into(),
                column: shelbi_core::Column::done(),
                priority: 2,
                assigned_to: None,
                workflow: None,
                branch: None,
                pr: None,
                depends_on: Vec::new(),
                prefers_machine: None,
                zen: None,
                launch: None,
                created_at: ts,
                updated_at: ts,
                params: Default::default(),
            },
            body: "Match the desktop's settings.".into(),
            tracker_assignees: Vec::new(),
            home: shelbi_state::IssueHome::Local,
        }
    }

    #[test]
    fn changelog_takes_activitys_place_in_the_sidebar_and_draws_the_blog() {
        let mut st = changelog_state();
        let nav: Vec<&str> = st
            .sidebar_model
            .as_ref()
            .unwrap()
            .nav
            .iter()
            .map(|n| n.label.as_str())
            .collect();
        assert!(nav.contains(&"Changelog") && !nav.contains(&"Activity"), "{nav:?}");
        assert!(matches!(st.main_view, MainView::Native(View::Changelog)));

        let mut term = Terminal::new(ratatui::backend::TestBackend::new(160, 45)).unwrap();
        draw_frame(&mut term, &mut st).unwrap();
        let screen = screen_text(&term);
        assert!(screen.contains("4 entries"), "{screen}");
        assert!(screen.contains("Settings polish pass") && screen.contains("October 28, 2026"));
        assert!(screen.contains("⧉ tui-settings-polish") && screen.contains("↗ #1942"));
        assert!(!screen.contains("Activity"), "Activity isn't in the sidebar:\n{screen}");

        // Activity still opens, from the palette's command.
        st.dispatch_effect(Effect::ShowView(View::Activity));
        assert!(matches!(st.main_view, MainView::Native(View::Activity)));
        st.dispatch_effect(Effect::ShowView(View::Changelog));
        assert!(matches!(st.main_view, MainView::Native(View::Changelog)));
    }

    #[test]
    fn changelog_keys_reach_the_page_and_its_search_types() {
        let mut st = changelog_state();
        let mut term = Terminal::new(ratatui::backend::TestBackend::new(100, 30)).unwrap();
        draw_frame(&mut term, &mut st).unwrap();
        type_key(&mut st, 'n');
        draw_frame(&mut term, &mut st).unwrap();
        let (x, y) = find_on_screen(&term, "Contact Us feedback dialog").unwrap();
        assert_eq!(term.backend().buffer()[(x, y)].bg, palette().selection, "n focused the next entry");

        // `/` searches; `q` types into it rather than quitting.
        type_key(&mut st, '/');
        for c in "faster q".chars() {
            type_key(&mut st, c);
        }
        assert!(!st.should_quit);
        assert_eq!(st.changelog.model().query(), "faster q");
        press(&mut st, KeyCode::Backspace);
        press(&mut st, KeyCode::Backspace);
        press(&mut st, KeyCode::Enter);
        assert!(!st.changelog.searching());
        draw_frame(&mut term, &mut st).unwrap();
        let screen = screen_text(&term);
        assert!(screen.contains("1 of 4") && screen.contains("Faster board"), "{screen}");
        assert!(!screen.contains("Settings polish pass"), "{screen}");
        // A paste goes into the search while it types.
        type_key(&mut st, '/');
        st.handle_event(Event::Paste(" board".into()));
        assert_eq!(st.changelog.model().query(), "faster board");
    }

    #[test]
    fn a_changelog_file_opens_or_says_why_it_doesnt() {
        let mut st = changelog_state();
        let opening = Opening::Reveal("/h/changelog/assets/e/setup.sh".into());
        st.apply_changelog_step(changelog::Step::OpenFile(opening.clone()));
        assert_eq!(st.opened_files, [opening]);
        assert_eq!(st.opened_urls, [""; 0]);
        st.apply_changelog_step(changelog::Step::Say("The file is missing".into()));
        assert_eq!(st.status.as_deref(), Some("The file is missing"));
        assert_eq!(st.opened_files.len(), 1);
    }

    #[test]
    fn changelog_links_open_the_issue_in_shelbi_and_prs_in_the_browser() {
        let mut st = changelog_state();
        st.kanban.tasks = vec![sample_issue("tui-settings-polish", "TUI settings polish")];
        let mut term = Terminal::new(ratatui::backend::TestBackend::new(100, 30)).unwrap();
        draw_frame(&mut term, &mut st).unwrap();

        // The keyboard: Tab to the issue chip, Enter opens its detail.
        press(&mut st, KeyCode::Tab);
        press(&mut st, KeyCode::Enter);
        match &st.overlay {
            Some(ActiveOverlay::TaskDescription { task, .. }) => {
                assert_eq!(task.task.title, "TUI settings polish")
            }
            _ => panic!("an issue link opens the task-detail popover"),
        }
        press(&mut st, KeyCode::Esc);
        assert!(st.overlay.is_none());

        // The mouse: a click on the PR chip opens the browser.
        draw_frame(&mut term, &mut st).unwrap();
        let (x, y) = find_on_screen(&term, "#1942").unwrap();
        st.handle_event(Event::Mouse(left_click(x, y)));
        assert_eq!(st.opened_urls, ["https://github.com/jlong/shelbi/pull/1942"]);
    }

    #[test]
    fn an_issue_off_the_board_opens_when_its_read_lands() {
        let mut st = changelog_state();
        let (tx, rx) = std::sync::mpsc::channel();
        st.changelog_issue_rx = Some(rx);
        st.issue_read_from = Some(st.main_view_key());
        assert!(!st.poll_changelog(), "nothing yet");
        tx.send(Ok(sample_issue("tui-about", "About Shelbi"))).unwrap();
        assert!(st.poll_changelog());
        assert!(matches!(st.overlay, Some(ActiveOverlay::TaskDescription { .. })));

        // A read that fails says why; one that lands after the user moved on
        // opens nothing.
        st.overlay = None;
        let (tx, rx) = std::sync::mpsc::channel();
        st.changelog_issue_rx = Some(rx);
        tx.send(Err("no issue gone-1".into())).unwrap();
        assert!(st.poll_changelog());
        assert_eq!(st.status.as_deref(), Some("no issue gone-1"));
        let (tx, rx) = std::sync::mpsc::channel();
        st.changelog_issue_rx = Some(rx);
        st.issue_read_from = Some(st.main_view_key());
        st.show(RowTarget::Native(View::Issues));
        tx.send(Ok(sample_issue("tui-about", "About Shelbi"))).unwrap();
        assert!(st.poll_changelog());
        assert!(st.overlay.is_none());
    }

    #[test]
    fn the_panels_branch_rows_copy_and_the_workspace_pr_row_opens() {
        let mut st = test_state();
        let url = "https://github.com/o/r/pull/1234";
        let mut task = sample_issue("t-1", "Cold-start cache");
        task.task.branch = Some("jlong/t-1".into());
        task.task.pr = Some(shelbi_core::IssuePr::new(1234, Some(url.into())));
        st.build_workspace_interface(WorkspaceOpenParams {
            workspace: "alpha".into(),
            remote_address: None,
            worktree: "/wt/alpha".into(),
            editor_name: "Vim".into(),
            apps: Default::default(),
            task: Some(Box::new(task.clone())),
            branch: Some("detached-worktree".into()),
        });
        // The task's branch wins over the worktree's.
        st.apply_workspace_action(WorkspaceAction::CopyBranch);
        assert_eq!(st.copied, ["jlong/t-1"]);
        assert_eq!(
            st.toast.current(Instant::now()).map(|t| t.text.clone()).as_deref(),
            Some("Copied jlong/t-1")
        );
        st.apply_workspace_action(WorkspaceAction::OpenPr);
        assert_eq!(st.opened_urls, [url]);

        // A task naming no branch falls back to the worktree's.
        let mut no_branch = task.clone();
        no_branch.task.branch = None;
        st.build_workspace_interface(WorkspaceOpenParams {
            workspace: "alpha".into(),
            remote_address: None,
            worktree: "/wt/alpha".into(),
            editor_name: "Vim".into(),
            apps: Default::default(),
            task: Some(Box::new(no_branch)),
            branch: Some("worktree-branch".into()),
        });
        st.apply_workspace_action(WorkspaceAction::CopyBranch);
        assert_eq!(st.copied, ["jlong/t-1", "worktree-branch"]);

        // The Review panel's branch row copies the same way.
        st.review = Some(ReviewInterface::new(
            "proj",
            st.connector.clone(),
            "t-1",
            "review-1",
            "/wt",
            "Vim",
            true,
            Some(task),
        ));
        st.apply_review_action(ReviewAction::CopyBranch);
        assert_eq!(st.copied, ["jlong/t-1", "worktree-branch", "jlong/t-1"]);
    }

    #[test]
    fn p_on_the_board_popover_reaches_the_browser() {
        let mut st = changelog_state();
        let url = "https://github.com/o/r/pull/2137";
        let mut issue = sample_issue("t", "T");
        issue.task.pr = Some(shelbi_core::IssuePr::new(2137, Some(url.into())));
        st.kanban.tasks = vec![issue];
        st.kanban.popover = Some(crate::kanban::TaskPopover {
            task_id: "t".into(),
            scroll: 0,
            pr_row: None,
        });
        st.handle_issues_key(KeyEvent::new(KeyCode::Char('p'), KeyModifiers::NONE));
        assert_eq!(st.opened_urls, [url]);
    }

    #[test]
    fn p_on_the_review_description_popover_reaches_the_browser() {
        let mut st = changelog_state();
        let url = "https://github.com/o/r/pull/2137";
        let mut issue = sample_issue("t", "T");
        issue.task.pr = Some(shelbi_core::IssuePr::new(2137, Some(url.into())));
        st.overlay = Some(ActiveOverlay::TaskDescription {
            task: Box::new(issue),
            scroll: 0,
            keymaps: Box::new(st.keymaps.clone()),
            style: DisplayStyle::Mac,
        });
        st.handle_event(Event::Key(KeyEvent::new(KeyCode::Char('p'), KeyModifiers::NONE)));
        assert_eq!(st.opened_urls, [url]);
    }

    /// Type `query` into the open palette and wait for its issue and
    /// Changelog search to land (it runs on the palette's worker).
    fn search_palette(st: &mut ShellState, query: &str) {
        for c in query.chars() {
            press(st, KeyCode::Char(c));
        }
        assert!(
            wait_until(crate::TEST_WAIT, || {
                st.poll_palette_search();
                matches!(&st.overlay, Some(ActiveOverlay::Palette(p)) if !p.inner().search_pending())
            }),
            "the search lands"
        );
    }

    #[test]
    fn the_palette_finds_an_issue_and_opens_its_detail() {
        let mut st = changelog_state();
        st.show(RowTarget::Native(View::Issues));
        st.kanban.tasks = vec![sample_issue("tui-settings-polish", "TUI settings polish")];
        st.open_palette();
        search_palette(&mut st, "polish");
        let Some(ActiveOverlay::Palette(p)) = &st.overlay else {
            panic!("the palette is open");
        };
        let counts: Vec<(&str, usize)> = p.inner().chips().iter().map(|c| (c.label, c.count)).collect();
        assert_eq!(
            counts,
            [("All", 2), ("Issues", 1), ("Documentation", 0), ("Changelog Entries", 1), ("Commands", 0)],
            "the issue and the sample's Settings polish pass entry"
        );
        press(&mut st, KeyCode::Enter);
        let Some(ActiveOverlay::TaskDescription { task, .. }) = &st.overlay else {
            panic!("Enter on the issue opens its detail");
        };
        assert_eq!(task.task.id, "tui-settings-polish");
        assert!(matches!(st.main_view, MainView::Native(View::Issues)), "over the view it was opened from");
    }

    #[test]
    fn the_palette_finds_a_changelog_entry_and_opens_the_page_at_it() {
        let mut st = changelog_state();
        st.show(RowTarget::Native(View::Issues));
        st.open_palette();
        search_palette(&mut st, "faster board");
        // Under the Changelog Entries filter (Tab three times: Issues, Documentation,
        // Changelog Entries), Enter opens it.
        press(&mut st, KeyCode::Tab);
        press(&mut st, KeyCode::Tab);
        press(&mut st, KeyCode::Tab);
        press(&mut st, KeyCode::Enter);
        assert!(st.overlay.is_none());
        assert!(matches!(st.main_view, MainView::Native(View::Changelog)));
        let mut term = Terminal::new(ratatui::backend::TestBackend::new(120, 30)).unwrap();
        draw_frame(&mut term, &mut st).unwrap();
        assert_eq!(st.changelog.selected_entry(), Some("2026-10-26-150000-faster-board"));
        assert!(st.changelog.scroll() > 0, "scrolled down to the oldest entry");
        assert!(find_on_screen(&term, "Faster board").is_some());
    }

    #[test]
    fn a_changed_changelog_folds_in_without_a_restart() {
        // The changelog refresher hands over a read only when the directory's
        // stamp moved; the tick folds it into the page.
        let reads = Arc::new(Mutex::new(vec![
            changelog::tests::data(changelog::tests::sample()),
        ]));
        let factory: WorkersFactory = Arc::new(move |_project: &str| {
            let reads = reads.clone();
            let (_ctx, change_rx) = std::sync::mpsc::channel();
            let (_ltx, layout_rx) = std::sync::mpsc::channel();
            ProjectWorkers {
                refresher: refresh::spawn(|_g| ShellSnapshot {
                    sidebar: None,
                    board: None,
                    activity: None,
                    machines: None,
                    jobs: None,
                    reminders: None,
                }),
                activity_refresher: refresh::spawn(|_g| ActivityData::tagged_for_test("x")),
                closed_refresher: refresh::spawn(|_g| Err("unread".to_string())),
                // Inline: each request reads before it returns, so the test
                // sets up exactly the queue it means to (no thread to wait on).
                changelog_refresher: shelbi_app::refresh::inline_worker(move |_g| {
                    reads.lock().unwrap().pop()
                }),
                change_rx,
                connected: Arc::new(AtomicBool::new(true)),
                layout_rx,
                _changes: None,
                _layout_sub: None,
            }
        });
        let mut st = test_state();
        st.make_workers = factory;
        st.start_project_workers();
        assert!(st.changelog.model().is_loading());
        // A second read before the tick folds anything in: it finds the
        // changelog unchanged, and must not hide the first read's change.
        st.request_refresh();
        st.poll_changelog();
        assert!(!st.changelog.model().is_loading(), "the first read lands");
        assert_eq!(st.changelog.model().total(), 4);
        // Unchanged since: the next reads hand over nothing, and the page
        // keeps what it has.
        st.request_refresh();
        st.poll_changelog();
        assert_eq!(st.changelog.model().total(), 4);
    }

}
