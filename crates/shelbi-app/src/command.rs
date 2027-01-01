//! The command registry.
//!
//! This replaces the palette's string-prefix dispatch — a convention where
//! an [`shelbi_palette::Entry`]'s `id` was a `namespace:payload` string
//! matched with `strip_prefix` — with a real registry of typed commands.
//!
//! Each [`Command`] has:
//! - a stable **id** (kept byte-for-byte compatible with the old palette id
//!   scheme, so the tmux palette can be driven from the registry without a
//!   migration),
//! - a **title** shown to the user,
//! - **typed arguments** carried in its [`CommandKind`] rather than packed
//!   into a string,
//! - an **availability** check against the current [`CommandModel`], and
//! - an **[`Effect`]** it produces when invoked, which the host runs
//!   through the [`Executor`](crate::exec::Executor) seam.
//!
//! The registry is enumerated from a [`CommandModel`] snapshot the caller
//! builds from live state (its sidebar rows, Zen state, project list, and
//! on-disk edit targets). [`CommandRegistry::entries`] turns the available
//! commands into palette entries; [`CommandRegistry::resolve`] turns an id
//! back into a [`Command`]. Both are what let the existing palette read the
//! registry instead of its own hand-rolled table.

use shelbi_palette::{Decoration, DecorationColor, Entry, EntryKind};

use crate::exec::{EditTarget, Effect, Mutation};
use crate::launch::shell::ShellPlace;
use crate::nav::View;
use crate::panes::PaneCommand;

/// The id prefix of Open shell in current workspace: the workspace's name
/// follows it.
const OPEN_SHELL_WORKSPACE: &str = "action:open-shell-workspace:";

/// The id prefix of Switch Provider for the shown worker session: the
/// session's workspace follows it.
const SWITCH_SESSION: &str = "action:switch-session:";

/// The id of Switch Machine…, which opens the machine switcher.
pub const SWITCH_MACHINE: &str = "action:switch-machine";

/// The id of Simulators…, which lists this machine's simulators.
pub const SIMULATORS: &str = "action:simulators";

/// The id of Print… (`Print Document…`, `Print Issue…`, ...), which prints
/// what the focused pane shows.
pub const PRINT: &str = "action:print";

/// What a command does, with its typed arguments inline. The project a
/// command acts on is contextual (the client's current project) and is
/// supplied to [`Command::effect`] rather than stored per command, except
/// for [`CommandKind::SwitchProject`], whose target is a *different*
/// project.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommandKind {
    /// Show a native or session view in the main area.
    ShowView(View),
    /// Focus a workspace, launching its pane lazily if needed.
    FocusWorkspace { workspace: String },
    /// Load a task into a review slot and show it.
    LoadReview { task_id: String },
    /// Toggle Zen Mode for the current project.
    ToggleZen,
    /// Open the per-project error log.
    OpenErrorLog,
    /// Open Settings (the desktop app's ⌘,; the TUI's sidebar `,`).
    OpenSettings,
    /// Send Feedback: open Contact Us (the sidebar footer's megaphone in
    /// both clients; the desktop's Help ▸ Send Feedback…).
    SendFeedback,
    /// Show About Shelbi (the desktop's About window, the TUI's overlay).
    OpenAbout,
    /// Show Acknowledgements, the bundled software and its licenses (About's
    /// Acknowledgements link; the desktop's window, the TUI's full-screen
    /// view).
    OpenAcknowledgements,
    /// Change Theme…: Settings ▸ General's theme list (the TUI) or gallery
    /// (the desktop), where moving through the themes previews each live.
    ChangeTheme,
    /// Switch to another project.
    SwitchProject { project: String },
    /// Begin the add-project flow.
    AddProject,
    /// Open the Connect to Remote Session dialog. Offered only by a client
    /// that has the dialog ([`CommandModel::remote_connect`]).
    ConnectRemote,
    /// Show the launch screen: the projects on this machine and the recent
    /// remote sessions. Offered only by a client that has the screen
    /// ([`CommandModel::launch_screen`]).
    ShowLaunchScreen,
    /// Open another window, on the client's launch screen (the desktop's New
    /// tab). Offered only by a client that has windows to open
    /// ([`CommandModel::multi_window`]), with or without a project.
    NewWindow,
    /// Open the window's machine switcher, the menu of machines at the tab
    /// bar's left (the desktop's View ▸ Switch Machine…, ⇧⌘M). Offered only
    /// while the client switches a window between machines
    /// ([`CommandModel::switch_machine`]): the TUI is one machine per
    /// terminal, so it never lists it.
    SwitchMachine,
    /// List the simulators Shelbi runs on this machine, with their state, to
    /// open one in a pane (the desktop) or stop it (both).
    ListSimulators,
    /// Print what the focused pane shows (a document, an issue, a result, a
    /// Changelog entry) through the system print dialog. Offered only while
    /// something printable is focused ([`CommandModel::print`]), which only
    /// a client that prints sets: the TUI never lists it.
    Print,
    /// Open this remote window's project in its terminal view: the far
    /// machine's TUI over `ssh -t`, the window a host on another version
    /// opens. Offered only in a native remote window
    /// ([`CommandModel::remote_host`]), so that view stays reachable.
    OpenTerminalView,
    /// Open a login shell in a tab of its own: in the home folder, the
    /// current project's root, or a workspace's worktree
    /// (`desktop-palette-open-shell`). Offered only by a client that draws
    /// shell tabs ([`CommandModel::shell_tabs`]).
    OpenShell { place: ShellPlace },
    /// A split-pane command on the shown tab (Split Right, Close Pane,
    /// Focus Pane Left ...; `Plans/split-panes.md` 3.1). Listed by the tab's
    /// [`CommandModel::panes`], each by its own rule
    /// ([`PaneCommand::listed`]).
    Pane(PaneCommand),
    /// Detach this client (leave Shelbi running in the background).
    Detach,
    /// Detach every other client attached to this session.
    DetachOtherClients,
    /// Quit the current project.
    QuitProject,
    /// Close every other open project, keeping the current one (the
    /// palette's "Close All Other Projects", a tab's context menu). Listed
    /// only while another project is open
    /// ([`CommandModel::open_others`]).
    CloseOtherProjects,
    /// Quit Shelbi entirely.
    QuitShelbi,
    /// Open an editable config/instructions target.
    OpenEditor { target: EditTarget },
    /// Open an issue's detail, as clicking its card on the board does (the
    /// palette's issue search results; never listed, only resolved from its
    /// id).
    OpenIssue { id: String },
    /// Show the Changelog scrolled to one entry (the palette's Changelog
    /// search results; never listed, only resolved from its id).
    OpenChangelogEntry { id: String },
    /// Show the Documentation with one document open (the palette's docs search
    /// results, and a `docs:Plans/foo.md` link in a task body; never listed,
    /// only resolved from its path).
    OpenDoc { path: String },
    // ---- issue mutations (the generic set; not surfaced in the tmux
    // palette today, carried here so the single-process TUI / desktop app
    // bind them from one definition) ------------------------------------
    MoveIssue { id: String, to_status: String },
    StartIssue { id: String },
    AssignIssue { id: String, workspace: String },
    ApproveReview { id: String },
    RejectReview { id: String, reason: String },
    EditIssue { id: String },
    /// Create an issue (the New task dialog's Create Task): the fields of
    /// [`Mutation::AddIssue`]. Never listed in the palette.
    AddIssue {
        title: String,
        body: Option<String>,
        workflow: Option<String>,
        status: Option<String>,
        top: bool,
        /// The board rule a tracker issue is created under and the values
        /// picked for it (the dialog's Board rule picker); empty for the
        /// default rule.
        rule_ask: shelbi_proto::control::RuleAsk,
    },
    /// Open the New task dialog (the palette's New Issue, the board's `n`
    /// and its New issue button).
    NewIssue,
    /// Connect the project to an issue tracker: the desktop's guided flow
    /// (the Issues header's ⋮ menu, [`crate::tracker_connect::flow`]); the
    /// TUI opens Settings ▸ Issues.
    ConnectTracker,
    /// Switch the orchestrator's provider (harness) and model: the
    /// Orchestrator view's Switch provider panel, opened over it
    /// ([`crate::orchestrator_switch`]). Surfaced by typing.
    SwitchOrchestrator,
    /// Switch the provider of the worker session the main area shows (a
    /// workspace's agent, a review's Review agent): that session's Switch
    /// provider panel, as its chip opens it. Offered only while one shows
    /// ([`CommandModel::switch_session`]); the host builds the panel's
    /// target from the session it shows in `workspace`.
    SwitchSession { workspace: String },
    /// Reorder an issue within its column: land it at absolute slot
    /// `position` (0 is the top) of the column's priority order. The board
    /// computes the slot from the unfiltered column
    /// ([`crate::board::reorder_slot`]).
    PrioritizeIssue { id: String, position: u32 },
    /// Move an issue to another configured workflow (the task pane's
    /// Workflow property). The daemon validates the name; the client offers
    /// only workflows that declare the issue's status
    /// ([`crate::task_properties::workflow_choices`]).
    SetIssueWorkflow { id: String, workflow: String },
    /// Delete an issue, as `shelbi issue rm` does (the desktop task pane's
    /// More ▸ Delete issue…, after its confirm). On a tracker that can't
    /// delete it closes or cancels the issue instead
    /// ([`crate::issue_delete::DeleteEffect`]). Never listed in the palette.
    DeleteIssue { id: String },
    /// Move an issue between the project's tracker and Shelbi's own board,
    /// as `shelbi issue track` / `untrack` do (the card menu's and issue
    /// pane's Move to Linear / Make local, [`crate::issue_home`]). Never
    /// listed in the palette.
    MoveIssueHome { id: String, to: crate::issue_home::IssueHomeTarget },
}

/// A registry command: metadata + typed arguments. Built by the registry
/// from a [`CommandModel`]; convertible to a palette [`Entry`] and back via
/// its [`id`](Command::id).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Command {
    id: String,
    title: String,
    kind: CommandKind,
    entry_kind: EntryKind,
    decoration: Option<Decoration>,
    subtitle: Option<String>,
    shortcut: Option<String>,
    hidden_until_query: bool,
}

impl Command {
    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn title(&self) -> &str {
        &self.title
    }

    pub fn kind(&self) -> &CommandKind {
        &self.kind
    }

    pub fn hidden_until_query(&self) -> bool {
        self.hidden_until_query
    }

    /// True when invoking this command yields a daemon-routable
    /// [`Effect::Mutate`] — the subset `rt-mutations-daemon` will route to
    /// the daemon.
    pub fn is_mutating(&self) -> bool {
        matches!(
            self.kind,
            CommandKind::ToggleZen
                | CommandKind::AddProject
                | CommandKind::MoveIssue { .. }
                | CommandKind::StartIssue { .. }
                | CommandKind::AssignIssue { .. }
                | CommandKind::ApproveReview { .. }
                | CommandKind::RejectReview { .. }
                | CommandKind::EditIssue { .. }
                | CommandKind::AddIssue { .. }
                | CommandKind::PrioritizeIssue { .. }
                | CommandKind::SetIssueWorkflow { .. }
                | CommandKind::DeleteIssue { .. }
                | CommandKind::MoveIssueHome { .. }
        )
    }

    /// Build the [`Effect`] this command produces. `project` is the
    /// client's current project; it is ignored for
    /// [`CommandKind::SwitchProject`], which carries its own target.
    ///
    /// Commands that need the host to collect input first
    /// ([`CommandKind::AddProject`], [`CommandKind::RejectReview`]) produce
    /// a placeholder-free effect only when the registry already has the
    /// input; `AddProject` yields [`Effect::AddProject`] (the host runs the
    /// form, then issues [`Mutation::AddProject`]).
    pub fn effect(&self, project: &str) -> Effect {
        self.kind.effect_with_project(project)
    }
}

impl CommandKind {
    /// Build the [`Effect`] for this kind, binding `project` where the
    /// effect needs the current project. This is the half of dispatch a
    /// host reaches after [`CommandKind::from_id`] has recovered the typed
    /// command from an entry id.
    pub fn effect_with_project(&self, project: &str) -> Effect {
        let p = || project.to_string();
        match self {
            CommandKind::ShowView(v) => Effect::ShowView(v.clone()),
            CommandKind::FocusWorkspace { workspace } => Effect::FocusWorkspace {
                project: p(),
                workspace: workspace.clone(),
            },
            CommandKind::LoadReview { task_id } => Effect::LoadReview {
                project: p(),
                task_id: task_id.clone(),
            },
            CommandKind::ToggleZen => Effect::Mutate(Mutation::ToggleZen { project: p() }),
            CommandKind::OpenErrorLog => Effect::OpenErrorLog { project: p() },
            CommandKind::OpenSettings => Effect::OpenSettings,
            CommandKind::SendFeedback => Effect::SendFeedback,
            CommandKind::OpenAbout => Effect::OpenAbout,
            CommandKind::OpenAcknowledgements => Effect::OpenAcknowledgements,
            CommandKind::ChangeTheme => Effect::ChangeTheme,
            CommandKind::SwitchProject { project } => Effect::SwitchProject {
                project: project.clone(),
            },
            CommandKind::AddProject => Effect::AddProject,
            CommandKind::ConnectRemote => Effect::ConnectRemote,
            CommandKind::ShowLaunchScreen => Effect::ShowLaunchScreen,
            CommandKind::NewWindow => Effect::NewWindow { project: p() },
            CommandKind::SwitchMachine => Effect::SwitchMachine,
            CommandKind::ListSimulators => Effect::ListSimulators,
            CommandKind::Print => Effect::Print,
            CommandKind::OpenTerminalView => Effect::OpenTerminalView { project: p() },
            CommandKind::OpenShell { place } => Effect::OpenShell {
                project: p(),
                place: place.clone(),
            },
            CommandKind::Pane(command) => Effect::Pane(*command),
            CommandKind::Detach => Effect::Detach,
            CommandKind::DetachOtherClients => Effect::DetachOtherClients,
            CommandKind::QuitProject => Effect::QuitProject { project: p() },
            CommandKind::CloseOtherProjects => Effect::CloseOtherProjects { keep: p() },
            CommandKind::QuitShelbi => Effect::QuitShelbi,
            CommandKind::OpenEditor { target } => Effect::OpenEditor {
                target: target.clone(),
            },
            CommandKind::OpenIssue { id } => Effect::OpenIssue {
                project: p(),
                id: id.clone(),
            },
            CommandKind::OpenChangelogEntry { id } => Effect::OpenChangelogEntry {
                project: p(),
                id: id.clone(),
            },
            CommandKind::OpenDoc { path } => Effect::OpenDoc {
                project: p(),
                path: path.clone(),
            },
            CommandKind::MoveIssue { id, to_status } => Effect::Mutate(Mutation::MoveIssue {
                project: p(),
                id: id.clone(),
                to_status: to_status.clone(),
            }),
            CommandKind::StartIssue { id } => Effect::Mutate(Mutation::StartIssue {
                project: p(),
                id: id.clone(),
            }),
            CommandKind::AssignIssue { id, workspace } => Effect::Mutate(Mutation::AssignIssue {
                project: p(),
                id: id.clone(),
                workspace: workspace.clone(),
            }),
            CommandKind::ApproveReview { id } => Effect::Mutate(Mutation::ApproveReview {
                project: p(),
                id: id.clone(),
            }),
            CommandKind::RejectReview { id, reason } => Effect::Mutate(Mutation::RejectReview {
                project: p(),
                id: id.clone(),
                reason: reason.clone(),
            }),
            CommandKind::EditIssue { id } => Effect::Mutate(Mutation::EditIssue {
                project: p(),
                id: id.clone(),
                title: None,
                body: None,
                workflow: None,
                expect_title: None,
                expect_body: None,
            }),
            CommandKind::AddIssue {
                title,
                body,
                workflow,
                status,
                top,
                rule_ask,
            } => Effect::Mutate(Mutation::AddIssue {
                project: p(),
                title: title.clone(),
                body: body.clone(),
                workflow: workflow.clone(),
                status: status.clone(),
                top: *top,
                rule_ask: rule_ask.clone(),
            }),
            CommandKind::NewIssue => Effect::NewIssue { project: p() },
            CommandKind::ConnectTracker => Effect::ConnectTracker { project: p() },
            CommandKind::SwitchOrchestrator => Effect::SwitchOrchestrator { project: p() },
            CommandKind::SwitchSession { workspace } => Effect::SwitchSession {
                project: p(),
                workspace: workspace.clone(),
            },
            CommandKind::PrioritizeIssue { id, position } => {
                Effect::Mutate(Mutation::PrioritizeIssue {
                    project: p(),
                    id: id.clone(),
                    position: *position,
                })
            }
            CommandKind::SetIssueWorkflow { id, workflow } => Effect::Mutate(Mutation::EditIssue {
                project: p(),
                id: id.clone(),
                title: None,
                body: None,
                workflow: Some(workflow.clone()),
                expect_title: None,
                expect_body: None,
            }),
            CommandKind::DeleteIssue { id } => Effect::Mutate(Mutation::DeleteIssue {
                project: p(),
                id: id.clone(),
            }),
            CommandKind::MoveIssueHome { id, to } => Effect::Mutate(Mutation::MoveIssueHome {
                project: p(),
                id: id.clone(),
                to: *to,
            }),
        }
    }
}

impl Command {
    /// Convert to a palette [`Entry`]. The entry's `label` is the title;
    /// the fuzzy matcher runs over it.
    pub fn to_entry(&self) -> Entry {
        Entry {
            id: self.id.clone(),
            label: self.title.clone(),
            kind: self.entry_kind,
            subtitle: self.subtitle.clone(),
            shortcut: self.shortcut.clone(),
            decoration: self.decoration.clone(),
            hidden_until_query: self.hidden_until_query,
        }
    }
}

// ---------------------------------------------------------------------------
// The model the registry enumerates against.
// ---------------------------------------------------------------------------

/// A nav view (Chat / Issues / Changelog, plus the palette-only Activity and
/// Machines): the view it shows plus
/// its id, title, and decoration. `id` is kept because the historical
/// palette ids (`view:orch`, `view:tasks`, `view:activity`) are not
/// derivable from the [`View`] alone (the orchestrator "chat" is a session
/// view whose builtin name is `orch`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ViewItem {
    pub id: String,
    pub title: String,
    pub view: View,
    pub decoration: Option<Decoration>,
    /// Whether the sidebar's nav lists it (Settings ▸ Navigation). A view
    /// off the nav is still offered here, without its nav chord.
    pub in_nav: bool,
}

/// A dev workspace row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceItem {
    pub name: String,
    pub subtitle: Option<String>,
    pub decoration: Option<Decoration>,
}

/// A review task row (ready or queued).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReviewItem {
    pub task_id: String,
    pub title: String,
    pub subtitle: Option<String>,
    pub decoration: Option<Decoration>,
}

/// Another registered project (switch target).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectItem {
    pub slug: String,
    pub label: String,
}

/// An on-disk edit target that exists for this project.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct EditItem {
    #[serde(default = "crate::wire::default_edit_target")]
    pub target: EditTarget,
    #[serde(default)]
    pub title: String,
}

/// A snapshot of the state the registry enumerates commands from. The
/// caller builds this from its live view (sidebar rows, Zen state, project
/// list, edit targets). Enumeration is a pure function of this snapshot, so
/// the registry has no IO and the mapping is unit-testable.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CommandModel {
    /// The current project slug, or `None` before one is selected.
    pub project: Option<String>,
    /// Whether Zen Mode is currently on (drives the toggle's label).
    pub zen_on: bool,
    /// The Zen toggle's hotkey hint, if bound (e.g. `⌥Z`).
    pub zen_shortcut: Option<String>,
    pub views: Vec<ViewItem>,
    pub workspaces: Vec<WorkspaceItem>,
    pub reviews: Vec<ReviewItem>,
    /// Other registered projects (switch targets) — excludes the current
    /// project.
    pub other_projects: Vec<ProjectItem>,
    pub edit_targets: Vec<EditItem>,
    /// Whether any *other* client is attached to this session right now. Gates
    /// the "Detach Other Clients" command (hidden when this is the only client).
    pub other_clients_attached: bool,
    /// Whether this client opens more than one window (the desktop app).
    /// Gates "New Window": the TUI is one terminal, so it never lists it.
    pub multi_window: bool,
    /// Whether this client has the launch screen. Gates "Show Launch
    /// Screen"; a client turns it on once its screen is built.
    pub launch_screen: bool,
    /// Whether this client has the Connect to Remote Session dialog. Gates
    /// "Connect to Remote Session…"; a client turns it on once its dialog is
    /// built.
    pub remote_connect: bool,
    /// The host a remote window's project lives on (`None` on this
    /// machine). Commands such a window can't run yet stay listed, each
    /// with the reason as its subtitle ([`CommandModel::unavailable`]): a
    /// menu draws them disabled and the client refuses them with that line.
    pub remote_host: Option<String>,
    /// What that machine and this one have in common, so a command one of them
    /// lacks is disabled with the reason. `None` for a local window, and until
    /// a remote one's machine has said.
    pub remote_agreement: Option<std::sync::Arc<crate::launch::window::WindowAgreement>>,
    /// The open projects other than the current one (a desktop window's
    /// other tabs; the TUI's other open projects): what Close All Other
    /// Projects closes. Empty hides the command.
    pub open_others: Vec<ProjectItem>,
    /// Whether this client draws shell tabs (the desktop app). Gates the
    /// Open shell commands: the TUI is a terminal already.
    pub shell_tabs: bool,
    /// The other machine the client's window is on (`jlong@devbox`): its
    /// Open shell commands open there, and say so. `None` on this machine.
    pub shell_host: Option<String>,
    /// The workspace selected or shown, when its worktree is on the machine
    /// the window is on: what Open shell in current workspace opens in.
    /// `None` hides it (no workspace selected, or one whose worktree is on
    /// yet another machine).
    pub shell_workspace: Option<String>,
    /// The worker session the main area shows (a workspace's agent, a
    /// review's Review agent), when it shows one: what Switch Provider ·
    /// <workspace> (<Agent>) opens. `None` hides it (the Orchestrator view,
    /// whose switch is Switch Orchestrator Provider, or no session).
    pub switch_session: Option<SessionSwitchItem>,
    /// The tab's panes, when the client shows something that can split (a
    /// project tab, a shell tab): what the pane commands are listed by.
    /// `None` for the New tab, the chooser or a machine screen, and until a
    /// client has split panes.
    pub panes: Option<crate::panes::PaneModel>,
    /// Whether this client's window can switch machines now: the desktop's
    /// machine switcher shows (a remote is held, or a window is on one).
    /// Gates "Switch Machine…"; the TUI never sets it.
    pub switch_machine: bool,
    /// What Print would print: the document, issue, result or Changelog
    /// entry the focused pane shows (`crate::print::target`). `None` hides
    /// Print (nothing printable focused, or a client that doesn't print: the
    /// TUI never sets it).
    pub print: Option<crate::print::PrintTarget>,
    /// Print's shortcut as the client shows it (`⌘P`), when bound.
    pub print_shortcut: Option<String>,
}

/// The worker session a Switch Provider command is for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionSwitchItem {
    /// The session's workspace (a review's slot).
    pub workspace: String,
    /// The agent it runs (`developer`, `review`).
    pub agent: String,
}

impl CommandModel {
    /// Why `kind` can't run in this window, or `None` when it can: only a
    /// remote window's ([`Self::remote_host`]) refuses any
    /// ([`crate::remote_window::command_unavailable`]).
    pub fn unavailable(&self, kind: &CommandKind) -> Option<String> {
        let host = self.remote_host.as_deref()?;
        crate::remote_window::command_unavailable(kind, host, self.remote_agreement.as_deref())
    }
}

/// The one-line description shown beside a nav view in the command palette's
/// second column. Keyed off the [`View`] so the orchestrator chat, the issues
/// board, the activity log, and the machines view each read in the palette's
/// voice (the Figma design fixes the first three verbatim). Workspace and other
/// session views carry their own contextual subtitle, so they get `None` here.
fn view_description(view: &View) -> Option<&'static str> {
    match view {
        View::Session(name) if name == "orch" => {
            Some("Talk with the Orchestrator to manage Shelbi")
        }
        View::Issues => Some("Queue up and manage work for Shelbi"),
        View::Changelog => Some("See what has shipped"),
        View::Docs => Some("Read and write the project's docs"),
        View::Activity => Some("See what's happened recently"),
        View::Machines => Some("See the machines running your agents"),
        View::Jobs => Some("See the jobs Shelbi is watching"),
        View::Reminders => Some("See the reminders Shelbi will deliver"),
        View::Session(_) => None,
    }
}

/// Whether a nav view's palette entry waits for a query: left out of the
/// palette's default (empty-query) list, found by typing. Only Reminders
/// does: it is a rarely visited screen, so it doesn't crowd the default
/// list, but `rem…` finds it. Every other view is listed up front.
fn view_hidden_until_query(view: &View) -> bool {
    match view {
        View::Reminders => true,
        View::Issues
        | View::Changelog
        | View::Docs
        | View::Activity
        | View::Machines
        | View::Jobs
        | View::Session(_) => false,
    }
}

// ---------------------------------------------------------------------------
// The registry.
// ---------------------------------------------------------------------------

/// The command registry. Stateless — every method is a pure function of the
/// [`CommandModel`] passed in — so a caller can rebuild entries each frame
/// without holding registry state.
#[derive(Debug, Clone, Copy, Default)]
pub struct CommandRegistry;

impl CommandRegistry {
    pub fn new() -> Self {
        CommandRegistry
    }

    /// Every available command for `model`, in the order the palette lists
    /// them: the nav views, then the Zen toggle, then workspaces, reviews,
    /// the review decisions (approve / reject), the error-log action, Settings, Send Feedback, About, Acknowledgements, switch-project targets,
    /// add-project, the edit targets, and finally the quit actions.
    ///
    /// "Available" folds in the existence gating the palette did by
    /// construction (a workspace/review/agent/edit entry only appears when
    /// the model has it) plus the few genuine predicates (switch-project
    /// needs a target project; quit-project needs a selected project).
    pub fn commands(&self, model: &CommandModel) -> Vec<Command> {
        let mut out = Vec::new();

        // Nav views.
        for v in &model.views {
            out.push(Command {
                id: v.id.clone(),
                title: v.title.clone(),
                kind: CommandKind::ShowView(v.view.clone()),
                entry_kind: EntryKind::View,
                decoration: v.decoration.clone(),
                subtitle: view_description(&v.view).map(str::to_string),
                shortcut: None,
                hidden_until_query: view_hidden_until_query(&v.view),
            });
        }

        // Zen toggle. Label flips with current state.
        out.push(Command {
            id: "action:toggle-zen".to_string(),
            title: if model.zen_on {
                "Turn Zen Mode off".to_string()
            } else {
                "Turn Zen Mode on".to_string()
            },
            kind: CommandKind::ToggleZen,
            entry_kind: EntryKind::Action,
            decoration: None,
            subtitle: Some("Shelbi does the human parts of your workflow".to_string()),
            shortcut: model.zen_shortcut.clone(),
            hidden_until_query: false,
        });

        // Workspaces. Hidden until the user types: the default (empty-query)
        // list stays commands + projects, and a workspace only surfaces once a
        // query matches its name (e.g. `alp` → `alpha`).
        for w in &model.workspaces {
            out.push(Command {
                id: format!("workspace:{}", w.name),
                title: w.name.clone(),
                kind: CommandKind::FocusWorkspace {
                    workspace: w.name.clone(),
                },
                entry_kind: EntryKind::View,
                decoration: w.decoration.clone(),
                subtitle: w.subtitle.clone(),
                shortcut: None,
                hidden_until_query: true,
            });
        }

        // Review tasks.
        for r in &model.reviews {
            out.push(Command {
                id: format!("review:{}", r.task_id),
                title: r.title.clone(),
                kind: CommandKind::LoadReview {
                    task_id: r.task_id.clone(),
                },
                entry_kind: EntryKind::View,
                decoration: r.decoration.clone(),
                subtitle: r.subtitle.clone(),
                shortcut: None,
                hidden_until_query: false,
            });
        }

        // Review decisions, one pair per review task. Hidden until the user
        // types (the review rows above are the everyday entries): `appr` or
        // the task's title surfaces them. Approve runs straight away (it has no
        // confirmation in either client); reject needs a reason first, so the
        // registry carries an empty one and the host opens the reason prompt.
        for r in &model.reviews {
            out.push(Command {
                id: format!("action:approve-review:{}", r.task_id),
                title: format!("Approve {}", r.title),
                kind: CommandKind::ApproveReview {
                    id: r.task_id.clone(),
                },
                entry_kind: EntryKind::Action,
                decoration: None,
                subtitle: Some("Accept the review and merge it".to_string()),
                shortcut: None,
                hidden_until_query: true,
            });
            out.push(Command {
                id: format!("action:reject-review:{}", r.task_id),
                title: format!("Reject {}", r.title),
                kind: CommandKind::RejectReview {
                    id: r.task_id.clone(),
                    reason: String::new(),
                },
                entry_kind: EntryKind::Action,
                decoration: None,
                subtitle: Some("Send it back with a reason".to_string()),
                shortcut: None,
                hidden_until_query: true,
            });
        }

        // New Issue: the New task dialog, over whatever is showing. Needs a
        // project to add to.
        if model.project.is_some() {
            out.push(Command {
                id: "action:new-issue".to_string(),
                title: "New Issue".to_string(),
                kind: CommandKind::NewIssue,
                entry_kind: EntryKind::Action,
                decoration: Some(Decoration {
                    glyph: "📝".into(),
                    color: DecorationColor::Default,
                }),
                subtitle: Some("Add work for your Orchestrator and agents".to_string()),
                shortcut: None,
                hidden_until_query: false,
            });
            // Connect to an issue tracker: GitHub Issues or Linear. Offered
            // with a project whatever it's connected to (the flow shows the
            // connected tracker); surfaced by typing, like the other setup
            // commands.
            out.push(Command {
                id: "action:connect-tracker".to_string(),
                title: "Connect to Issue Tracker".to_string(),
                kind: CommandKind::ConnectTracker,
                entry_kind: EntryKind::Action,
                decoration: None,
                subtitle: Some("Bring issues in from GitHub or Linear".to_string()),
                shortcut: None,
                hidden_until_query: true,
            });
            // Switch the orchestrator's provider and model, restarting it
            // with its handoff (workers keep running). Surfaced by typing.
            out.push(Command {
                id: "action:switch-orchestrator".to_string(),
                title: "Switch Orchestrator Provider".to_string(),
                kind: CommandKind::SwitchOrchestrator,
                entry_kind: EntryKind::Action,
                decoration: None,
                subtitle: Some("Restart the orchestrator on another harness or model".to_string()),
                shortcut: None,
                hidden_until_query: true,
            });
            // The shown worker session's own switch, as its chip opens it.
            // Not over the Orchestrator view: the entry above is its switch.
            if let Some(session) = &model.switch_session {
                out.push(Command {
                    id: format!("{SWITCH_SESSION}{}", session.workspace),
                    title: format!(
                        "Switch Provider · {} ({})",
                        session.workspace,
                        crate::orchestrator_switch::agent_title(&session.agent)
                    ),
                    kind: CommandKind::SwitchSession {
                        workspace: session.workspace.clone(),
                    },
                    entry_kind: EntryKind::Action,
                    decoration: None,
                    subtitle: Some("Restart this session on another harness or model".to_string()),
                    shortcut: None,
                    hidden_until_query: true,
                });
            }
        }

        // Error log.
        out.push(Command {
            id: "action:error-log".to_string(),
            title: "Open error log".to_string(),
            kind: CommandKind::OpenErrorLog,
            entry_kind: EntryKind::Action,
            decoration: Some(Decoration {
                glyph: "📜".into(),
                color: DecorationColor::Default,
            }),
            subtitle: Some("Review recent errors and warnings".to_string()),
            shortcut: None,
            hidden_until_query: false,
        });

        // Settings: always offered (its Global pages need no project). The
        // Open in editor commands below stay as the advanced path.
        out.push(Command {
            id: "action:settings".to_string(),
            title: "Settings".to_string(),
            kind: CommandKind::OpenSettings,
            entry_kind: EntryKind::Action,
            decoration: Some(Decoration {
                glyph: "⚙️".into(),
                color: DecorationColor::Default,
            }),
            subtitle: Some("Change how Shelbi looks and works".to_string()),
            shortcut: None,
            hidden_until_query: false,
        });

        // Send Feedback: always offered, like Settings beside it in the
        // sidebar footer. The host opens Contact Us.
        out.push(Command {
            id: "action:send-feedback".to_string(),
            title: "Send Feedback".to_string(),
            kind: CommandKind::SendFeedback,
            entry_kind: EntryKind::Action,
            decoration: Some(Decoration {
                glyph: "📣".into(),
                color: DecorationColor::Default,
            }),
            subtitle: Some("Contact Us about a bug, a feature, or anything else".to_string()),
            shortcut: None,
            hidden_until_query: false,
        });

        // About: always offered (it needs no project), as the desktop's app
        // menu always has it. Hidden until the user types, like the other
        // rarely used commands, so `about` surfaces it.
        out.push(Command {
            id: "action:about".to_string(),
            title: "About Shelbi".to_string(),
            kind: CommandKind::OpenAbout,
            entry_kind: EntryKind::Action,
            decoration: None,
            subtitle: Some("Version, links, and license".to_string()),
            shortcut: None,
            hidden_until_query: true,
        });

        // Acknowledgements: About's link to the bundled software, offered
        // the same way (no project needed, surfaced by typing).
        out.push(Command {
            id: "action:acknowledgements".to_string(),
            title: "Acknowledgements".to_string(),
            kind: CommandKind::OpenAcknowledgements,
            entry_kind: EntryKind::Action,
            decoration: None,
            subtitle: Some("Bundled open source software and licenses".to_string()),
            shortcut: None,
            hidden_until_query: true,
        });

        // Change Theme…: always offered (the theme is the client's own
        // setting, no project needed). The host opens Settings ▸ General on
        // its theme list.
        out.push(Command {
            id: "action:change-theme".to_string(),
            title: "Change Theme…".to_string(),
            kind: CommandKind::ChangeTheme,
            entry_kind: EntryKind::Action,
            decoration: Some(Decoration {
                glyph: "🎨".into(),
                color: DecorationColor::Default,
            }),
            subtitle: Some("Preview and pick Shelbi's colors".to_string()),
            shortcut: None,
            hidden_until_query: false,
        });

        // Switch-project: the generic entry plus one per other project.
        // Hidden until the user types, matching the palette.
        out.push(Command {
            id: "action:switch-project".to_string(),
            title: "Switch Project".to_string(),
            kind: CommandKind::SwitchProject {
                project: String::new(),
            },
            entry_kind: EntryKind::Action,
            decoration: None,
            subtitle: Some("Jump to another project".to_string()),
            shortcut: None,
            hidden_until_query: true,
        });
        for p in &model.other_projects {
            out.push(Command {
                id: format!("action:switch-project:{}", p.slug),
                title: format!("Switch to {} project", p.label),
                kind: CommandKind::SwitchProject {
                    project: p.slug.clone(),
                },
                entry_kind: EntryKind::Action,
                decoration: None,
                subtitle: Some(format!("Open the {} project", p.label)),
                shortcut: None,
                hidden_until_query: true,
            });
        }

        // Add project (hidden until query).
        out.push(Command {
            id: "action:add-project".to_string(),
            title: "Add project".to_string(),
            kind: CommandKind::AddProject,
            entry_kind: EntryKind::Action,
            decoration: None,
            subtitle: Some("Register a new project with Shelbi".to_string()),
            shortcut: None,
            hidden_until_query: true,
        });

        // Connect to a remote Shelbi (hidden until query), only for a client
        // with the dialog. No project needed: the launch screen offers it too.
        if model.remote_connect {
            out.push(Command {
                id: "action:connect-remote".to_string(),
                title: "Connect to Remote Session…".to_string(),
                kind: CommandKind::ConnectRemote,
                entry_kind: EntryKind::Action,
                decoration: None,
                subtitle: Some(crate::launch::remote::HOST_INTRO.to_string()),
                shortcut: None,
                hidden_until_query: true,
            });
        }

        // The launch screen (hidden until query), only for a client with one.
        if model.launch_screen {
            out.push(Command {
                id: "action:launch-screen".to_string(),
                title: "Show Launch Screen".to_string(),
                kind: CommandKind::ShowLaunchScreen,
                entry_kind: EntryKind::Action,
                decoration: None,
                subtitle: Some("See your projects and recent remote sessions".to_string()),
                shortcut: None,
                hidden_until_query: true,
            });
        }

        // New window (hidden until query), only for a client that has them.
        if model.multi_window {
            out.push(Command {
                id: "action:new-window".to_string(),
                title: "New Window".to_string(),
                kind: CommandKind::NewWindow,
                entry_kind: EntryKind::Action,
                decoration: None,
                subtitle: Some("Open another window on a New tab".to_string()),
                shortcut: None,
                hidden_until_query: true,
            });
        }

        // The machine switcher (hidden until query), only while the client
        // shows one. No project needed: a window on a machine still
        // connecting has none.
        if model.switch_machine {
            out.push(Command {
                id: SWITCH_MACHINE.to_string(),
                title: "Switch Machine\u{2026}".to_string(),
                kind: CommandKind::SwitchMachine,
                entry_kind: EntryKind::Action,
                decoration: None,
                subtitle: Some("Move this window to another machine".to_string()),
                shortcut: None,
                hidden_until_query: true,
            });
        }

        // The machine's simulators (hidden until query): no project needed,
        // they are the machine's.
        out.push(Command {
            id: SIMULATORS.to_string(),
            title: "Simulators\u{2026}".to_string(),
            kind: CommandKind::ListSimulators,
            entry_kind: EntryKind::Action,
            decoration: None,
            subtitle: Some(match &model.remote_host {
                Some(host) => {
                    let host = crate::remote_window::bare_host(host);
                    format!("This project's simulators on {host}: open or stop one")
                }
                None => "The simulators running on this machine: open or stop one".to_string(),
            }),
            shortcut: None,
            hidden_until_query: true,
        });

        // Print (hidden until query), while the focused pane shows something
        // printable, named for what it is (`Print Document…`).
        if let Some(target) = &model.print {
            out.push(Command {
                id: PRINT.to_string(),
                title: target.kind.command_title().to_string(),
                kind: CommandKind::Print,
                entry_kind: EntryKind::Action,
                decoration: None,
                subtitle: Some(target.subtitle()),
                shortcut: model.print_shortcut.clone(),
                hidden_until_query: true,
            });
        }

        // The split-pane commands, while the client shows a tab that can
        // split: each listed by its own rule (a split while another pane
        // fits, Close Pane over a session pane, the rest with two panes).
        if let Some(panes) = &model.panes {
            for pane in PaneCommand::all().into_iter().filter(|c| c.listed(panes)) {
                out.push(Command {
                    id: pane.id(),
                    title: pane.title(panes.zoomed),
                    kind: CommandKind::Pane(pane),
                    entry_kind: EntryKind::Action,
                    decoration: None,
                    subtitle: Some(pane.subtitle(panes.zoomed)),
                    shortcut: None,
                    hidden_until_query: pane.hidden_until_query(),
                });
            }
        }

        // A login shell in a tab of its own (hidden until query), only for a
        // client with shell tabs. The shell runs on the window's machine:
        // this one, or the remote it is on, which its subtitle names.
        if model.shell_tabs {
            let on = match &model.shell_host {
                Some(host) => format!(" on {}", crate::remote_window::bare_host(host)),
                None => String::new(),
            };
            out.push(Command {
                id: "action:open-shell".to_string(),
                title: "Open shell".to_string(),
                kind: CommandKind::OpenShell {
                    place: ShellPlace::Home,
                },
                entry_kind: EntryKind::Action,
                decoration: None,
                subtitle: Some(format!("Open a login shell in your home folder{on}")),
                shortcut: None,
                hidden_until_query: true,
            });
            let in_project = model.project.is_some();
            if in_project {
                out.push(Command {
                    id: "action:open-shell-project".to_string(),
                    title: "Open shell in current project".to_string(),
                    kind: CommandKind::OpenShell {
                        place: ShellPlace::Project,
                    },
                    entry_kind: EntryKind::Action,
                    decoration: None,
                    subtitle: Some(format!("Open a login shell in this project's folder{on}")),
                    shortcut: None,
                    hidden_until_query: true,
                });
            }
            if let Some(ws) = model.shell_workspace.as_ref().filter(|_| in_project) {
                out.push(Command {
                    id: format!("{OPEN_SHELL_WORKSPACE}{ws}"),
                    title: "Open shell in current workspace".to_string(),
                    kind: CommandKind::OpenShell {
                        place: ShellPlace::Workspace(ws.clone()),
                    },
                    entry_kind: EntryKind::Action,
                    decoration: None,
                    subtitle: Some(format!("Open a login shell in {ws}'s worktree{on}")),
                    shortcut: None,
                    hidden_until_query: true,
                });
            }
        }

        // The terminal view of a remote window's project (hidden until
        // query), only in a remote window: the far TUI over `ssh -t`.
        if model.remote_host.is_some() && model.project.is_some() {
            out.push(Command {
                id: "action:open-terminal-view".to_string(),
                title: "Open in Terminal View".to_string(),
                kind: CommandKind::OpenTerminalView,
                entry_kind: EntryKind::Action,
                decoration: None,
                subtitle: Some("Open this project in Shelbi's terminal interface".to_string()),
                shortcut: None,
                hidden_until_query: true,
            });
        }

        // Edit targets (hidden until query).
        for e in &model.edit_targets {
            out.push(Command {
                id: edit_id(&e.target),
                title: e.title.clone(),
                kind: CommandKind::OpenEditor {
                    target: e.target.clone(),
                },
                entry_kind: EntryKind::Action,
                decoration: None,
                subtitle: None,
                shortcut: None,
                hidden_until_query: true,
            });
        }

        // Detach / quit actions, structurally last. The three subtitles draw the
        // line the user needs: detach keeps everything running; quit stops it.

        // Detach this client — the same client-local stop `q` performs.
        out.push(Command {
            id: "action:detach".to_string(),
            title: "Detach".to_string(),
            kind: CommandKind::Detach,
            entry_kind: EntryKind::Action,
            decoration: Some(Decoration {
                glyph: "🛸".into(),
                color: DecorationColor::Default,
            }),
            subtitle: Some("Leave Shelbi running in the background".to_string()),
            shortcut: None,
            hidden_until_query: false,
        });
        // Detach every other attached client — only when there is one.
        if model.other_clients_attached {
            out.push(Command {
                id: "action:detach-others".to_string(),
                title: "Detach Other Clients".to_string(),
                kind: CommandKind::DetachOtherClients,
                entry_kind: EntryKind::Action,
                decoration: None,
                subtitle: Some(
                    "Disconnect every other window attached to this session".to_string(),
                ),
                shortcut: None,
                hidden_until_query: false,
            });
        }

        // Quit actions — only when a project is open for the project-scoped one.
        if model.project.is_some() {
            out.push(Command {
                id: "action:quit-project".to_string(),
                title: "Quit Project".to_string(),
                kind: CommandKind::QuitProject,
                entry_kind: EntryKind::Action,
                decoration: Some(Decoration {
                    glyph: "🏁".into(),
                    color: DecorationColor::Default,
                }),
                subtitle: Some("Stop this project's agents and close it".to_string()),
                shortcut: None,
                hidden_until_query: false,
            });
            // Close the rest: only while another project is open.
            if !model.open_others.is_empty() {
                out.push(Command {
                    id: "action:close-other-projects".to_string(),
                    title: "Close All Other Projects".to_string(),
                    kind: CommandKind::CloseOtherProjects,
                    entry_kind: EntryKind::Action,
                    decoration: Some(Decoration {
                        glyph: "🏁".into(),
                        color: DecorationColor::Default,
                    }),
                    subtitle: Some("Stop the other open projects' agents and close them".to_string()),
                    shortcut: None,
                    hidden_until_query: false,
                });
            }
        }
        out.push(Command {
            id: "action:quit-shelbi".to_string(),
            title: "Quit Shelbi".to_string(),
            kind: CommandKind::QuitShelbi,
            entry_kind: EntryKind::Action,
            decoration: Some(Decoration {
                glyph: "🏎️".into(),
                color: DecorationColor::Default,
            }),
            subtitle: Some("Stop every agent and shut Shelbi down".to_string()),
            shortcut: None,
            hidden_until_query: false,
        });

        // A remote window lists what it can't run yet with the reason.
        for c in &mut out {
            if let Some(reason) = model.unavailable(&c.kind) {
                c.subtitle = Some(reason);
                c.shortcut = None;
            }
        }
        out
    }

    /// The available commands as palette [`Entry`] values — what feeds
    /// [`shelbi_palette::search`]. This is how the palette's entry list is
    /// driven from the registry instead of its own `build_entries`.
    pub fn entries(&self, model: &CommandModel) -> Vec<Entry> {
        self.commands(model).iter().map(Command::to_entry).collect()
    }

    /// Resolve a palette entry `id` back to its [`Command`] for the given
    /// model. Returns `None` when no available command has that id (the
    /// entry referenced state that has since vanished).
    pub fn resolve(&self, id: &str, model: &CommandModel) -> Option<Command> {
        self.commands(model).into_iter().find(|c| c.id == id)
    }
}

impl CommandKind {
    /// Parse a palette entry `id` back into a typed [`CommandKind`] — the
    /// inverse of the registry's id scheme. This is what lets a palette's
    /// dispatch read the registry instead of its own `strip_prefix` ladder:
    /// an id string becomes a typed command with its arguments recovered,
    /// and [`Command::effect`] turns that into the effect to run.
    ///
    /// Returns `None` for an unrecognized id. Note the order of the checks:
    /// the longer `action:switch-project:<slug>` and `edit:agent:<name>`
    /// prefixes are tried before their bare forms.
    pub fn from_id(id: &str) -> Option<CommandKind> {
        if let Some(name) = id.strip_prefix("view:") {
            return Some(CommandKind::ShowView(View::from_view_id(name)));
        }
        if let Some(name) = id.strip_prefix("workspace:") {
            return Some(CommandKind::FocusWorkspace {
                workspace: name.to_string(),
            });
        }
        if let Some(task_id) = id.strip_prefix("review:") {
            return Some(CommandKind::LoadReview {
                task_id: task_id.to_string(),
            });
        }
        if let Some(slug) = id.strip_prefix("action:switch-project:") {
            return Some(CommandKind::SwitchProject {
                project: slug.to_string(),
            });
        }
        if let Some(issue) = id.strip_prefix("action:open-issue:") {
            return Some(CommandKind::OpenIssue {
                id: issue.to_string(),
            });
        }
        if let Some(entry) = id.strip_prefix("action:open-changelog-entry:") {
            return Some(CommandKind::OpenChangelogEntry {
                id: entry.to_string(),
            });
        }
        if let Some(path) = id.strip_prefix("action:open-docs-doc:") {
            return Some(CommandKind::OpenDoc { path: path.to_string() });
        }
        if let Some(task) = id.strip_prefix("action:approve-review:") {
            return Some(CommandKind::ApproveReview {
                id: task.to_string(),
            });
        }
        if let Some(task) = id.strip_prefix("action:reject-review:") {
            return Some(CommandKind::RejectReview {
                id: task.to_string(),
                reason: String::new(),
            });
        }
        if let Some(ws) = id.strip_prefix(SWITCH_SESSION).filter(|ws| !ws.is_empty()) {
            return Some(CommandKind::SwitchSession { workspace: ws.to_string() });
        }
        if let Some(ws) = id.strip_prefix(OPEN_SHELL_WORKSPACE).filter(|ws| !ws.is_empty()) {
            return Some(CommandKind::OpenShell {
                place: ShellPlace::Workspace(ws.to_string()),
            });
        }
        if let Some(pane) = PaneCommand::from_id(id) {
            return Some(CommandKind::Pane(pane));
        }
        if let Some(agent) = id.strip_prefix("edit:agent:") {
            return Some(CommandKind::OpenEditor {
                target: EditTarget::Agent(agent.to_string()),
            });
        }
        match id {
            "action:toggle-zen" => Some(CommandKind::ToggleZen),
            "action:error-log" => Some(CommandKind::OpenErrorLog),
            "action:settings" => Some(CommandKind::OpenSettings),
            "action:send-feedback" => Some(CommandKind::SendFeedback),
            "action:new-issue" => Some(CommandKind::NewIssue),
            "action:connect-tracker" => Some(CommandKind::ConnectTracker),
            "action:switch-orchestrator" => Some(CommandKind::SwitchOrchestrator),
            "action:about" => Some(CommandKind::OpenAbout),
            "action:acknowledgements" => Some(CommandKind::OpenAcknowledgements),
            "action:change-theme" => Some(CommandKind::ChangeTheme),
            "action:switch-project" => Some(CommandKind::SwitchProject {
                project: String::new(),
            }),
            "action:add-project" => Some(CommandKind::AddProject),
            "action:connect-remote" => Some(CommandKind::ConnectRemote),
            "action:launch-screen" => Some(CommandKind::ShowLaunchScreen),
            "action:new-window" => Some(CommandKind::NewWindow),
            SWITCH_MACHINE => Some(CommandKind::SwitchMachine),
            SIMULATORS => Some(CommandKind::ListSimulators),
            PRINT => Some(CommandKind::Print),
            "action:open-terminal-view" => Some(CommandKind::OpenTerminalView),
            "action:open-shell" => Some(CommandKind::OpenShell {
                place: ShellPlace::Home,
            }),
            "action:open-shell-project" => Some(CommandKind::OpenShell {
                place: ShellPlace::Project,
            }),
            "action:detach" => Some(CommandKind::Detach),
            "action:detach-others" => Some(CommandKind::DetachOtherClients),
            "action:quit-project" => Some(CommandKind::QuitProject),
            "action:close-other-projects" => Some(CommandKind::CloseOtherProjects),
            "action:quit-shelbi" => Some(CommandKind::QuitShelbi),
            "edit:project" => Some(CommandKind::OpenEditor {
                target: EditTarget::Project,
            }),
            "edit:zenmode" => Some(CommandKind::OpenEditor {
                target: EditTarget::ZenMode,
            }),
            "edit:workflows" => Some(CommandKind::OpenEditor {
                target: EditTarget::Workflows,
            }),
            "edit:changelog-template" => Some(CommandKind::OpenEditor {
                target: EditTarget::ChangelogTemplate,
            }),
            _ => None,
        }
    }
}

/// The palette id for an edit target, preserving the historical scheme.
fn edit_id(target: &EditTarget) -> String {
    match target {
        EditTarget::Project => "edit:project".to_string(),
        EditTarget::Agent(a) => format!("edit:agent:{a}"),
        EditTarget::ZenMode => "edit:zenmode".to_string(),
        EditTarget::Workflows => "edit:workflows".to_string(),
        EditTarget::ChangelogTemplate => "edit:changelog-template".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::exec::{Effect, Mutation};

    fn model() -> CommandModel {
        CommandModel {
            project: Some("alpha".into()),
            zen_on: false,
            zen_shortcut: Some("⌥Z".into()),
            views: vec![
                ViewItem {
                    id: "view:orch".into(),
                    title: "Chat".into(),
                    view: View::Session("orch".into()),
                    decoration: None,
                    in_nav: true,
                },
                ViewItem {
                    id: "view:tasks".into(),
                    title: "Issues".into(),
                    view: View::Issues,
                    decoration: None,
                    in_nav: true,
                },
                ViewItem {
                    id: "view:activity".into(),
                    title: "Activity".into(),
                    view: View::Activity,
                    decoration: None,
                    in_nav: true,
                },
            ],
            workspaces: vec![WorkspaceItem {
                name: "alpha-1".into(),
                subtitle: Some("developer".into()),
                decoration: None,
            }],
            reviews: vec![ReviewItem {
                task_id: "T-12".into(),
                title: "Fix the thing".into(),
                subtitle: Some("local:9222".into()),
                decoration: None,
            }],
            other_projects: vec![ProjectItem {
                slug: "beta".into(),
                label: "Beta".into(),
            }],
            edit_targets: vec![
                EditItem {
                    target: EditTarget::Project,
                    title: "Edit Project Settings".into(),
                },
                EditItem {
                    target: EditTarget::Agent("developer".into()),
                    title: "Edit developer Settings".into(),
                },
            ],
            // Default the fixture to "another client attached" so both detach
            // commands are present (and covered by the round-trip test); the
            // gating is exercised separately below.
            other_clients_attached: true,
            multi_window: true,
            launch_screen: true,
            remote_connect: true,
            remote_host: None,
            remote_agreement: None,
            open_others: vec![ProjectItem {
                slug: "beta".into(),
                label: "Beta".into(),
            }],
            shell_tabs: true,
            shell_host: None,
            shell_workspace: Some("alpha-1".into()),
            switch_session: None,
            // A split tab, a session pane focused: every pane command.
            panes: Some(crate::panes::PaneModel {
                can_split: true,
                count: 2,
                focused_is_session: true,
                zoomed: false,
            }),
            switch_machine: false,
            print: None,
            print_shortcut: None,
        }
    }

    #[test]
    fn print_is_offered_only_while_something_printable_is_focused() {
        use crate::print::{PrintKind, PrintTarget};
        let reg = CommandRegistry::new();
        let mut m = model();
        assert!(reg.resolve(PRINT, &m).is_none(), "nothing printable, or the TUI");
        m.print = Some(PrintTarget { kind: PrintKind::Document, name: "Plan".into() });
        m.print_shortcut = Some("⌘P".into());
        let cmd = reg.resolve(PRINT, &m).expect("listed");
        assert_eq!(cmd.title(), "Print Document\u{2026}");
        assert_eq!(cmd.kind(), &CommandKind::Print);
        assert_eq!(cmd.effect("alpha"), Effect::Print);
        assert_eq!(CommandKind::from_id(PRINT), Some(CommandKind::Print));
        let entry = cmd.to_entry();
        assert_eq!(entry.shortcut.as_deref(), Some("⌘P"));
        assert!(entry.subtitle.as_deref().is_some_and(|s| s.contains("Plan")));
        assert!(cmd.hidden_until_query(), "found by typing");
        m.print = Some(PrintTarget { kind: PrintKind::Issue, name: "Fix it".into() });
        assert_eq!(reg.resolve(PRINT, &m).unwrap().title(), "Print Issue\u{2026}");
        // A client's own model starts without it.
        let tui = crate::command_model::command_model_from(
            "alpha",
            &crate::view::SidebarModel::skeleton("alpha"),
            false,
            Vec::new(),
            Vec::new(),
        );
        assert!(tui.print.is_none());
        assert!(reg.resolve(PRINT, &tui).is_none());
    }

    #[test]
    fn registry_holds_every_palette_command() {
        let reg = CommandRegistry::new();
        let ids: Vec<String> = reg.commands(&model()).iter().map(|c| c.id().into()).collect();
        for want in [
            "view:orch",
            "view:tasks",
            "view:activity",
            "action:toggle-zen",
            "workspace:alpha-1",
            "review:T-12",
            "action:approve-review:T-12",
            "action:reject-review:T-12",
            "action:new-issue",
            "action:connect-tracker",
            "action:error-log",
            "action:settings",
            "action:send-feedback",
            "action:about",
            "action:acknowledgements",
            "action:switch-project",
            "action:switch-project:beta",
            "action:add-project",
            "action:new-window",
            "action:connect-remote",
            "action:launch-screen",
            "action:open-shell",
            "action:open-shell-project",
            "action:open-shell-workspace:alpha-1",
            "pane:split-right",
            "pane:close",
            "pane:focus-left",
            "pane:resize-down",
            "pane:swap-up",
            "pane:zoom",
            "pane:equalize",
            "edit:project",
            "edit:agent:developer",
            "action:detach",
            "action:detach-others",
            "action:quit-project",
            "action:close-other-projects",
            "action:quit-shelbi",
        ] {
            assert!(ids.contains(&want.to_string()), "missing command id {want}");
        }
    }

    #[test]
    fn detach_and_quit_actions_carry_their_emoji_glyphs() {
        // The four action rows show the same twemoji-style icons the nav views
        // do: a scroll, a flying saucer, a chequered flag, and a racing car.
        // Their color is `Default` so the emoji renders in its own colors.
        let reg = CommandRegistry::new();
        let cmds = reg.commands(&model());
        let glyph = |id: &str| -> Decoration {
            cmds.iter()
                .find(|c| c.id() == id)
                .unwrap_or_else(|| panic!("missing command {id}"))
                .decoration
                .clone()
                .unwrap_or_else(|| panic!("command {id} has no decoration"))
        };
        for (id, want) in [
            ("action:error-log", "📜"),
            ("action:send-feedback", "📣"),
            ("action:detach", "🛸"),
            ("action:quit-project", "🏁"),
            ("action:close-other-projects", "🏁"),
            ("action:quit-shelbi", "🏎️"),
        ] {
            let dec = glyph(id);
            assert_eq!(dec.glyph, want, "glyph for {id}");
            assert_eq!(dec.color, DecorationColor::Default, "color for {id}");
        }

        // "Detach Other Clients" is deliberately left without an icon.
        assert!(
            glyph_is_none(&cmds, "action:detach-others"),
            "detach-others stays undecorated"
        );
    }

    fn glyph_is_none(cmds: &[Command], id: &str) -> bool {
        cmds.iter()
            .find(|c| c.id() == id)
            .map(|c| c.decoration.is_none())
            .unwrap_or(false)
    }

    #[test]
    fn new_window_is_offered_only_by_a_multi_window_client() {
        let reg = CommandRegistry::new();
        let mut m = model();
        m.multi_window = true;
        let cmd = reg.resolve("action:new-window", &m).expect("offered");
        assert_eq!(cmd.kind(), &CommandKind::NewWindow);
        assert_eq!(
            cmd.effect("alpha"),
            Effect::NewWindow {
                project: "alpha".into()
            }
        );
        assert_eq!(
            CommandKind::from_id("action:new-window"),
            Some(CommandKind::NewWindow)
        );
        // The TUI is one terminal: it has no window to open.
        m.multi_window = false;
        assert!(reg.resolve("action:new-window", &m).is_none());
    }

    #[test]
    fn switch_machine_is_offered_only_while_machines_are_switchable() {
        let reg = CommandRegistry::new();
        let mut m = model();
        assert!(reg.resolve(SWITCH_MACHINE, &m).is_none(), "off by default (the TUI)");
        m.switch_machine = true;
        let cmd = reg.resolve(SWITCH_MACHINE, &m).expect("offered");
        assert_eq!(cmd.kind(), &CommandKind::SwitchMachine);
        assert_eq!(cmd.title(), "Switch Machine\u{2026}");
        assert!(cmd.hidden_until_query());
        assert_eq!(cmd.effect("alpha"), Effect::SwitchMachine);
        assert_eq!(CommandKind::from_id(SWITCH_MACHINE), Some(CommandKind::SwitchMachine));
        // No project needed: a window on a machine still connecting has none.
        m.project = None;
        assert!(reg.resolve(SWITCH_MACHINE, &m).is_some());
        // A window on a remote keeps it: it is the way home.
        m.remote_host = Some("jlong@devbox".into());
        let cmd = reg.resolve(SWITCH_MACHINE, &m).unwrap();
        assert_eq!(m.unavailable(cmd.kind()), None);
    }

    #[test]
    fn open_shell_is_offered_on_the_windows_machine() {
        let reg = CommandRegistry::new();
        let ids = |m: &CommandModel| -> Vec<String> {
            reg.commands(m)
                .iter()
                .filter(|c| matches!(c.kind(), CommandKind::OpenShell { .. }))
                .map(|c| c.id().to_string())
                .collect()
        };
        let m = model();
        assert_eq!(
            ids(&m),
            ["action:open-shell", "action:open-shell-project", "action:open-shell-workspace:alpha-1"]
        );
        let home = reg.resolve("action:open-shell", &m).unwrap();
        assert_eq!(home.title(), "Open shell");
        assert!(home.hidden_until_query() && !home.is_mutating());
        assert_eq!(
            home.effect("alpha"),
            Effect::OpenShell {
                project: "alpha".into(),
                place: ShellPlace::Home
            }
        );
        let project = reg.resolve("action:open-shell-project", &m).unwrap();
        assert_eq!(project.title(), "Open shell in current project");
        assert_eq!(project.kind(), &CommandKind::OpenShell { place: ShellPlace::Project });
        let ws = reg.resolve("action:open-shell-workspace:alpha-1", &m).unwrap();
        assert_eq!(ws.title(), "Open shell in current workspace");
        assert_eq!(
            ws.effect("shelbi"),
            Effect::OpenShell {
                project: "shelbi".into(),
                place: ShellPlace::Workspace("alpha-1".into())
            }
        );
        for id in ids(&m) {
            assert_eq!(CommandKind::from_id(&id).as_ref(), reg.resolve(&id, &m).as_ref().map(|c| c.kind()));
        }
        assert_eq!(CommandKind::from_id("action:open-shell-workspace:"), None);

        // No workspace selected, or one whose worktree is on yet another
        // machine (the client leaves it out): no workspace shell.
        let mut none = model();
        none.shell_workspace = None;
        assert_eq!(ids(&none), ["action:open-shell", "action:open-shell-project"]);
        // No project (the New tab, a shell's tab): only the home folder.
        let mut chooser = model();
        chooser.project = None;
        assert_eq!(ids(&chooser), ["action:open-shell"]);
        // A window on a remote opens all three there, and says where.
        let subtitles = |m: &CommandModel| -> Vec<String> {
            ids(m).iter().map(|id| reg.resolve(id, m).unwrap().subtitle.clone().unwrap()).collect()
        };
        assert_eq!(
            subtitles(&m),
            [
                "Open a login shell in your home folder",
                "Open a login shell in this project's folder",
                "Open a login shell in alpha-1's worktree",
            ]
        );
        let mut far = model();
        far.remote_host = Some("jlong@devbox".into());
        far.shell_host = Some("jlong@devbox".into());
        assert_eq!(ids(&far), ids(&m));
        assert_eq!(
            subtitles(&far),
            [
                "Open a login shell in your home folder on devbox",
                "Open a login shell in this project's folder on devbox",
                "Open a login shell in alpha-1's worktree on devbox",
            ]
        );
        for id in ids(&far) {
            assert_eq!(far.unavailable(reg.resolve(&id, &far).unwrap().kind()), None);
        }
        // Its New tab has no project, but the machine still has a home folder.
        far.project = None;
        assert_eq!(subtitles(&far), ["Open a login shell in your home folder on devbox"]);
        // A client without shell tabs (the TUI) lists none.
        let mut tui = model();
        tui.shell_tabs = false;
        assert!(ids(&tui).is_empty());
        assert!(!CommandModel::default().shell_tabs);
    }

    #[test]
    fn launch_commands_are_offered_only_by_a_client_that_has_them() {
        let reg = CommandRegistry::new();
        let mut m = model();
        m.project = None;
        let connect = reg.resolve("action:connect-remote", &m).expect("offered");
        assert_eq!(connect.title(), "Connect to Remote Session…");
        assert!(connect.hidden_until_query());
        assert_eq!(connect.effect(""), Effect::ConnectRemote);
        assert!(!connect.is_mutating());
        let launch = reg.resolve("action:launch-screen", &m).expect("offered");
        assert_eq!(launch.title(), "Show Launch Screen");
        assert_eq!(launch.effect(""), Effect::ShowLaunchScreen);
        assert!(!launch.is_mutating());

        // Off by default, so neither client lists them before its screen and
        // dialog exist.
        m.launch_screen = false;
        m.remote_connect = false;
        assert!(reg.resolve("action:connect-remote", &m).is_none());
        assert!(reg.resolve("action:launch-screen", &m).is_none());
        let fresh = CommandModel::default();
        assert!(!fresh.launch_screen && !fresh.remote_connect);
    }

    #[test]
    fn a_remote_window_lists_what_it_cant_run_with_the_reason() {
        let reg = CommandRegistry::new();
        let mut m = model();
        let local = reg.commands(&m);
        assert!(local.iter().all(|c| m.unavailable(c.kind()).is_none()), "a local window refuses nothing");

        m.remote_host = Some("jlong@devbox".into());
        let remote = reg.commands(&m);
        // Nothing is dropped (a refused command stays listed); the one
        // command a remote window adds is Open in Terminal View.
        let mut expected: Vec<&str> = local.iter().map(Command::id).collect();
        let at = expected.iter().position(|id| id.starts_with("edit:")).unwrap_or(expected.len());
        expected.insert(at, "action:open-terminal-view");
        assert_eq!(remote.iter().map(Command::id).collect::<Vec<_>>(), expected);
        let quit = reg.resolve("action:quit-shelbi", &m).unwrap();
        let reason = m.unavailable(quit.kind()).expect("Quit Shelbi never reaches the far host");
        assert!(reason.contains("devbox"));
        assert_eq!(quit.to_entry().subtitle.as_deref(), Some(reason.as_str()));
        // What goes to the far daemon stays available.
        let quit_project = reg.resolve("action:quit-project", &m).unwrap();
        assert_eq!(m.unavailable(quit_project.kind()), None);
        let zen = reg.resolve("action:toggle-zen", &m).unwrap();
        assert_eq!(m.unavailable(zen.kind()), None, "Zen Mode is a far state write");
        assert_eq!(zen.to_entry().shortcut.as_deref(), Some("⌥Z"), "an available command keeps its shortcut");
        assert_eq!(m.unavailable(&CommandKind::ShowView(View::Issues)), None);
    }

    #[test]
    fn detach_is_always_offered_and_detach_others_only_when_others_are_attached() {
        // Detach (keep running) is a sibling of Quit Shelbi — always available.
        // Detach Other Clients is shown only when another client is attached.
        let reg = CommandRegistry::new();
        let mut m = model();

        m.other_clients_attached = true;
        let ids: Vec<String> = reg.commands(&m).iter().map(|c| c.id().into()).collect();
        assert!(ids.contains(&"action:detach".to_string()));
        assert!(ids.contains(&"action:detach-others".to_string()));

        m.other_clients_attached = false;
        let ids: Vec<String> = reg.commands(&m).iter().map(|c| c.id().into()).collect();
        assert!(ids.contains(&"action:detach".to_string()), "detach stays");
        assert!(
            !ids.contains(&"action:detach-others".to_string()),
            "detach-others hidden when this is the only client"
        );
    }

    #[test]
    fn detach_effects_are_client_local_and_daemon_detach() {
        let reg = CommandRegistry::new();
        let m = model();
        assert_eq!(reg.resolve("action:detach", &m).unwrap().effect("alpha"), Effect::Detach);
        assert_eq!(
            reg.resolve("action:detach-others", &m).unwrap().effect("alpha"),
            Effect::DetachOtherClients
        );
    }

    #[test]
    fn zen_toggle_label_flips_with_state() {
        let reg = CommandRegistry::new();
        let mut m = model();
        m.zen_on = false;
        assert_eq!(
            reg.resolve("action:toggle-zen", &m).unwrap().title(),
            "Turn Zen Mode on"
        );
        m.zen_on = true;
        assert_eq!(
            reg.resolve("action:toggle-zen", &m).unwrap().title(),
            "Turn Zen Mode off"
        );
    }

    #[test]
    fn typed_args_survive_the_round_trip_through_entries() {
        let reg = CommandRegistry::new();
        let m = model();
        // The review entry id carries the task id; resolve recovers the
        // typed LoadReview arg.
        let entries = reg.entries(&m);
        let review = entries.iter().find(|e| e.id == "review:T-12").unwrap();
        let cmd = reg.resolve(&review.id, &m).unwrap();
        assert_eq!(
            cmd.kind(),
            &CommandKind::LoadReview {
                task_id: "T-12".into()
            }
        );
    }

    #[test]
    fn prioritize_issue_is_a_daemon_mutation_with_the_slot() {
        let kind = CommandKind::PrioritizeIssue {
            id: "t1".into(),
            position: 2,
        };
        assert_eq!(
            kind.effect_with_project("alpha"),
            Effect::Mutate(Mutation::PrioritizeIssue {
                project: "alpha".into(),
                id: "t1".into(),
                position: 2,
            })
        );
        let cmd = Command {
            id: String::new(),
            title: String::new(),
            kind,
            entry_kind: EntryKind::Action,
            decoration: None,
            subtitle: None,
            shortcut: None,
            hidden_until_query: false,
        };
        assert!(cmd.is_mutating());
    }

    #[test]
    fn delete_issue_is_a_daemon_mutation() {
        let kind = CommandKind::DeleteIssue { id: "t1".into() };
        assert_eq!(
            kind.effect_with_project("alpha"),
            Effect::Mutate(Mutation::DeleteIssue {
                project: "alpha".into(),
                id: "t1".into(),
            })
        );
        assert!(CommandKind::from_id("action:delete-issue:t1").is_none(), "never listed");
    }

    #[test]
    fn effects_are_built_with_the_current_project() {
        let reg = CommandRegistry::new();
        let m = model();
        let p = m.project.clone().unwrap();

        let zen = reg.resolve("action:toggle-zen", &m).unwrap();
        assert!(zen.is_mutating());
        assert_eq!(
            zen.effect(&p),
            Effect::Mutate(Mutation::ToggleZen {
                project: "alpha".into()
            })
        );

        let ws = reg.resolve("workspace:alpha-1", &m).unwrap();
        assert!(!ws.is_mutating());
        assert_eq!(
            ws.effect(&p),
            Effect::FocusWorkspace {
                project: "alpha".into(),
                workspace: "alpha-1".into()
            }
        );

        // Switch-project carries its own target, not the current project.
        let switch = reg.resolve("action:switch-project:beta", &m).unwrap();
        assert_eq!(
            switch.effect(&p),
            Effect::SwitchProject {
                project: "beta".into()
            }
        );

        // A view command maps straight to a navigation effect.
        let tasks = reg.resolve("view:tasks", &m).unwrap();
        assert_eq!(tasks.effect(&p), Effect::ShowView(View::Issues));
        let chat = reg.resolve("view:orch", &m).unwrap();
        assert_eq!(chat.effect(&p), Effect::ShowView(View::Session("orch".into())));
    }

    #[test]
    fn edit_targets_map_to_historical_ids_and_recover() {
        let reg = CommandRegistry::new();
        let m = model();
        let cmd = reg.resolve("edit:agent:developer", &m).unwrap();
        assert_eq!(
            cmd.effect("alpha"),
            Effect::OpenEditor {
                target: EditTarget::Agent("developer".into())
            }
        );
    }

    #[test]
    fn hidden_until_query_matches_the_palette_tiers() {
        let reg = CommandRegistry::new();
        let m = model();
        let cmds = reg.commands(&m);
        let hidden = |id: &str| cmds.iter().find(|c| c.id() == id).unwrap().hidden_until_query();
        // Power-user shortcuts are hidden until a query is typed. Workspaces
        // join this tier: the empty-query list stays commands + projects, and a
        // workspace only surfaces once a query matches its name.
        assert!(hidden("action:switch-project"));
        assert!(hidden("action:switch-project:beta"));
        assert!(hidden("action:add-project"));
        assert!(hidden("edit:project"));
        assert!(hidden("workspace:alpha-1"));
        // Everyday entries stay visible on a blank query.
        assert!(!hidden("view:tasks"));
        assert!(!hidden("action:toggle-zen"));
        assert!(!hidden("review:T-12"));
        assert!(!hidden("action:quit-shelbi"));
        assert!(!hidden("action:settings"));
        assert!(!hidden("action:send-feedback"));
    }

    #[test]
    fn settings_is_offered_with_or_without_a_project() {
        let reg = CommandRegistry::new();
        let mut m = model();
        let cmd = reg.resolve("action:settings", &m).expect("offered");
        assert_eq!(cmd.kind(), &CommandKind::OpenSettings);
        assert!(!cmd.is_mutating());
        assert_eq!(cmd.effect("alpha"), Effect::OpenSettings);
        m.project = None;
        assert!(reg.resolve("action:settings", &m).is_some(), "its Global pages need no project");
        let entries = reg.entries(&model());
        let hits = shelbi_palette::search(&entries, "settings");
        assert_eq!(hits[0].0.id, "action:settings", "it outranks the Edit … Settings openers");
    }

    #[test]
    fn send_feedback_is_offered_with_or_without_a_project() {
        let reg = CommandRegistry::new();
        let mut m = model();
        let cmd = reg.resolve("action:send-feedback", &m).expect("offered");
        assert_eq!(cmd.title(), "Send Feedback", "the desktop's label");
        assert_eq!(cmd.kind(), &CommandKind::SendFeedback);
        assert_eq!(CommandKind::from_id("action:send-feedback"), Some(CommandKind::SendFeedback));
        assert!(!cmd.is_mutating(), "the dialog sends on its own");
        assert_eq!(cmd.effect("alpha"), Effect::SendFeedback);
        m.project = None;
        assert!(reg.resolve("action:send-feedback", &m).is_some(), "it needs no project");
        let entries = reg.entries(&model());
        let hits = shelbi_palette::search(&entries, "feedback");
        assert_eq!(hits[0].0.id, "action:send-feedback");
    }

    #[test]
    fn about_is_offered_with_or_without_a_project_and_surfaces_on_a_query() {
        let reg = CommandRegistry::new();
        let mut m = model();
        let cmd = reg.resolve("action:about", &m).expect("offered");
        assert_eq!(cmd.title(), "About Shelbi");
        assert_eq!(cmd.kind(), &CommandKind::OpenAbout);
        assert!(!cmd.is_mutating());
        assert_eq!(cmd.effect("alpha"), Effect::OpenAbout);
        assert!(cmd.hidden_until_query());
        m.project = None;
        assert!(reg.resolve("action:about", &m).is_some(), "it needs no project");
        let entries = reg.entries(&model());
        for query in ["about", "about shelbi"] {
            let hits = shelbi_palette::search(&entries, query);
            assert_eq!(hits[0].0.id, "action:about", "{query}");
        }
    }

    #[test]
    fn acknowledgements_is_offered_with_or_without_a_project_and_surfaces_on_a_query() {
        let reg = CommandRegistry::new();
        let mut m = model();
        let cmd = reg.resolve("action:acknowledgements", &m).expect("offered");
        assert_eq!(cmd.title(), "Acknowledgements");
        assert_eq!(cmd.kind(), &CommandKind::OpenAcknowledgements);
        assert!(!cmd.is_mutating());
        assert_eq!(cmd.effect("alpha"), Effect::OpenAcknowledgements);
        assert!(cmd.hidden_until_query());
        m.project = None;
        assert!(reg.resolve("action:acknowledgements", &m).is_some(), "it needs no project");
        let entries = reg.entries(&model());
        for query in ["acknowledgements", "ackno"] {
            let hits = shelbi_palette::search(&entries, query);
            assert_eq!(hits[0].0.id, "action:acknowledgements", "{query}");
        }
    }

    #[test]
    fn empty_query_excludes_workspaces_but_typing_surfaces_them() {
        // End-to-end through the matcher the palette uses: a blank query leaves
        // the workspace out of the default list, and typing a prefix of its
        // name brings it back, scored like any other entry.
        let reg = CommandRegistry::new();
        let entries = reg.entries(&model());

        let blank = shelbi_palette::search(&entries, "");
        assert!(
            blank.iter().all(|(e, _)| e.id != "workspace:alpha-1"),
            "a blank query must not list workspaces"
        );
        // ...while the everyday commands and reviews still show.
        assert!(blank.iter().any(|(e, _)| e.id == "view:tasks"));
        assert!(blank.iter().any(|(e, _)| e.id == "review:T-12"));

        let typed = shelbi_palette::search(&entries, "alph");
        assert!(
            typed.iter().any(|(e, _)| e.id == "workspace:alpha-1"),
            "typing a workspace-name prefix must surface the workspace"
        );
    }

    #[test]
    fn quit_project_absent_without_a_selected_project() {
        let reg = CommandRegistry::new();
        let mut m = model();
        m.project = None;
        let cmds = reg.commands(&m);
        let ids: Vec<&str> = cmds.iter().map(|c| c.id()).collect();
        assert!(!ids.contains(&"action:quit-project"));
        // Quit Shelbi is always offered.
        assert!(ids.contains(&"action:quit-shelbi"));
    }

    #[test]
    fn from_id_recovers_every_registry_command_kind() {
        // For every command the registry emits, parsing its id back must
        // reproduce the same typed kind — this is the registry-driven
        // replacement for the palette's `strip_prefix` dispatch ladder. The
        // bare `action:switch-project` entry carries an empty target, which
        // matches the registry's placeholder.
        let reg = CommandRegistry::new();
        for cmd in reg.commands(&model()) {
            let parsed = CommandKind::from_id(cmd.id())
                .unwrap_or_else(|| panic!("from_id failed for {}", cmd.id()));
            assert_eq!(&parsed, cmd.kind(), "kind mismatch for id {}", cmd.id());
        }
    }

    #[test]
    fn review_decisions_are_offered_per_review_and_hidden_until_typed() {
        let reg = CommandRegistry::new();
        let m = model();
        let approve = reg.resolve("action:approve-review:T-12", &m).unwrap();
        assert_eq!(approve.title(), "Approve Fix the thing");
        assert!(approve.hidden_until_query());
        assert!(approve.is_mutating());
        assert_eq!(
            approve.effect("alpha"),
            Effect::Mutate(Mutation::ApproveReview {
                project: "alpha".into(),
                id: "T-12".into()
            })
        );
        let reject = reg.resolve("action:reject-review:T-12", &m).unwrap();
        assert_eq!(reject.title(), "Reject Fix the thing");
        // The reason is collected by the host's prompt, not the registry.
        assert_eq!(
            reject.kind(),
            &CommandKind::RejectReview {
                id: "T-12".into(),
                reason: String::new()
            }
        );
        // Typing surfaces them; a blank query doesn't.
        let entries = reg.entries(&m);
        let blank = shelbi_palette::search(&entries, "");
        assert!(blank.iter().all(|(e, _)| !e.id.starts_with("action:approve-review")));
        let typed = shelbi_palette::search(&entries, "reject fix");
        assert_eq!(typed[0].0.id, "action:reject-review:T-12");
    }

    #[test]
    fn from_id_rejects_unknown_ids() {
        assert!(CommandKind::from_id("not-a-command").is_none());
        assert!(CommandKind::from_id("bogus:thing").is_none());
    }

    #[test]
    fn resolve_returns_none_for_vanished_state() {
        let reg = CommandRegistry::new();
        let m = model();
        // A review that is no longer on the board can't be resolved.
        assert!(reg.resolve("review:T-999", &m).is_none());
    }

    #[test]
    fn entries_fuzzy_search_through_the_registry() {
        // End-to-end: the palette would feed registry entries to
        // `shelbi_palette::search`. A multi-word query hits the title.
        let reg = CommandRegistry::new();
        let entries = reg.entries(&model());
        let hits = shelbi_palette::search(&entries, "zen");
        assert!(hits.iter().any(|(e, _)| e.id == "action:toggle-zen"));
    }
}
