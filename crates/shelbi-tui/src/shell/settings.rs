//! Settings in the TUI (`tui-settings-shell`), after the desktop app's
//! (`desktop/src/views/settings_nav.rs`): the settings sidebar stands in the
//! nav sidebar's column and the shown page fills the main area, over the
//! shared `shelbi_app::settings` model.
//!
//! The sidebar, top to bottom: the panels' square back button with the
//! Settings title beside it, the Global section's page rows (each with its
//! number key), then a divider and the project switcher (the palette's
//! Projects column, the TUI's switcher) over the project's page rows. Only
//! the pages the TUI can show are listed ([`OFFERED`]); the follow-up pages
//! join the set as they land:
//!
//! - General (`tui-settings-general`): the appearance (Auto / Dark / Light)
//!   and the Editor and Diff tool pickers (`editor-difftool-tui`,
//!   [`tool_picker`]), over the shared
//!   [`GeneralForm`](shelbi_app::settings::general::GeneralForm), then a
//!   summary of where the settings live with the Open in editor paths. The
//!   controls save at once, as the desktop app's do: a theme when it is
//!   picked (it repaints every surface on the next frame once the write
//!   lands), a tool when it is picked from its list or browsed to, an
//!   "Other command…" when Enter commits what was typed. A save shows as
//!   pending until it lands, and a failed one puts the control back.
//! - Terminal: what the host terminal owns (the font, its ANSI palette,
//!   window effects), its sixteen colors as sessions draw them here, and a
//!   short session drawn through the sessions' own cell mapping. Nothing on
//!   it edits: the TUI never changes the host terminal's palette.
//! - Keybindings (`tui-settings-keybindings`, [`super::keybindings`]): the
//!   bindings editor over `keys.yaml`; a saved change applies to the whole
//!   TUI at once.
//! - Workflows (`tui-settings-workflows`, [`workflows`]): the project's
//!   workflows and status catalog, edited in place and saved as each edit is
//!   made, over the shared `shelbi_app::settings::workflows` state. Editing a
//!   workflow opens its editor (`tui-workflow-editor-form`,
//!   [`workflow_editor`]) over both Settings columns: one draft over the
//!   shared `shelbi_app::settings::workflow_editor` state, written at Save.
//! - Agents (`tui-settings-agents`, [`agents`]): the project's agents (New,
//!   Duplicate, a guarded Reset and Delete, Edit YAML) and an in-place
//!   editor for their shared instructions, over the shared
//!   `shelbi_app::settings::agents` state. Opening an agent opens its
//!   details editor (`tui-agent-editor`, [`agent_editor`]) over both
//!   columns: one draft over the shared
//!   `shelbi_app::settings::agent_editor` state, written at Save.
//! - Workspaces (`tui-settings-workspaces`, [`workspaces`]): the project's
//!   workspace pool and the machines that host it, with the New / Edit /
//!   Remove workspace forms over the shared pool service.
//! - Properties (`settings-properties-page`, [`properties`]): the project
//!   YAML's own settings (its name, repository, default branch and
//!   workflow, and the poll intervals), over the shared
//!   `shelbi_app::settings::properties` form. A field saves when Enter
//!   commits it; the Default workflow picker saves as it changes.
//! - Issues (`settings-issues-page`, [`issues`]): where the project's issues
//!   live (the local board, GitHub or Linear), that connection's fields and
//!   agent rules, over the shared `shelbi_app::settings::tracker` form.
//!   Nothing is written until Connect.
//! - Orchestrator (`awareness-setting`): how events reach the project's
//!   orchestrator (the heartbeat or the awareness system), a radio saved to
//!   the project YAML as it is picked, and Restart orchestrator, over the
//!   shared [`OrchestratorForm`].
//!
//! Keys, all terminal-safe (no Command chords) and never forwarded to a
//! session while Settings shows:
//!
//! - the sidebar keymap's up / down / activate (`k` / `j` / Enter by
//!   default) and the arrows move through the focused list and open its row;
//! - Tab / Shift-Tab (and the global Ctrl+H / Ctrl+L) move focus between
//!   the sidebar and the page;
//! - a page's number (`1` to `8`, in the sidebar's order) opens it from
//!   either;
//! - Esc closes the innermost thing first: the editor command being typed,
//!   the unsaved-edits prompt, then Settings itself (back to the view,
//!   selection and focus it was opened over; no session stops).
//!
//! Mouse: a click opens a row, runs a page action or answers the prompt;
//! the wheel moves the sidebar selection or scrolls the page.
//!
//! This module holds the state and the drawing; the shell routes events in
//! and carries out the [`SettingsAction`]s that need it (leaving, switching
//! project, running an effect, starting a load or a save off the UI thread).

use std::path::PathBuf;
use std::sync::Arc;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::{
    buffer::Buffer,
    layout::Rect,
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Clear, Paragraph},
    Frame,
};
use shelbi_app::settings::general::{self, Change, GeneralForm, SaveStatus, ToolSetting, Typing};
use shelbi_app::settings::keybindings::Change as KeysChange;
use shelbi_app::settings::summary::{self, FileState, GeneralSummary, ProjectSummary};
use shelbi_app::settings::tailscale::{self, Group, Reading, Watch};
use shelbi_app::settings::tailscale_ssh::{self, SshActions, SshTable};
use shelbi_app::settings::terminal_preview;
use shelbi_app::settings::{
    Header, Job, JobState, LeaveGuard, PageSet, SettingsNav, SettingsPage, Ticket,
};
use shelbi_app::settings::navigation::{self as navpage, NavigationForm};
use shelbi_app::settings::orchestrator::{self as orch, OrchestratorForm};
use shelbi_app::settings::workflows::{Committed, Edit, Target};
use shelbi_core::{AwarenessMode, NavView};
use shelbi_app::{EditTarget, Effect};
use shelbi_state::tailnet::ssh::ApprovalLink;
use shelbi_state::keymap::{DisplayStyle, Key, Keymaps, SidebarAction};
use shelbi_app::settings::theme_gallery;
use shelbi_app::theme::{Appearance, ClientTheme, ThemePreference};
use shelbi_state::{AppIcon, UserConfig};
use shelbi_state::workflow_config::WorkflowConfig;
use shelbi_state::agents_config::AgentsConfig;

use super::keybindings::{KeysAction, KeysPage};
use crate::button::{self, Align, Button};
use crate::modal_form;
use crate::panel::{self, PAD};
use crate::table::{self, TableLine};
use crate::textbox::{self, Textbox};
use crate::theme::palette;

mod agent_editor;
mod agents;
pub(crate) mod issues;
pub(crate) mod machine_form;
pub(crate) mod properties;
mod ssh_layer;
mod theme_list;
mod tool_picker;
pub(crate) mod changelog;
pub(crate) mod docs;
pub(crate) mod phones;
mod workflow_editor;
mod workflows;
pub(crate) mod workspaces;

pub(crate) use agent_editor::{run_work as run_agent_work, AgentDone, AgentWork};
use agent_editor::{AgentEditorPage, Back as AgentBack, EditorAction as AgentAction, Landed as AgentLanded};
pub(crate) use agents::CommitJob;
use agents::{AgentsHit, AgentsPage, Outcome};
use issues::IssuesPage;
use changelog::ChangelogSettingsPage;
use docs::DocsPage;
use phones::PhonesSettingsPage;
use properties::PropertiesPage;
use ssh_layer::SshLayer;
use theme_list::ThemeList;
use tool_picker::ToolLayer;
pub(crate) use workflow_editor::{run_work, EditorDone, EditorWork};
use workflow_editor::{EditorAction, Landed, WorkflowEditorPage};
pub(crate) use workflows::EditFile;
#[cfg(test)]
pub(crate) use workflows::Item as WorkflowsItem;
use workflows::{Nav, WorkflowsPage};
use shelbi_app::settings::workspace_form::{self, Outcome as PoolOutcome};
use shelbi_app::settings::workspaces::PoolIndex;
use shelbi_core::pool::PoolError;
use workspaces::{Ask, Landed as PoolLanded, WorkspacesPage};

#[cfg(test)]
pub(crate) use workflow_editor::{Item as EditorItem, Text as EditorText};
#[cfg(test)]
pub(crate) use agent_editor::{Item as AgentItem, Text as AgentText};

/// Workflow `name`'s row on the Workflows page (the shell's tests select it).
#[cfg(test)]
pub(crate) fn workflows_item_workflow(name: &str) -> workflows::Item {
    workflows::Item::Workflow(name.to_string())
}

/// Status `id`'s row on the Workflows page.
#[cfg(test)]
pub(crate) fn workflows_item_status(id: &str) -> workflows::Item {
    workflows::Item::Status(id.to_string())
}

/// The pages the TUI offers. A follow-up page joins here once it draws.
pub(crate) const OFFERED: PageSet = PageSet::NONE
    .with(SettingsPage::General)
    .with(SettingsPage::Appearance)
    .with(SettingsPage::Keybindings)
    .with(SettingsPage::Terminal)
    .with(SettingsPage::Phones)
    .with(SettingsPage::Workspaces)
    .with(SettingsPage::Workflows)
    .with(SettingsPage::Agents)
    .with(SettingsPage::Orchestrator)
    .with(SettingsPage::Properties)
    .with(SettingsPage::Issues)
    .with(SettingsPage::Docs)
    .with(SettingsPage::Changelog)
    .with(SettingsPage::Navigation);

/// A page's background read the shell starts ([`SettingsShell::begin_page_load`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Load {
    /// The General summary.
    General(Ticket),
    /// The Keybindings page: `keys.yaml`.
    Keys(Ticket),
    /// The Workflows page: this project's workflow config.
    Workflows(Ticket, String),
    /// The Agents page's model: page `id`, for `project`.
    Agents { id: u64, ticket: Ticket, project: String },
    /// The Workspaces page: this project's pool.
    Workspaces(Ticket, String),
    /// The Orchestrator page: this project's workflow config (it carries
    /// `orchestrator.awareness:`).
    Orchestrator(Ticket, String),
    /// The Properties page: this project's workflow config (it carries the
    /// project YAML).
    Properties(Ticket, String),
    /// The Issues page: this project's workflow config (it carries the
    /// `issue_tracker:` block).
    Issues(Ticket, String),
    /// The Navigation page: this project's workflow config (it carries
    /// `nav:`).
    Navigation(Ticket, String),
}

/// Where keyboard focus sits inside Settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Region {
    Sidebar,
    Page,
}

/// A row the sidebar's keys stop on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Stop {
    Back,
    Page(SettingsPage),
    Switcher,
}

/// Where leaving the shown page goes (through the unsaved-edits prompt).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Leave {
    /// Out of Settings, back to what it was opened over.
    Back,
    /// Another page.
    Page(SettingsPage),
    /// Another project (the switcher, or the palette's switch).
    Project(String),
    /// Close the Agents page's shared-instructions editor, staying on the
    /// page.
    Editor,
}

/// What the shell does after a Settings key or click.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SettingsAction {
    /// Handled here; redraw.
    Stay,
    /// Leave Settings.
    Leave,
    /// Switch to this project (the prompt let it through).
    SwitchProject(String),
    /// Open the project switcher.
    OpenSwitcher,
    /// Run a registry effect (an Open in editor path, add project).
    Run(Effect),
    /// Load the shown page's data if it isn't loaded for this project.
    Load,
    /// Read the shown page's data again.
    Reload,
    /// The prompt's Save: start the page's save.
    Save,
    /// Write this preference to `config.yaml` (an immediate-save control).
    Write(Change),
    /// Save what the user chose for a machine's Tailscale SSH, off the UI
    /// thread ([`SettingsShell::ssh_chosen`] takes how that went).
    ChooseSsh(tailscale_ssh::Choice),
    /// Look for Tailscale again.
    LookForTailscale,
    /// Open this in the browser.
    OpenUrl(String),
    /// Copy this.
    Copy(String),
    /// Open this file in the user's editor (`config.yaml`, an agent's Edit
    /// YAML); the page reads again when the editor returns.
    EditFile(PathBuf),
    /// The Workflows page queued a save: start it off the UI thread
    /// ([`SettingsShell::begin_commit`]).
    Commit,
    /// The Issues page has work (a Linear read, a connection) to run off
    /// the UI thread
    /// ([`SettingsShell::take_tracker_work`]).
    TrackerWork,
    /// Run the GitHub Projects authorization prompt in the foreground.
    GrantGithubProjects,
    /// Workflows' Sync now: sync `project`'s status catalog from its
    /// tracker off the UI thread, then [`SettingsShell::statuses_synced`].
    SyncStatuses(String),
    /// Open workflow `name`'s editor, on status `status`'s row when given
    /// (an agent's workflow-status assignment): [`SettingsShell::open_editor`].
    EditWorkflow { name: String, status: Option<String> },
    /// The workflow editor has work to run off the UI thread
    /// ([`SettingsShell::take_editor_work`]).
    EditorWork,
    /// The agent editor has work to run off the UI thread
    /// ([`SettingsShell::take_agent_work`]).
    AgentWork,
    /// Edit YAML on the Workflows page: open a workflow config file in the
    /// user's editor, scaffolding it first when it is missing.
    EditYaml(EditFile),
    /// Write this change to `keys.yaml` off the UI thread (the Keybindings
    /// page), then hand the result to [`SettingsShell::keys_saved`].
    SaveKeys(KeysChange),
    /// Open `keys.yaml` in the user's editor.
    OpenKeys,
    /// The bindings in effect changed ([`SettingsShell::keymaps`]): the
    /// shell, its views, the palette and the hints take them.
    ApplyKeymaps,
    /// Run an Agents page save off the UI thread.
    CommitAgents(Box<CommitJob>),
    /// Say this on the shell's status line (a save for a project no longer
    /// shown failed).
    Status(String),
    /// Run a workspace request off the UI thread
    /// ([`SettingsShell::pool_finished`] takes its result).
    RunPool(Ticket, Box<workspace_form::Job>),
    /// Run a machine save off the UI thread
    /// ([`SettingsShell::machine_finished`] takes its result).
    RunMachine(Ticket, Box<shelbi_app::settings::machine_form::Job>),
    /// Run a machine form's readiness request off the UI thread
    /// ([`SettingsShell::check_finished`] takes its outcome).
    RunCheck(Box<workspaces::CheckJob>),
    /// Save the Orchestrator page's choice off the UI thread
    /// ([`SettingsShell::orchestrator_saved`] takes the result).
    SaveOrchestrator(Box<OrchestratorSave>),
    /// Restart `project`'s orchestrator off the UI thread
    /// ([`SettingsShell::orchestrator_restarted`] takes the result).
    RestartOrchestrator(Ticket, String),
    /// Save the Navigation page's toggle off the UI thread
    /// ([`SettingsShell::navigation_saved`] takes the result).
    SaveNavigation(Box<NavigationSave>),
    /// Save the Properties page's changes off the UI thread
    /// ([`SettingsShell::properties_saved`] takes the result).
    SaveProperties(Box<PropertiesSave>),
    /// The Documentation page has work (a read, a save, Sync now, Set up) to run off
    /// the UI thread ([`SettingsShell::take_docs_work`]).
    DocsWork,
    /// The Changelog page has work (the hub's answer, a switch) to run off
    /// the UI thread ([`SettingsShell::take_changelog_work`]).
    ChangelogWork,
    /// The Phones page has work (the list, a code, a removal) to run off
    /// the UI thread ([`SettingsShell::take_phones_work`]).
    PhonesWork,
}

/// The Properties page's save: `project`'s config with the edited
/// properties. Compared by its ticket and project (the config itself has no
/// equality).
#[derive(Debug, Clone)]
pub(crate) struct PropertiesSave {
    pub ticket: Ticket,
    pub project: String,
    pub config: WorkflowConfig,
}

impl PartialEq for PropertiesSave {
    fn eq(&self, other: &Self) -> bool {
        self.ticket == other.ticket && self.project == other.project
    }
}

impl Eq for PropertiesSave {}

/// What an Issues key or click asks for: the project's file for Edit as
/// YAML, or the page's work, if it has some.
fn issues_action(page: &mut IssuesPage) -> SettingsAction {
    if page.take_open_yaml() {
        return SettingsAction::Run(Effect::OpenEditor { target: EditTarget::Project });
    }
    if page.take_grant_projects() {
        return SettingsAction::GrantGithubProjects;
    }
    if page.work_due() {
        SettingsAction::TrackerWork
    } else {
        SettingsAction::Stay
    }
}

/// What a Documentation key or click asks for: the page's work, if it has some.
fn docs_action(page: &DocsPage) -> SettingsAction {
    if page.work_due() {
        SettingsAction::DocsWork
    } else {
        SettingsAction::Stay
    }
}

/// What a Changelog key or click asks for: the page's work, if it has some.
fn changelog_action(page: &ChangelogSettingsPage) -> SettingsAction {
    if page.work_due() {
        SettingsAction::ChangelogWork
    } else {
        SettingsAction::Stay
    }
}

/// What a Phones key or click asks for: the page's work, if it has some.
fn phones_action(page: &PhonesSettingsPage) -> SettingsAction {
    if page.work_due() {
        SettingsAction::PhonesWork
    } else {
        SettingsAction::Stay
    }
}

/// The Properties page's save to start, as an action.
fn save_properties(save: Option<(Ticket, String, WorkflowConfig)>) -> SettingsAction {
    match save {
        Some((ticket, project, config)) => SettingsAction::SaveProperties(Box::new(PropertiesSave { ticket, project, config })),
        None => SettingsAction::Stay,
    }
}

/// The Orchestrator page's save: `project`'s config with the new
/// `orchestrator.awareness:`. Compared by the project and the mode (the
/// config itself has no equality).
#[derive(Debug, Clone)]
pub(crate) struct OrchestratorSave {
    pub ticket: Ticket,
    pub project: String,
    pub config: WorkflowConfig,
}

impl PartialEq for OrchestratorSave {
    fn eq(&self, other: &Self) -> bool {
        self.ticket == other.ticket && self.project == other.project && self.config.awareness() == other.config.awareness()
    }
}

impl Eq for OrchestratorSave {}

/// The Navigation page's save: `project`'s config with the new `nav:`.
/// Compared by its ticket, project and views (the config itself has no
/// equality).
#[derive(Debug, Clone)]
pub(crate) struct NavigationSave {
    pub ticket: Ticket,
    pub project: String,
    pub config: WorkflowConfig,
}

impl PartialEq for NavigationSave {
    fn eq(&self, other: &Self) -> bool {
        self.ticket == other.ticket && self.project == other.project && self.config.nav() == other.config.nav()
    }
}

impl Eq for NavigationSave {}

/// A save the shell runs off the UI thread for the unsaved-edits prompt.
pub(crate) enum SaveStart {
    /// A blocking save (General's editor command).
    Work(Ticket, SaveWork),
    /// The Agents page's shared instructions, through its save queue.
    Commit(Box<CommitJob>),
}

/// What a page's focusable row does.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Does {
    Run(Effect),
    Reload,
    /// The mode's segmented control (←/→, or Enter for the next one).
    Mode,
    /// A mode's theme field: Enter opens the theme list on its section.
    Theme(Appearance),
    /// The app icon's segmented control (←/→, or Enter for the next one).
    AppIcon,
    /// A tool's picker (Editor, Diff tool): Enter opens its list.
    Tool(ToolSetting),
    /// The Default shell (Windows only): Enter or ←/→ step through the
    /// installed shells.
    DefaultShell,
    /// "Use Tailscale for machine status" (Enter or Space flips it, ←/→ turn
    /// it off and on).
    Tailscale,
    /// "Connect with Tailscale SSH", as the switch above it.
    TailscaleSsh,
    /// The Shelbi tag: Enter types it.
    TailscaleTag,
    /// A machine's Use it, in Tailscale SSH's table: Enter opens its menu, or
    /// asks about turning it on there. By [`tailscale_ssh::Machine::id`].
    SshMachine(String),
    /// Open the link to approve the sign-in to a machine.
    SshLink(ApprovalLink),
    /// Open a file in the editor.
    EditFile(PathBuf),
    /// One of the Orchestrator page's event delivery radio options (Enter
    /// picks it, ←/→ step the choice).
    Awareness(AwarenessMode),
    /// The Orchestrator page's Restart orchestrator.
    RestartOrchestrator,
    /// One of the Navigation page's toggles (Enter or Space flips it, ←/→
    /// turn it off and on, Shift+↑/↓ or Alt+↑/↓ move its row).
    NavToggle(NavView),
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct PageAction {
    label: String,
    note: Option<String>,
    does: Does,
}

/// What a click at a recorded rect hits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Hit {
    Stop(Stop),
    Action(usize),
    /// A mode's theme field: opens the theme list on its section.
    Theme(Appearance),
    /// A mode's segment.
    Mode(ThemePreference),
    /// An app icon's segment.
    AppIcon(AppIcon),
    PromptSave,
    PromptDiscard,
    PromptCancel,
    /// Something on the Agents page.
    Agents(AgentsHit),
}

/// A blocking save the shell runs off the UI thread: the config as written
/// when it wrote `config.yaml`.
pub(crate) type SaveWork = Box<dyn FnOnce() -> Result<Option<UserConfig>, String> + Send>;

/// Writes one preference change to `config.yaml` (blocking; run off the UI
/// thread): [`Change::write`] in production, a fixture in tests.
pub(crate) type ConfigWriter = Arc<dyn Fn(&Change) -> Result<UserConfig, String> + Send + Sync>;

/// The prompt's buttons, left to right.
const PROMPT_BUTTONS: [&str; 3] = ["Save", "Discard", "Cancel"];

/// The leave dialog's key hint.
pub(crate) const LEAVE_HINT: &str = "←→ choose · ⏎ press · s save · d discard · Esc cancel";

/// The leave dialog's buttons as drawn, Cancel, Discard and Save (Primary)
/// left to right, each with its index in [`PROMPT_BUTTONS`]; `choice` (an
/// index there) has the keyboard.
pub(crate) fn leave_buttons(choice: usize, enabled: bool) -> Vec<(Button<'static>, usize)> {
    [2usize, 1, 0]
        .into_iter()
        .map(|i| {
            let b = if i == 0 { Button::primary(PROMPT_BUTTONS[i]) } else { Button::secondary(PROMPT_BUTTONS[i]) };
            (b.focused(enabled && i == choice).enabled(enabled), i)
        })
        .collect()
}

/// The TUI's glyph for a page's row (the sidebar's emoji nav style).
fn page_glyph(page: SettingsPage) -> &'static str {
    match page {
        SettingsPage::General => "🔧",
        SettingsPage::Appearance => "🎨",
        SettingsPage::Keybindings => "🔤",
        SettingsPage::Terminal => "💻",
        SettingsPage::Phones => "📱",
        SettingsPage::Workspaces => "📁",
        SettingsPage::Workflows => "📑",
        SettingsPage::Agents => "🤖",
        SettingsPage::Orchestrator => "📡",
        SettingsPage::Properties => "📋",
        SettingsPage::Issues => "🎫",
        SettingsPage::Docs => "📖",
        SettingsPage::Changelog => "🚀",
        SettingsPage::Navigation => "🧭",
    }
}

/// What Settings draws that isn't its own state.
pub(crate) struct Chrome<'a> {
    /// The shown project's name, on the switcher.
    pub project_label: &'a str,
    /// The shell's status line, shown above the key hints.
    pub status: Option<&'a str>,
    /// The user's keymaps, for the hints.
    pub keymaps: &'a Keymaps,
    pub style: DisplayStyle,
    /// Whether a project is open (the project pages need one).
    pub has_project: bool,
    /// Where the pointer is (`None`: off the window, or under an overlay),
    /// for the tables' hover.
    pub pointer: Option<(u16, u16)>,
}

/// Settings' state. One per shell: it outlives a visit, so Settings reopens
/// on the page last shown.
pub(crate) struct SettingsShell {
    nav: SettingsNav,
    region: Region,
    stop: Stop,
    /// The General page's summary, loaded per project.
    general: Job<GeneralSummary>,
    /// The General page's appearance and tool controls.
    form: GeneralForm,
    /// The tool pickers' list or Browse prompt, over the General page.
    tools: ToolLayer,
    /// When to look for Tailscale, for General's group and Workspaces' line.
    tailscale: Watch,
    /// The machines' Tailscale SSH, in that group.
    ssh: SshTable,
    /// A machine's menu or the Tailscale SSH dialog, over the General page.
    ssh_layer: SshLayer,
    /// A theme loaded or saved that the shell hasn't applied yet.
    theme_out: Option<ClientTheme>,
    /// Theme's list over the General page, while it shows.
    themes: ThemeList,
    /// Change Theme… asked for the list before `config.yaml` read: it
    /// opens when the read lands.
    themes_pending: bool,
    /// The section the pending list opens on.
    themes_section: Option<Appearance>,
    /// The Workflows page.
    workflows: WorkflowsPage,
    /// The Keybindings page. It holds the bindings in effect for the whole
    /// shell (seeded at launch), so it lives whether or not Settings shows.
    keys: KeysPage,
    /// The Agents page, for the shown project.
    agents: AgentsPage,
    /// The id the next project's Agents page gets.
    next_agents_id: u64,
    /// Agents pages a project switch replaced while a save ran: the shell
    /// finishes their queued saves (nothing shows them).
    retired: Vec<(u64, shelbi_app::settings::agents::AgentsState)>,
    /// The Workspaces page, loaded per project.
    workspaces: WorkspacesPage,
    /// The Orchestrator page, and its read, save and restart (each keyed by
    /// the project it was for, so one for a project no longer shown drops).
    orchestrator: OrchestratorForm,
    orch_load: Job<()>,
    orch_save: Job<()>,
    orch_restart: Job<()>,
    /// The Navigation page, and its read and save (keyed by project, as the
    /// Orchestrator page's are).
    navigation: NavigationForm,
    nav_load: Job<()>,
    nav_save: Job<()>,
    /// The Properties page, loaded per project.
    properties: PropertiesPage,
    /// The leave prompt's Save is the Properties page's typed field.
    prompt_properties: bool,
    /// The Issues page, loaded per project.
    issues: IssuesPage,
    /// The Documentation page, loaded per project.
    docs: DocsPage,
    changelog: ChangelogSettingsPage,
    /// The Phones page: this computer's, whichever project is shown.
    phones: PhonesSettingsPage,
    /// The page's text start column at the last draw (editor clicks).
    page_x: u16,
    /// The workflow editor, while it shows (over both columns).
    editor: Option<WorkflowEditorPage>,
    /// The agent editor, while it shows (over both columns; never with the
    /// workflow editor).
    agent_editor: Option<AgentEditorPage>,
    /// The page's selected action row and scroll offset.
    action: usize,
    scroll: u16,
    /// The unsaved-edits prompt, and its focused button.
    guard: LeaveGuard<Leave>,
    prompt_choice: usize,
    /// The save the prompt started.
    save: Job<()>,
    /// Why the last save failed, shown on the page.
    save_error: Option<String>,
    /// Completions dropped as stale (a project or request moved on first).
    dropped: usize,
    /// Rects from the last draw, for clicks.
    hits: Vec<(Rect, Hit)>,
    /// Each drawn table line's rect and its row, from the last draw: what
    /// the pointer lights.
    hover_rects: Vec<(Rect, HoverKey)>,
    /// The table row drawn lit for the pointer at the last draw.
    hover_shown: Option<HoverKey>,
    /// The buttons the last draw left on screen, and the one it lit under
    /// the pointer.
    buttons: Vec<Rect>,
    button_lit: Option<Rect>,
    /// Whether a project was open at the last draw.
    has_project: bool,
    /// Unsaved edits a test injects (General edits nothing yet): `Some` is
    /// dirty, and its value is what the save returns.
    #[cfg(test)]
    pub(crate) test_edits: Option<Result<(), String>>,
}

impl Default for SettingsShell {
    fn default() -> Self {
        let nav = SettingsNav::new(OFFERED);
        SettingsShell {
            stop: Stop::Page(nav.page()),
            nav,
            region: Region::Sidebar,
            general: Job::default(),
            form: GeneralForm::default(),
            tools: ToolLayer::default(),
            tailscale: Watch::default(),
            ssh: SshTable::default(),
            ssh_layer: SshLayer::default(),
            theme_out: None,
            themes: ThemeList::default(),
            themes_pending: false,
            themes_section: None,
            workflows: WorkflowsPage::default(),
            keys: KeysPage::new(None),
            agents: AgentsPage::new(0, None),
            next_agents_id: 1,
            retired: Vec::new(),
            workspaces: WorkspacesPage::default(),
            orchestrator: OrchestratorForm::default(),
            orch_load: Job::default(),
            orch_save: Job::default(),
            orch_restart: Job::default(),
            navigation: NavigationForm::default(),
            nav_load: Job::default(),
            nav_save: Job::default(),
            properties: PropertiesPage::default(),
            prompt_properties: false,
            issues: IssuesPage::default(),
            docs: DocsPage::default(),
            changelog: ChangelogSettingsPage::default(),
            phones: PhonesSettingsPage::default(),
            page_x: 0,
            editor: None,
            agent_editor: None,
            action: 0,
            scroll: 0,
            guard: LeaveGuard::default(),
            prompt_choice: 0,
            save: Job::default(),
            save_error: None,
            dropped: 0,
            hits: Vec::new(),
            hover_rects: Vec::new(),
            hover_shown: None,
            buttons: Vec::new(),
            button_lit: None,
            has_project: false,
            #[cfg(test)]
            test_edits: None,
        }
    }
}

impl SettingsShell {
    #[cfg(test)]
    pub(crate) fn page(&self) -> SettingsPage {
        self.nav.page()
    }

    #[cfg(test)]
    pub(crate) fn region(&self) -> Region {
        self.region
    }

    #[cfg(test)]
    pub(crate) fn stop(&self) -> Stop {
        self.stop
    }

    #[cfg(test)]
    pub(crate) fn dropped(&self) -> usize {
        self.dropped
    }

    #[cfg(test)]
    pub(crate) fn general(&self) -> &Job<GeneralSummary> {
        &self.general
    }

    #[cfg(test)]
    pub(crate) fn workflows(&self) -> &WorkflowsPage {
        &self.workflows
    }

    #[cfg(test)]
    pub(crate) fn workflows_mut(&mut self) -> &mut WorkflowsPage {
        &mut self.workflows
    }

    #[cfg(test)]
    pub(crate) fn form(&self) -> &GeneralForm {
        &self.form
    }

    #[cfg(test)]
    pub(crate) fn keys(&self) -> &KeysPage {
        &self.keys
    }

    #[cfg(test)]
    pub(crate) fn agents_page(&self) -> &AgentsPage {
        &self.agents
    }

    #[cfg(test)]
    pub(crate) fn workspaces(&self) -> &WorkspacesPage {
        &self.workspaces
    }

    #[cfg(test)]
    pub(crate) fn workspaces_mut(&mut self) -> &mut WorkspacesPage {
        &mut self.workspaces
    }

    #[cfg(test)]
    pub(crate) fn orchestrator(&self) -> &OrchestratorForm {
        &self.orchestrator
    }

    #[cfg(test)]
    pub(crate) fn navigation(&self) -> &NavigationForm {
        &self.navigation
    }

    #[cfg(test)]
    pub(crate) fn properties(&self) -> &PropertiesPage {
        &self.properties
    }

    #[cfg(test)]
    pub(crate) fn issues(&self) -> &IssuesPage {
        &self.issues
    }

    #[cfg(test)]
    pub(crate) fn docs(&self) -> &DocsPage {
        &self.docs
    }

    #[cfg(test)]
    pub(crate) fn changelog(&self) -> &ChangelogSettingsPage {
        &self.changelog
    }

    #[cfg(test)]
    pub(crate) fn phones_mut(&mut self) -> &mut PhonesSettingsPage {
        &mut self.phones
    }

    #[cfg(test)]
    pub(crate) fn phones(&self) -> &shelbi_app::settings::phones::PhonesPage {
        self.phones.page()
    }

    #[cfg(test)]
    pub(crate) fn retired(&self) -> usize {
        self.retired.len()
    }

    pub(crate) fn keys_mut(&mut self) -> &mut KeysPage {
        &mut self.keys
    }

    /// The bindings in effect.
    pub(crate) fn keymaps(&self) -> &Keymaps {
        self.keys.keymaps()
    }

    /// Whether the Keybindings page shows with the keyboard.
    fn keys_focused(&self) -> bool {
        self.nav.page() == SettingsPage::Keybindings && self.region == Region::Page
    }

    /// Whether `k` should reach Settings ahead of the shell's own chords
    /// (the palette, the focus moves): a capture takes every key, the
    /// search plain typing.
    pub(crate) fn takes_key_first(&self, k: &KeyEvent) -> bool {
        self.guard.prompt().is_none() && self.keys_focused() && self.keys.takes_key_first(k)
    }

    #[cfg(test)]
    pub(crate) fn prompting(&self) -> bool {
        self.guard.prompt().is_some() || self.guard.leaving_after_save()
    }

    /// Settings opened: on the last page, the selection on its row, the keys
    /// on the sidebar. Opened for one `page` (Connect to an Issue tracker's
    /// Issues), the keys go to that page instead.
    pub(crate) fn open(&mut self, page: Option<SettingsPage>) {
        self.nav.open(page);
        self.stop = Stop::Page(self.nav.page());
        self.region = if page.is_some_and(|p| p == self.nav.page()) { Region::Page } else { Region::Sidebar };
        self.guard.cancel();
        self.save_error = None;
        self.form.cancel_edit();
        self.form.clear_status();
        self.tailscale.ask();
        self.orchestrator.clear_status();
        self.navigation.clear_status();
        self.tools.close();
        self.close_theme_list();
        self.workflows.close_modal();
        self.keys.blur();
        if self.nav.page() == SettingsPage::Workspaces {
            self.workspaces.shown();
        }
    }

    /// Settings closed: anything the Keybindings page held open ends, an
    /// open workspace form's draft goes (a request it sent still lands), and
    /// the Workspaces page stops probing.
    pub(crate) fn close(&mut self) {
        self.close_theme_list();
        self.ssh_layer.close();
        self.keys.blur();
        self.workspaces.hidden();
    }

    pub(crate) fn set_region(&mut self, region: Region) {
        if region != self.region {
            self.keys.blur();
        }
        self.region = region;
    }

    /// Whether the shown page holds unsaved edits.
    fn dirty(&self) -> bool {
        #[cfg(test)]
        if self.test_edits.is_some() {
            return true;
        }
        self.form.dirty()
            || self.properties.dirty()
            || self.agents.dirty()
            || self.editor.as_ref().is_some_and(WorkflowEditorPage::is_dirty)
            || self.agent_editor.as_ref().is_some_and(AgentEditorPage::is_dirty)
    }

    /// Whether an editor's save, duplicate or delete is running.
    fn editor_busy(&self) -> bool {
        self.editor.as_ref().is_some_and(WorkflowEditorPage::busy)
            || self.agent_editor.as_ref().is_some_and(AgentEditorPage::busy)
    }

    // --- the workflow editor -------------------------------------------------

    #[cfg(test)]
    pub(crate) fn editor(&self) -> Option<&WorkflowEditorPage> {
        self.editor.as_ref()
    }

    #[cfg(test)]
    pub(crate) fn editor_mut(&mut self) -> Option<&mut WorkflowEditorPage> {
        self.editor.as_mut()
    }

    /// Whether Settings draws over both columns (the workflow editor, like
    /// the desktop's, hides the settings sidebar): the shell paints no
    /// divider and starts no sidebar drag then.
    pub(crate) fn covers_columns(&self) -> bool {
        self.editor.is_some() || self.agent_editor.is_some()
    }

    /// Open workflow `name` of `project` in the editor, on Settings ▸
    /// Workflows (Back returns there), with status `status`'s row selected
    /// when given. The draft shows at once when the Workflows page has the
    /// project's config; a read starts either way.
    pub(crate) fn open_editor(&mut self, project: Option<&str>, name: &str, status: Option<String>) -> SettingsAction {
        let Some(project) = project else {
            return SettingsAction::Stay;
        };
        if self.nav.show(SettingsPage::Workflows) {
            self.action = 0;
            self.scroll = 0;
        }
        self.stop = Stop::Page(SettingsPage::Workflows);
        self.region = Region::Page;
        self.workflows.close_modal();
        let config = self.workflows.state().filter(|s| s.project() == project).and_then(|s| s.config());
        self.agent_editor = None;
        self.editor = Some(WorkflowEditorPage::open(project, name, config, status));
        SettingsAction::EditorWork
    }

    // --- the agent editor ----------------------------------------------------

    #[cfg(test)]
    pub(crate) fn agent_editor(&self) -> Option<&AgentEditorPage> {
        self.agent_editor.as_ref()
    }

    #[cfg(test)]
    pub(crate) fn agent_editor_mut(&mut self) -> Option<&mut AgentEditorPage> {
        self.agent_editor.as_mut()
    }

    /// Open agent `name` of `project` in the agent editor, on Settings ▸
    /// Agents (Back returns there, to its row). The draft shows at once
    /// when the Agents page has the project's agents; a read starts either
    /// way.
    pub(crate) fn open_agent_editor(&mut self, project: Option<&str>, name: &str) -> SettingsAction {
        let Some(project) = project else {
            return SettingsAction::Stay;
        };
        if self.nav.show(SettingsPage::Agents) {
            self.action = 0;
            self.scroll = 0;
        }
        self.stop = Stop::Page(SettingsPage::Agents);
        self.region = Region::Page;
        self.agents.close_menu();
        let config = (self.agents.project() == Some(project)).then(|| self.agents.state().config()).flatten();
        self.editor = None;
        self.agent_editor = Some(AgentEditorPage::open(project, name, config));
        SettingsAction::AgentWork
    }

    /// The agent editor's work to run now (the shell runs it off the UI
    /// thread and hands it back to [`Self::agent_landed`]).
    pub(crate) fn take_agent_work(&mut self) -> Option<(Ticket, AgentWork)> {
        self.agent_editor.as_mut()?.take_work()
    }

    /// The agent editor's work landed. Returns what to do next, and
    /// whether it wrote the files.
    pub(crate) fn agent_landed(&mut self, ticket: &Ticket, done: AgentDone) -> (SettingsAction, bool) {
        let Some(landed) = self.agent_editor.as_mut().and_then(|e| e.landed(ticket, done)) else {
            self.dropped += 1;
            return (SettingsAction::Stay, false);
        };
        let settings_save = self.guard.leaving_after_save();
        let busy = self.agent_editor.as_ref().is_some_and(AgentEditorPage::busy);
        match landed {
            AgentLanded::Stay => {
                if settings_save && !busy {
                    self.guard.saved(false);
                }
                (SettingsAction::Stay, false)
            }
            AgentLanded::Wrote => {
                // An agent saved, duplicated or renamed: the General
                // summary's count is read again when next shown.
                self.general.reset();
                if settings_save {
                    if let Some(leave) = self.guard.saved(true) {
                        return (self.go(leave), true);
                    }
                }
                // The Agents index under the editor reads again.
                (SettingsAction::Reload, true)
            }
            AgentLanded::Then(leave) => {
                self.general.reset();
                let action = match self.agent_editor.as_mut() {
                    Some(editor) => editor.then(leave),
                    None => AgentAction::Stay,
                };
                let next = self.route_agent(action);
                let next = if next == SettingsAction::Stay { SettingsAction::Reload } else { next };
                (next, true)
            }
            AgentLanded::Close { wrote, notice } => {
                if wrote {
                    self.general.reset();
                }
                self.agent_editor = None;
                if let Some(notice) = notice {
                    self.agents.set_notice(notice);
                }
                (SettingsAction::Reload, wrote)
            }
        }
    }

    /// Carry out what the agent editor asked.
    fn route_agent(&mut self, action: AgentAction) -> SettingsAction {
        match action {
            AgentAction::Stay => SettingsAction::Stay,
            AgentAction::Work => SettingsAction::AgentWork,
            AgentAction::Close(back) => {
                self.agent_editor = None;
                self.region = Region::Page;
                self.stop = Stop::Page(SettingsPage::Agents);
                self.agents.select_after_load(back);
                SettingsAction::Reload
            }
            AgentAction::OpenWorkflow { name, status } => {
                // The agent editor goes; closing the workflow editor lands
                // on Workflows (as on the desktop).
                self.agent_editor = None;
                SettingsAction::EditWorkflow { name, status }
            }
            AgentAction::ShowWorkflows => {
                self.agent_editor = None;
                self.go(Leave::Page(SettingsPage::Workflows))
            }
            AgentAction::EditFile(path) => SettingsAction::EditFile(path),
        }
    }

    /// The editor's work to run now (the shell runs it off the UI thread and
    /// hands it back to [`Self::editor_landed`]).
    pub(crate) fn take_editor_work(&mut self) -> Option<(Ticket, EditorWork)> {
        self.editor.as_mut()?.take_work()
    }

    /// Read the editor's files again (back from the user's editor, Settings
    /// reopened): only for the project it edits; the draft takes them only
    /// if it holds no edits when they land.
    pub(crate) fn reload_editor(&mut self, project: Option<&str>) {
        match self.editor.as_mut() {
            Some(editor) if Some(editor.project()) == project => editor.reload(),
            Some(_) => self.editor = None,
            None => {}
        }
        match self.agent_editor.as_mut() {
            Some(editor) if Some(editor.project()) == project => editor.reload(),
            Some(_) => self.agent_editor = None,
            None => {}
        }
    }

    /// Settings shows (again) for `project`: an editor left open for
    /// another project goes.
    pub(crate) fn project_shown(&mut self, project: Option<&str>) {
        if self.editor.as_ref().is_some_and(|e| Some(e.project()) != project) {
            self.editor = None;
        }
        if self.agent_editor.as_ref().is_some_and(|e| Some(e.project()) != project) {
            self.agent_editor = None;
        }
    }

    /// The editor's work landed. Returns what to do next, and whether it
    /// wrote the files (the shell refreshes the board then).
    pub(crate) fn editor_landed(&mut self, ticket: &Ticket, done: EditorDone) -> (SettingsAction, bool) {
        let Some(landed) = self.editor.as_mut().and_then(|e| e.landed(ticket, done)) else {
            self.dropped += 1;
            return (SettingsAction::Stay, false);
        };
        // A save Settings' own prompt started (a project switch) goes on
        // once it lands, or stays when it failed.
        let settings_save = self.guard.leaving_after_save();
        let busy = self.editor.as_ref().is_some_and(WorkflowEditorPage::busy);
        match landed {
            Landed::Stay => {
                if settings_save && !busy {
                    self.guard.saved(false);
                }
                (SettingsAction::Stay, false)
            }
            Landed::Wrote => {
                if settings_save {
                    if let Some(leave) = self.guard.saved(true) {
                        return (self.go(leave), true);
                    }
                }
                // The Workflows index under the editor reads again.
                (SettingsAction::Reload, true)
            }
            Landed::Then(leave) => {
                let action = match self.editor.as_mut() {
                    Some(editor) => editor.then(leave),
                    None => EditorAction::Stay,
                };
                let next = self.route_editor(action);
                let next = if next == SettingsAction::Stay { SettingsAction::Reload } else { next };
                (next, true)
            }
            Landed::Close { wrote, notice } => {
                self.close_editor(false);
                if let Some(notice) = notice {
                    self.workflows.set_error(Target::Page, notice);
                }
                (SettingsAction::Reload, wrote)
            }
        }
    }

    /// Carry out what the editor asked.
    fn route_editor(&mut self, action: EditorAction) -> SettingsAction {
        match action {
            EditorAction::Stay => SettingsAction::Stay,
            EditorAction::Work => SettingsAction::EditorWork,
            EditorAction::Close => {
                self.close_editor(false);
                SettingsAction::Reload
            }
            EditorAction::ManageStatuses => {
                self.close_editor(true);
                SettingsAction::Reload
            }
            EditorAction::EditYaml(file) => SettingsAction::EditYaml(file),
        }
    }

    /// Close the editor, back to the Workflows page: its workflow's row
    /// selected, or the first status (Manage project statuses).
    fn close_editor(&mut self, statuses: bool) {
        let Some(editor) = self.editor.take() else {
            return;
        };
        self.region = Region::Page;
        self.stop = Stop::Page(SettingsPage::Workflows);
        if statuses {
            self.workflows.select_after_load(workflows::Select::FirstStatus);
        } else {
            self.workflows.select_after_load(workflows::Select::Workflow(editor.name().to_string()));
        }
    }

    /// The shown page's save, if it has anything to save: the shared
    /// instructions' editor saves through the Agents page's queue.
    pub(crate) fn begin_save(&mut self, project: Option<&str>, writer: &ConfigWriter) -> Option<SaveStart> {
        #[cfg(test)]
        if let Some(result) = self.test_edits.clone() {
            let ticket = self.save.begin(project);
            return Some(SaveStart::Work(ticket, Box::new(move || result.map(|()| None))));
        }
        // General: the editor command typed but not committed.
        if self.form.dirty() {
            if let Some(change) = self.form.commit_edit() {
                let ticket = self.save.begin(project);
                let writer = writer.clone();
                return Some(SaveStart::Work(ticket, Box::new(move || writer(&change).map(Some))));
            }
        }
        // Properties: a field typed but not committed.
        if self.properties.dirty() {
            if let (Some(config), Some(project)) = (self.properties.commit_for_prompt(), project) {
                let ticket = self.save.begin(Some(project));
                let project = project.to_string();
                self.prompt_properties = true;
                return Some(SaveStart::Work(
                    ticket,
                    Box::new(move || {
                        let store = shelbi_app::settings::store::Local { project };
                        shelbi_app::settings::properties::save(&store, &config).map(|_| None)
                    }),
                ));
            }
        }
        if self.agents.dirty() {
            // A save queued behind one in flight starts when that lands.
            return self.agents.save_shared().map(|job| SaveStart::Commit(Box::new(job)));
        }
        self.guard.forget_save();
        None
    }

    /// Whether a save the prompt started is still running.
    fn prompt_saving(&self) -> bool {
        self.save.running()
            || (self.guard.leaving_after_save()
                && (self.agents.state().saving() || self.editor_busy()))
    }

    /// A save landed. Returns where to go when the prompt's Save started it
    /// and it worked.
    pub(crate) fn saved(&mut self, ticket: &Ticket, result: Result<Option<UserConfig>, String>) -> SettingsAction {
        let ok = result.is_ok();
        if !self.save.complete(ticket, result.clone().map(|_| ())) {
            self.dropped += 1;
            return SettingsAction::Stay;
        }
        if std::mem::take(&mut self.prompt_properties) {
            self.properties.prompt_saved(result.clone().map(|_| ()));
        }
        match result {
            Ok(written) => {
                self.save_error = None;
                if let Some(cfg) = written {
                    self.config_written(Ok(cfg));
                }
                #[cfg(test)]
                {
                    self.test_edits = None;
                }
            }
            // The form says why its own save failed.
            Err(e) if self.form.saving() => self.config_written(Err(e)),
            Err(e) => self.save_error = Some(e),
        }
        match self.guard.saved(ok) {
            Some(leave) => self.go(leave),
            None => SettingsAction::Stay,
        }
    }

    /// Drop the shown page's edits (the prompt's Discard).
    fn discard_edits(&mut self) {
        #[cfg(test)]
        {
            self.test_edits = None;
        }
        self.form.cancel_edit();
        self.properties.cancel_typing();
        self.issues.cancel_typing();
        self.docs.cancel_typing();
        self.changelog.cancel_typing();
        self.agents.close_editor();
        if let Some(editor) = self.editor.as_mut() {
            editor.discard_for_settings();
        }
        if let Some(editor) = self.agent_editor.as_mut() {
            editor.discard_for_settings();
        }
        self.save_error = None;
    }

    /// A preference write landed: the form takes it, and a theme it saved is
    /// handed to the shell to apply.
    pub(crate) fn config_written(&mut self, result: Result<UserConfig, String>) {
        let theme_save = matches!(self.form.pending(), Some(Change::Theme(_)));
        if result.is_ok() && self.form.pending().is_some_and(Change::is_tailscale_switch) {
            self.tailscale.ask();
        }
        let written = self.keep_row(|s| s.form.saved_result(result));
        match written {
            Some(theme) => self.theme_out = Some(theme),
            // A theme kept from the list was painted before its save: a
            // failed save puts back what the file holds.
            None if theme_save => self.theme_out = Some(self.form.client_theme()),
            None => {}
        }
    }

    /// Change Theme…: the theme list over the Appearance page, on the
    /// theme in effect (once `config.yaml` reads, if it hasn't yet).
    pub(crate) fn open_theme_list(&mut self) {
        self.open_theme_list_on(None);
    }

    /// The theme list over the Appearance page, its cursor on `section`'s
    /// theme (else the painted section's).
    fn open_theme_list_on(&mut self, section: Option<Appearance>) {
        if self.nav.page() != SettingsPage::Appearance {
            return;
        }
        self.region = Region::Page;
        let field = Does::Theme(section.unwrap_or_else(crate::theme::appearance));
        if let Some(i) = self.actions().iter().position(|a| a.does == field) {
            self.action = i;
        }
        self.form.cancel_edit();
        self.tools.close();
        self.themes_section = section;
        let omarchy = crate::theme::omarchy_active();
        self.themes_pending =
            !self.themes.open(&self.form, &crate::theme::environment(), omarchy.as_ref(), section);
    }

    /// Close Theme's list, putting back what it previewed.
    fn close_theme_list(&mut self) {
        self.themes_pending = false;
        if let Some(original) = self.themes.close() {
            self.theme_out = Some(original);
        }
    }

    /// A key or click on Theme's list: paint its preview, save what it
    /// kept.
    fn theme_outcome(&mut self, out: theme_list::Outcome) -> SettingsAction {
        if let Some(theme) = out.install {
            self.theme_out = Some(theme);
        }
        write(out.write)
    }

    /// Theme's list (the shell's tests read it).
    #[cfg(test)]
    pub(crate) fn theme_list(&self) -> &ThemeList {
        &self.themes
    }

    /// The installed editors and diff tools were detected (off the UI
    /// thread): the pickers list them.
    pub(crate) fn tools_detected(&mut self, detected: shelbi_state::tools::DetectedTools) {
        self.form.set_detected(detected);
        self.tools.detected(&self.form);
    }

    /// Whether to look for Tailscale now, for the shown page. The shell runs
    /// the look off the UI thread and hands back what it found.
    pub(crate) fn begin_tailscale(&mut self, now: std::time::Instant) -> bool {
        matches!(self.nav.page(), SettingsPage::General | SettingsPage::Workspaces) && self.tailscale.begin(now)
    }

    /// A look for Tailscale ended (`None`: it couldn't look).
    pub(crate) fn tailscale_read(&mut self, now: std::time::Instant, reading: Option<Reading>) {
        self.tailscale.landed(now, reading.as_ref());
        if let Some(reading) = reading {
            self.keep_row(|s| {
                s.form.set_found(reading.found);
                s.ssh.set_machines(reading.machines);
            });
        }
    }

    /// Look for Tailscale as soon as it can.
    pub(crate) fn ask_for_tailscale(&mut self) {
        self.tailscale.ask();
    }

    /// What reaches a machine's Tailscale SSH from here.
    pub(crate) fn ssh_actions(&self) -> Arc<dyn SshActions> {
        self.ssh_layer.actions.clone()
    }

    #[cfg(test)]
    pub(crate) fn set_ssh_actions(&mut self, actions: Arc<dyn SshActions>) {
        self.ssh_layer.actions = actions;
    }

    /// How many rows down the page the action called `label` is.
    #[cfg(test)]
    pub(crate) fn focus_on(&self, label: &str) -> Option<usize> {
        self.actions().iter().position(|a| a.label == label)
    }

    /// The choice for a machine was saved, or why not.
    pub(crate) fn ssh_chosen(&mut self, result: Result<(), String>) {
        self.keep_row(|s| s.ssh.chosen(result));
        self.tailscale.ask();
    }

    /// The Tailscale SSH dialog may have moved on. Whether to draw again.
    pub(crate) fn poll_ssh(&mut self) -> bool {
        self.ssh_layer.poll()
    }

    /// Whether a look for Tailscale is in flight (the shell's tests).
    #[cfg(test)]
    pub(crate) fn looking_for_tailscale(&self) -> bool {
        self.tailscale.is_looking()
    }

    /// Run `change`, which may add or remove page rows (the Tailscale group
    /// comes and goes), and keep the focus on the row it was on.
    fn keep_row<R>(&mut self, change: impl FnOnce(&mut Self) -> R) -> R {
        let on = self.actions().into_iter().nth(self.action).map(|a| a.does);
        let out = change(self);
        let now = self.actions();
        self.action = on
            .and_then(|does| now.iter().position(|a| a.does == does))
            .unwrap_or_else(|| self.action.min(now.len().saturating_sub(1)));
        self.workspaces.set_tailscale(self.form.tailscale_in_use());
        out
    }

    /// The tool pickers' layer (the shell's tests read it).
    #[cfg(test)]
    pub(crate) fn tool_layer(&self) -> &ToolLayer {
        &self.tools
    }

    /// The theme `config.yaml` now holds, once, when a load or a save brought
    /// it in: the shell applies it to every surface.
    pub(crate) fn take_theme(&mut self) -> Option<ClientTheme> {
        self.theme_out.take()
    }

    /// A paste (or a dropped file's path) while Settings shows: into the
    /// Keybindings search, the editor command, the workflow name or the
    /// workspace form field being typed, else nowhere. Returns whether a field took it.
    pub(crate) fn paste(&mut self, text: &str) -> bool {
        if let Some(editor) = self.editor.as_mut() {
            return editor.paste(text);
        }
        if let Some(editor) = self.agent_editor.as_mut() {
            return editor.paste(text);
        }
        if self.nav.page() == SettingsPage::Keybindings {
            return self.keys_focused() && self.keys.paste(text);
        }
        if self.nav.page() == SettingsPage::Workflows {
            return self.workflows.paste(text);
        }
        if self.nav.page() == SettingsPage::Agents {
            return self.region == Region::Page && self.guard.prompt().is_none() && self.agents.paste(text);
        }
        if self.nav.page() == SettingsPage::Workspaces {
            return self.workspaces.paste(text);
        }
        if self.nav.page() == SettingsPage::Properties {
            return self.region == Region::Page && self.properties.paste(text);
        }
        if self.nav.page() == SettingsPage::Issues {
            return self.region == Region::Page && self.issues.paste(text);
        }
        if self.nav.page() == SettingsPage::Docs {
            return self.region == Region::Page && self.docs.paste(text);
        }
        if self.nav.page() == SettingsPage::Changelog {
            return self.region == Region::Page && self.changelog.paste(text);
        }
        if self.tools.paste(text) {
            return true;
        }
        match self.form.draft_mut() {
            Some(field) if self.region == Region::Page => {
                field.paste(text);
                true
            }
            _ => false,
        }
    }

    /// Ask to leave for `leave`: through the prompt when the page is dirty.
    pub(crate) fn request(&mut self, leave: Leave) -> SettingsAction {
        if self.editor_busy() {
            // The editor's save, duplicate or delete is running: wait for it.
            return SettingsAction::Stay;
        }
        if leave == Leave::Page(self.nav.page()) && self.editor.is_none() && self.agent_editor.is_none() {
            // Already shown: just put the selection back on its row.
            self.stop = Stop::Page(self.nav.page());
            return SettingsAction::Stay;
        }
        let dirty = self.dirty();
        match self.guard.leave(leave, dirty) {
            Some(leave) => self.go(leave),
            None => {
                self.prompt_choice = 0;
                SettingsAction::Stay
            }
        }
    }

    /// Carry out a leave the prompt let through.
    fn go(&mut self, leave: Leave) -> SettingsAction {
        if leave != Leave::Editor {
            // Leaving the page: an editor left open (with nothing unsaved,
            // or the prompt let it go) closes.
            self.agents.close_editor();
        }
        match leave {
            Leave::Back => SettingsAction::Leave,
            Leave::Page(page) => {
                self.editor = None;
                self.agent_editor = None;
                self.keys.blur();
                let from = self.nav.page();
                if self.nav.show(page) {
                    self.stop = Stop::Page(page);
                    self.action = 0;
                    self.scroll = 0;
                    if from == SettingsPage::Workspaces {
                        self.workspaces.hidden();
                    }
                    if page == SettingsPage::Workspaces {
                        self.workspaces.shown();
                    }
                }
                SettingsAction::Load
            }
            Leave::Project(project) => SettingsAction::SwitchProject(project),
            Leave::Editor => {
                self.agents.close_editor();
                SettingsAction::Stay
            }
        }
    }

    /// The shown project changed: the page stays, its project data goes, and
    /// anything still loading for the old project is dropped when it lands.
    pub(crate) fn project_changed(&mut self) {
        // The editor was the old project's: its work is dropped when it lands.
        self.editor = None;
        self.agent_editor = None;
        self.general.reset();
        self.workflows.project_changed();
        self.workspaces.project_changed();
        self.replace_agents(None);
        self.orchestrator.reset();
        self.orch_load.reset();
        self.orch_save.reset();
        self.orch_restart.reset();
        self.navigation.reset();
        self.nav_load.reset();
        self.nav_save.reset();
        self.properties.project_changed();
        self.issues.project_changed();
        self.docs.project_changed();
        self.changelog.project_changed();
        self.save.reset();
        self.action = 0;
        self.scroll = 0;
        self.save_error = None;
    }

    /// Start loading the shown page for `project`: a ticket the shell's
    /// reader carries, or `None` when it is already loaded (or loading) for
    /// it and `force` is off.
    pub(crate) fn begin_load(&mut self, project: Option<&str>, force: bool) -> Option<Ticket> {
        match self.nav.page() {
            // Appearance shows the same read: config.yaml's preferences.
            SettingsPage::General | SettingsPage::Appearance => {
                let current = self.general.project() == project
                    && !matches!(self.general.state(), JobState::Idle);
                if current && !force {
                    return None;
                }
                Some(self.general.begin(project))
            }
            // The other pages read through `begin_page_load`; Terminal reads
            // nothing.
            SettingsPage::Keybindings
            | SettingsPage::Terminal
            | SettingsPage::Phones
            | SettingsPage::Workspaces
            | SettingsPage::Workflows
            | SettingsPage::Agents
            | SettingsPage::Orchestrator
            | SettingsPage::Properties
            | SettingsPage::Issues
            | SettingsPage::Docs
            | SettingsPage::Changelog
            | SettingsPage::Navigation => None,
        }
    }

    /// Start the shown page's read for `project` (see [`Self::begin_load`]
    /// for General's; Keybindings and Workflows read again on every visit,
    /// to show edits made in an editor or the desktop app).
    pub(crate) fn begin_page_load(&mut self, project: Option<&str>, force: bool) -> Option<Load> {
        match self.nav.page() {
            SettingsPage::General | SettingsPage::Appearance => self.begin_load(project, force).map(Load::General),
            SettingsPage::Keybindings => self.keys.begin_load().map(Load::Keys),
            SettingsPage::Workflows => {
                let ticket = self.workflows.begin_load(project, force)?;
                Some(Load::Workflows(ticket, project?.to_string()))
            }
            // The Agents page reads its files each time it's shown (as the
            // desktop's does), to pick up hand edits.
            SettingsPage::Agents => {
                if self.agents.project() != project {
                    self.replace_agents(project);
                }
                let ticket = self.agents.begin_load(force)?;
                Some(Load::Agents {
                    id: self.agents.id(),
                    ticket,
                    project: project?.to_string(),
                })
            }
            SettingsPage::Workspaces => {
                let ticket = self.workspaces.begin_load(project, force)?;
                Some(Load::Workspaces(ticket, project?.to_string()))
            }
            // Read on every visit, as Workflows is, to show a hand edit of
            // the project YAML.
            SettingsPage::Orchestrator => {
                let project = project?;
                if self.orch_load.project() != Some(project) {
                    self.orchestrator.reset();
                }
                let ticket = self.orch_load.begin(Some(project));
                Some(Load::Orchestrator(ticket, project.to_string()))
            }
            // Read on every visit, as the Orchestrator page is.
            SettingsPage::Navigation => {
                let project = project?;
                if self.nav_load.project() != Some(project) {
                    self.navigation.reset();
                }
                let ticket = self.nav_load.begin(Some(project));
                Some(Load::Navigation(ticket, project.to_string()))
            }
            // Read on every visit, to show a hand edit of the project YAML.
            SettingsPage::Properties => {
                let ticket = self.properties.begin_load(project)?;
                Some(Load::Properties(ticket, project?.to_string()))
            }
            // Read on every visit, to show a connection made elsewhere (the
            // CLI, the desktop app).
            SettingsPage::Issues => {
                let ticket = self.issues.begin_load(project)?;
                Some(Load::Issues(ticket, project?.to_string()))
            }
            // Read on every visit (a hand edit, a sync made elsewhere), as
            // the page's own work: [`Self::take_docs_work`].
            SettingsPage::Docs => {
                self.docs.visit(project);
                None
            }
            // Asked on every visit, as the page's own work
            // ([`Self::take_changelog_work`]).
            SettingsPage::Changelog => {
                self.changelog.visit(project);
                None
            }
            // Read on every visit, as the page's own work
            // ([`Self::take_phones_work`]): a phone paired from the CLI shows.
            SettingsPage::Phones => {
                self.phones.visit();
                None
            }
            SettingsPage::Terminal => None,
        }
    }

    /// The Phones page's work to run now.
    pub(crate) fn take_phones_work(&mut self) -> Vec<shelbi_app::settings::phones::PhonesWork> {
        self.phones.take_work()
    }

    /// A piece of the Phones page's work landed.
    pub(crate) fn phones_done(&mut self, done: shelbi_app::settings::phones::PhonesDone) -> SettingsAction {
        self.phones.done(done);
        phones_action(&self.phones)
    }

    /// The Phones page's clock: whether to redraw (a shown code counts
    /// down, once a second as it is asked about), and whether there's work
    /// to run ([`Self::take_phones_work`]).
    pub(crate) fn tick_phones(&mut self, now: std::time::Instant) -> (bool, bool) {
        let (work, waiting) = self.phones.tick(now);
        (work && waiting && self.nav.page() == SettingsPage::Phones, work)
    }

    /// The Properties page's read landed.
    pub(crate) fn properties_loaded(&mut self, ticket: &Ticket, read: Result<WorkflowConfig, String>) -> SettingsAction {
        if !self.properties.loaded(ticket, read) {
            self.dropped += 1;
        }
        SettingsAction::Stay
    }

    /// Start a look at the Properties page's code host, for the shell to run.
    pub(crate) fn begin_code_host_check(&mut self) -> Option<(Ticket, String)> {
        self.properties.begin_check()
    }

    /// The look at the code host landed.
    pub(crate) fn code_host_checked(&mut self, ticket: &Ticket, found: Option<shelbi_app::settings::properties::CodeHost>) {
        if !self.properties.checked(ticket, found) {
            self.dropped += 1;
        }
    }

    /// The Issues page's read landed: its Linear and GitHub reads start.
    pub(crate) fn issues_loaded(&mut self, ticket: &Ticket, read: Result<WorkflowConfig, String>) -> SettingsAction {
        if !self.issues.loaded(ticket, read) {
            self.dropped += 1;
            return SettingsAction::Stay;
        }
        issues_action(&mut self.issues)
    }

    /// The Documentation page's work to run now: its project, the generation to hand
    /// back with each result, and the work.
    pub(crate) fn take_docs_work(
        &mut self,
    ) -> Option<(String, u64, Vec<shelbi_app::settings::docs::DocsWork>)> {
        self.docs.take_docs_work()
    }

    /// A piece of the Documentation page's work landed for `project`: more may
    /// follow (a save reads the hub's status again).
    pub(crate) fn docs_done(
        &mut self,
        project: &str,
        generation: u64,
        done: shelbi_app::settings::docs::DocsDone,
    ) -> SettingsAction {
        if !self.docs.docs_done(project, generation, done) {
            self.dropped += 1;
        }
        docs_action(&self.docs)
    }

    /// The Documentation page's clock while it shows a setup of the docs:
    /// whether to redraw, and whether there's work to run
    /// ([`Self::take_docs_work`]).
    pub(crate) fn tick_docs_setup(&mut self, now: std::time::Instant) -> (bool, bool) {
        if self.nav.page() != SettingsPage::Docs {
            return (false, false);
        }
        self.docs.tick(now)
    }

    /// The Changelog page's work to run now, for its project.
    pub(crate) fn take_changelog_work(
        &mut self,
    ) -> Option<(String, Vec<shelbi_app::changelog_storage::StorageWork>)> {
        self.changelog.take_work()
    }

    /// A piece of the Changelog page's work landed for `project`.
    pub(crate) fn changelog_done(
        &mut self,
        project: &str,
        done: shelbi_app::changelog_storage::StorageDone,
    ) -> SettingsAction {
        if !self.changelog.done(project, done) {
            self.dropped += 1;
        }
        changelog_action(&self.changelog)
    }

    /// The Issues page's work to run now, for its project.
    pub(crate) fn take_tracker_work(&mut self) -> Option<(String, Vec<issues::TrackerWork>)> {
        self.issues.take_tracker_work()
    }

    /// A piece of the Issues page's work landed for `project`. A connection
    /// written reads the page again; more Linear reads go on.
    pub(crate) fn tracker_done(&mut self, project: &str, done: issues::TrackerDone) -> (SettingsAction, bool) {
        let wrote = self.issues.tracker_done(project, done);
        if wrote && self.nav.page() == SettingsPage::Issues {
            return (SettingsAction::Reload, true);
        }
        (issues_action(&mut self.issues), wrote)
    }

    /// Workflows' Sync now landed for `project`: the page reads its files
    /// again.
    pub(crate) fn statuses_synced(&mut self, project: &str, sync: shelbi_app::tracker_connect::StatusSync) -> SettingsAction {
        if self.workflows.state().map(|s| s.project()) != Some(project) {
            self.dropped += 1;
            return SettingsAction::Stay;
        }
        self.workflows.synced(sync);
        if self.nav.page() == SettingsPage::Workflows {
            SettingsAction::Reload
        } else {
            SettingsAction::Stay
        }
    }

    /// The Properties page's save landed: the next one queued behind it, if
    /// any, starts.
    pub(crate) fn properties_saved(&mut self, ticket: &Ticket, result: Result<WorkflowConfig, String>) -> SettingsAction {
        match self.properties.saved(ticket, result) {
            Some(next) => save_properties(next),
            None => {
                self.dropped += 1;
                SettingsAction::Stay
            }
        }
    }

    /// The Orchestrator page's read landed.
    pub(crate) fn orchestrator_loaded(&mut self, ticket: &Ticket, read: Result<WorkflowConfig, String>) {
        if self.orch_load.complete(ticket, Ok(())) {
            self.orchestrator.load(read);
        } else {
            self.dropped += 1;
        }
    }

    /// The Orchestrator page's save landed.
    pub(crate) fn orchestrator_saved(&mut self, ticket: &Ticket, result: Result<WorkflowConfig, String>) {
        if self.orch_save.complete(ticket, Ok(())) {
            self.orchestrator.saved_result(result);
        } else {
            self.dropped += 1;
        }
    }

    /// Restart orchestrator finished.
    pub(crate) fn orchestrator_restarted(&mut self, ticket: &Ticket, result: Result<(), String>) {
        if self.orch_restart.complete(ticket, Ok(())) {
            self.orchestrator.restart_result(result);
        } else {
            self.dropped += 1;
        }
    }

    /// Save the Orchestrator page's choice, when it made one.
    fn save_orchestrator(&mut self, next: Option<WorkflowConfig>) -> SettingsAction {
        let (Some(config), Some(project)) = (next, self.orch_load.project().map(str::to_string)) else {
            return SettingsAction::Stay;
        };
        let ticket = self.orch_save.begin(Some(&project));
        SettingsAction::SaveOrchestrator(Box::new(OrchestratorSave { ticket, project, config }))
    }

    /// The Navigation page's read landed.
    pub(crate) fn navigation_loaded(&mut self, ticket: &Ticket, read: Result<WorkflowConfig, String>) {
        if self.nav_load.complete(ticket, Ok(())) {
            self.navigation.load(read);
        } else {
            self.dropped += 1;
        }
    }

    /// The Navigation page's save landed. Returns the views the sidebar's
    /// nav now lists when it saved for the project shown (the shell puts
    /// them on its sidebar at once).
    pub(crate) fn navigation_saved(&mut self, ticket: &Ticket, result: Result<WorkflowConfig, String>) -> Option<Vec<NavView>> {
        if !self.nav_save.complete(ticket, Ok(())) {
            self.dropped += 1;
            return None;
        }
        let views = result.as_ref().ok().map(WorkflowConfig::nav);
        self.navigation.saved_result(result);
        views
    }

    /// Save the Navigation page's toggle, when it flipped one.
    fn save_navigation(&mut self, next: Option<WorkflowConfig>) -> SettingsAction {
        let (Some(config), Some(project)) = (next, self.nav_load.project().map(str::to_string)) else {
            return SettingsAction::Stay;
        };
        let ticket = self.nav_save.begin(Some(&project));
        SettingsAction::SaveNavigation(Box::new(NavigationSave { ticket, project, config }))
    }

    /// Restart orchestrator: one at a time.
    fn restart_orchestrator(&mut self) -> SettingsAction {
        let Some(project) = self.orch_load.project().map(str::to_string) else {
            return SettingsAction::Stay;
        };
        if !self.orchestrator.begin_restart() {
            return SettingsAction::Stay;
        }
        let ticket = self.orch_restart.begin(Some(&project));
        SettingsAction::RestartOrchestrator(ticket, project)
    }

    /// A Workspaces read landed. Returns whether the pool changed from an
    /// earlier read (the shell refreshes its sidebar too).
    pub(crate) fn pool_loaded(&mut self, ticket: &Ticket, read: Result<PoolIndex, String>) -> bool {
        let before = self.workspaces.dropped();
        let changed = self.workspaces.loaded(ticket, read);
        self.dropped += self.workspaces.dropped() - before;
        changed
    }

    /// A workspace request finished (see [`WorkspacesPage::finished`]).
    pub(crate) fn pool_finished(&mut self, ticket: &Ticket, result: Result<PoolOutcome, PoolError>) -> PoolLanded {
        let before = self.workspaces.dropped();
        let landed = self.workspaces.finished(ticket, result);
        self.dropped += self.workspaces.dropped() - before;
        landed
    }

    /// A machine save finished (see [`WorkspacesPage::machine_finished`]).
    pub(crate) fn machine_finished(
        &mut self,
        ticket: &Ticket,
        job: &shelbi_app::settings::machine_form::Job,
        result: Result<shelbi_core::pool::MachineChange, PoolError>,
    ) -> PoolLanded {
        let before = self.workspaces.dropped();
        let landed = self.workspaces.machine_finished(ticket, job, result);
        self.dropped += self.workspaces.dropped() - before;
        landed
    }

    /// A machine form's readiness request finished (see
    /// [`WorkspacesPage::check_finished`]): what to say on the status line,
    /// if the page can't say it.
    pub(crate) fn check_finished(
        &mut self,
        form: u64,
        request: &shelbi_app::settings::machine_check::ReadinessRequest,
        outcome: shelbi_app::settings::machine_check::CheckOutcome,
    ) -> SettingsAction {
        match self.workspaces.check_finished(form, request, outcome) {
            workspaces::Checked::Say(status) => SettingsAction::Status(status),
            workspaces::Checked::Next(job) => SettingsAction::RunCheck(job),
            workspaces::Checked::Done => SettingsAction::Stay,
        }
    }

    /// The look at a machine waiting to restart Shelbi, when one is due.
    pub(crate) fn poll_machine(&mut self, now: std::time::Instant) -> SettingsAction {
        self.workspaces.poll_machine(now).map_or(SettingsAction::Stay, SettingsAction::RunCheck)
    }

    /// A change was committed to the pool: the Workspaces page reads again
    /// when next shown.
    pub(crate) fn pool_stale(&mut self) {
        self.workspaces.mark_stale();
    }

    /// The run loop's tick: fold the prober's latest results in, and say
    /// whether the shown Workspaces page is due to read the config again.
    pub(crate) fn tick(&mut self, now: std::time::Instant) -> (bool, bool) {
        if self.nav.page() != SettingsPage::Workspaces {
            return (false, false);
        }
        // A machine form's running check animates its spinner and clock.
        let changed = self.workspaces.poll_tailnet(now) | self.workspaces.take_probes();
        (changed || self.workspaces.checking(), self.workspaces.reload_due(now))
    }

    /// What the Workspaces page's [`Ask`] means to the shell.
    fn ask(&mut self, ask: Ask) -> SettingsAction {
        match ask {
            Ask::Stay => SettingsAction::Stay,
            Ask::Reload => SettingsAction::Reload,
            Ask::Run(ticket, job) => SettingsAction::RunPool(ticket, job),
            Ask::RunMachine(ticket, job) => SettingsAction::RunMachine(ticket, job),
            Ask::RunCheck(job) => SettingsAction::RunCheck(job),
            Ask::ShowPage(page) => self.request(Leave::Page(page)),
        }
    }

    /// A new Agents page for `project`. The old one's saves still in flight
    /// finish (its queue too), but nothing they hand back reaches the new
    /// page.
    fn replace_agents(&mut self, project: Option<&str>) {
        let id = self.next_agents_id;
        self.next_agents_id += 1;
        let old = std::mem::replace(&mut self.agents, AgentsPage::new(id, project));
        if old.state().saving() {
            let old_id = old.id();
            self.retired.push((old_id, old.into_state()));
        }
    }

    /// An Agents read landed for page `id`. Returns whether it was taken.
    pub(crate) fn agents_loaded(&mut self, id: u64, ticket: &Ticket, result: Result<AgentsConfig, String>) -> bool {
        let taken = id == self.agents.id() && self.agents.loaded(ticket, result);
        if !taken {
            self.dropped += 1;
        }
        taken
    }

    /// An Agents save landed for page `id`: the next queued save to run
    /// (that page's), and what the shell does next (leave, once the prompt's
    /// save landed; say why a retired page's save failed).
    pub(crate) fn agents_committed(&mut self, id: u64, done: shelbi_app::settings::agents::Committed) -> (Option<CommitJob>, SettingsAction) {
        if id != self.agents.id() {
            let Some(at) = self.retired.iter().position(|(r, _)| *r == id) else {
                self.dropped += 1;
                return (None, SettingsAction::Stay);
            };
            let error = done.error.clone();
            let state = &mut self.retired[at].1;
            let project = state.project().to_string();
            let next = state.committed(done).map(|(config, edit)| CommitJob { id, project: project.clone(), config, edit });
            if next.is_none() {
                self.retired.remove(at);
            }
            let action = match error {
                Some(e) => SettingsAction::Status(format!("Couldn't save {project}'s agents: {e}")),
                None => SettingsAction::Stay,
            };
            return (next, action);
        }
        let shared = matches!(done.edit, shelbi_app::settings::agents::Edit::SetSharedInstructions { .. });
        // An agent added, removed or reset: the General summary's count is
        // read again when next shown.
        if done.error.is_none() && !shared {
            self.general.reset();
        }
        let prompt_save = shared && self.guard.leaving_after_save();
        let ok = done.error.is_none();
        let next = self.agents.committed(done);
        let action = match prompt_save.then(|| self.guard.saved(ok)).flatten() {
            Some(leave) => self.go(leave),
            None => SettingsAction::Stay,
        };
        // A new or duplicated agent opens in the agent editor, as on the
        // desktop, unless the page moved on meanwhile.
        if let Some(name) = self.agents.take_opened() {
            let listed = self.agents.state().config().is_some_and(|c| c.agent(&name).is_some());
            if listed && action == SettingsAction::Stay && self.nav.page() == SettingsPage::Agents && self.agent_editor.is_none() {
                let project = self.agents.project().map(str::to_string);
                return (next, self.open_agent_editor(project.as_deref(), &name));
            }
        }
        (next, action)
    }

    /// The Workflows page's read landed. Returns whether it was taken.
    pub(crate) fn workflows_loaded(&mut self, ticket: &Ticket, result: Result<WorkflowConfig, String>) -> bool {
        let taken = self.workflows.loaded(ticket, result);
        if !taken {
            self.dropped += 1;
        }
        taken
    }

    /// The Workflows page's next save, if one waits: its ticket, project,
    /// model and edit.
    pub(crate) fn begin_commit(&mut self) -> Option<(Ticket, String, WorkflowConfig, Edit)> {
        self.workflows.begin_commit()
    }

    /// A Workflows save landed. Returns whether it saved for the shown
    /// project (the shell refreshes the board then).
    pub(crate) fn committed(&mut self, ticket: &Ticket, done: Committed) -> bool {
        self.workflows.committed(ticket, done)
    }

    /// Show `message` at `target` on the Workflows page (a file that
    /// couldn't be opened).
    pub(crate) fn workflows_error(&mut self, target: Target, message: String) {
        match self.editor.as_mut() {
            Some(editor) => editor.open_failed(message),
            None => self.workflows.set_error(target, message),
        }
    }

    /// A load landed. Returns whether it was taken (a stale one is dropped).
    pub(crate) fn loaded(&mut self, ticket: &Ticket, result: Result<GeneralSummary, String>) -> bool {
        let taken = self.general.complete(ticket, result);
        if taken {
            if let Some(summary) = self.general.done() {
                // What config.yaml holds now (it may have been edited outside
                // Shelbi): the form shows it, and the TUI follows its theme.
                let global = &summary.global;
                let waiting = self.form.saving();
                self.form.load(global.preferences.clone(), global.env_editor.clone());
                // A preview on the list holds the screen until it closes.
                if let (Ok(prefs), false, false) = (&global.preferences, waiting, self.themes.is_open()) {
                    self.theme_out = Some(prefs.theme);
                }
                if self.themes_pending {
                    self.open_theme_list_on(self.themes_section);
                }
            }
            let n = self.actions().len();
            self.action = self.action.min(n.saturating_sub(1));
        } else {
            self.dropped += 1;
        }
        taken
    }

    /// A read of `keys.yaml` landed.
    pub(crate) fn keys_loaded(&mut self, ticket: &Ticket, result: Result<String, String>) -> SettingsAction {
        if self.keys.loaded(ticket, result) {
            SettingsAction::ApplyKeymaps
        } else {
            SettingsAction::Stay
        }
    }

    /// A save of `keys.yaml` landed: what to do, and whether to read the
    /// file again after (a read was asked for while it was out).
    pub(crate) fn keys_saved(&mut self, result: Result<String, String>) -> (SettingsAction, bool) {
        let (changed, reload) = self.keys.saved(result);
        let action = if changed { SettingsAction::ApplyKeymaps } else { SettingsAction::Stay };
        (action, reload)
    }

    // --- the sidebar's stops ----------------------------------------------

    /// The stops, top to bottom.
    fn stops(&self) -> Vec<Stop> {
        let mut out = vec![Stop::Back];
        for section in self.nav.available().sections() {
            if section.header == Header::Project {
                out.push(Stop::Switcher);
            }
            out.extend(section.pages.iter().map(|p| Stop::Page(*p)));
        }
        out
    }

    fn step_stop(&mut self, down: bool) {
        let stops = self.stops();
        let at = stops.iter().position(|s| *s == self.stop).unwrap_or(0);
        let next = if down {
            (at + 1).min(stops.len() - 1)
        } else {
            at.saturating_sub(1)
        };
        self.stop = stops[next];
    }

    fn activate_stop(&mut self, stop: Stop) -> SettingsAction {
        self.stop = stop;
        match stop {
            Stop::Back => self.request(Leave::Back),
            Stop::Page(page) => self.request(Leave::Page(page)),
            Stop::Switcher => SettingsAction::OpenSwitcher,
        }
    }

    // --- the page's actions -----------------------------------------------

    /// The shown page's focusable rows, top to bottom.
    fn actions(&self) -> Vec<PageAction> {
        match self.nav.page() {
            SettingsPage::General => self.general_actions(),
            SettingsPage::Appearance => self.appearance_actions(),
            SettingsPage::Orchestrator => self.orchestrator_actions(),
            SettingsPage::Navigation => self.navigation_actions(),
            // Terminal only explains and shows: nothing on it acts.
            SettingsPage::Terminal
            | SettingsPage::Phones
            | SettingsPage::Keybindings
            | SettingsPage::Workspaces
            | SettingsPage::Workflows
            | SettingsPage::Agents
            | SettingsPage::Properties
            | SettingsPage::Issues
            | SettingsPage::Docs
            | SettingsPage::Changelog => Vec::new(),
        }
    }

    /// Appearance's rows, once `config.yaml` reads: the mode, each mode's
    /// theme, the app icon.
    fn appearance_actions(&self) -> Vec<PageAction> {
        if !matches!(self.general.state(), JobState::Done(_)) || self.form.saved().is_none() {
            return Vec::new();
        }
        let mut out = vec![PageAction { label: "Mode".into(), note: None, does: Does::Mode }];
        for mode in theme_gallery::SECTION_ORDER {
            out.push(PageAction {
                label: theme_gallery::section_title(mode).into(),
                note: None,
                does: Does::Theme(mode),
            });
        }
        out.push(PageAction { label: "App icon".into(), note: None, does: Does::AppIcon });
        out
    }

    /// General's rows: the tools (once `config.yaml` reads),
    /// Edit config.yaml, the summary's actions, then About Shelbi (always:
    /// it reads nothing).
    fn general_actions(&self) -> Vec<PageAction> {
        let mut out = Vec::new();
        if let JobState::Done(summary) = self.general.state() {
            if self.form.saved().is_some() {
                for setting in [ToolSetting::Editor, ToolSetting::DiffTool] {
                    out.push(PageAction { label: setting.label().into(), note: None, does: Does::Tool(setting) });
                }
                if shelbi_state::shells::offers_setting() && !self.form.detected().shells.is_empty() {
                    out.push(PageAction {
                        label: shelbi_state::shells::SETTING_LABEL.into(),
                        note: None,
                        does: Does::DefaultShell,
                    });
                }
            }
            // Without a `tailscale` to run, its line has nothing to act on.
            let group = self.form.tailscale_group();
            if group.is_some_and(|g| g != Group::NotFound) {
                out.push(PageAction { label: tailscale::STATUS_LABEL.into(), note: None, does: Does::Tailscale });
            }
            if group == Some(Group::On) {
                out.push(PageAction { label: tailscale_ssh::SSH_LABEL.into(), note: None, does: Does::TailscaleSsh });
                out.push(PageAction { label: tailscale::TAG_LABEL.into(), note: None, does: Does::TailscaleTag });
                let machines = self.ssh.machines();
                let can_act = |m: &&tailscale_ssh::Machine| m.control() != tailscale_ssh::Control::None;
                out.extend(machines.iter().filter(can_act).map(|m| PageAction {
                    label: m.name.clone(),
                    note: None,
                    does: Does::SshMachine(m.id.clone()),
                }));
                out.extend(machines.into_iter().filter_map(|m| m.approval).map(|link| PageAction {
                    label: tailscale_ssh::OPEN_LINK_LABEL.into(),
                    note: None,
                    does: Does::SshLink(link),
                }));
            }
            out.push(PageAction {
                label: "Edit config.yaml".into(),
                note: Some("in your editor".into()),
                does: Does::EditFile(summary.global.config.path().to_path_buf()),
            });
        }
        out.extend(self.summary_actions());
        out.push(PageAction {
            label: "About Shelbi".into(),
            note: Some(shelbi_app::about::version_line(crate::overlay::about::VERSION)),
            does: Does::Run(Effect::OpenAbout),
        });
        out
    }

    /// The Orchestrator page's rows: the two event delivery options once the
    /// project's config reads (Try again when it doesn't), then Restart
    /// orchestrator. Nothing without a project.
    fn orchestrator_actions(&self) -> Vec<PageAction> {
        if self.orch_load.project().is_none() {
            return Vec::new();
        }
        let mut out = Vec::new();
        if self.orchestrator.has_config() {
            for mode in orch::MODES {
                out.push(PageAction { label: orch::mode_label(mode).into(), note: None, does: Does::Awareness(mode) });
            }
        } else if self.orchestrator.unreadable().is_some() {
            out.push(PageAction { label: "Try again".into(), note: None, does: Does::Reload });
        }
        out.push(PageAction {
            label: orch::RESTART_LABEL.into(),
            note: Some(orch::APPLIES_NOTE.into()),
            does: Does::RestartOrchestrator,
        });
        out
    }

    /// The Navigation page's rows: a toggle per view once the project's
    /// config reads (Try again when it doesn't). Nothing without a project.
    fn navigation_actions(&self) -> Vec<PageAction> {
        if self.nav_load.project().is_none() {
            return Vec::new();
        }
        if self.navigation.has_config() {
            self.navigation
                .rows()
                .into_iter()
                .map(|v| PageAction { label: navpage::view_label(v).into(), note: None, does: Does::NavToggle(v) })
                .collect()
        } else if self.navigation.unreadable().is_some() {
            vec![PageAction { label: "Try again".into(), note: None, does: Does::Reload }]
        } else {
            Vec::new()
        }
    }

    /// The General summary's actions.
    fn summary_actions(&self) -> Vec<PageAction> {
        let switch = PageAction {
            label: "Switch project…".into(),
            note: None,
            does: Does::Run(Effect::SwitchProject {
                project: String::new(),
            }),
        };
        let retry = PageAction {
            label: "Try again".into(),
            note: None,
            does: Does::Reload,
        };
        match self.general.state() {
            JobState::Idle | JobState::Running => Vec::new(),
            JobState::Failed(_) => vec![retry],
            JobState::Done(s) => match &s.project {
                None => vec![
                    switch,
                    PageAction {
                        label: "Add project…".into(),
                        note: None,
                        does: Does::Run(Effect::AddProject),
                    },
                ],
                Some(Err(_)) => vec![
                    retry,
                    PageAction {
                        label: "Edit Project Settings".into(),
                        note: Some("in your editor".into()),
                        does: Does::Run(Effect::OpenEditor {
                            target: EditTarget::Project,
                        }),
                    },
                    switch,
                ],
                Some(Ok(p)) => p
                    .edit_targets
                    .iter()
                    .map(|e| PageAction {
                        label: e.title.clone(),
                        note: Some(edit_note(&e.target)),
                        does: Does::Run(Effect::OpenEditor {
                            target: e.target.clone(),
                        }),
                    })
                    .collect(),
            },
        }
    }

    fn run_action(&mut self, index: usize) -> SettingsAction {
        let Some(action) = self.actions().into_iter().nth(index) else {
            return SettingsAction::Stay;
        };
        self.action = index;
        match action.does {
            Does::Run(effect) => SettingsAction::Run(effect),
            Does::Reload => SettingsAction::Reload,
            Does::Mode => write(self.form.step_mode(1, &crate::theme::environment())),
            Does::Theme(mode) => {
                self.open_theme_list_on(Some(mode));
                SettingsAction::Stay
            }
            Does::AppIcon => write(self.form.step_app_icon(1)),
            Does::DefaultShell => write(self.form.step_shell(1)),
            Does::Tool(setting) => {
                self.form.cancel_edit();
                self.tools.open(&self.form, setting);
                SettingsAction::Stay
            }
            Does::Tailscale => write(self.form.toggle_tailscale()),
            Does::TailscaleSsh => write(self.form.toggle_tailscale_ssh()),
            Does::TailscaleTag => {
                self.form.begin_edit_tag();
                SettingsAction::Stay
            }
            Does::SshMachine(id) => {
                if let Some(machine) = self.ssh.machine(&id).filter(|_| !self.ssh.is_saving()) {
                    self.form.cancel_edit();
                    self.ssh_layer.open(&machine);
                }
                SettingsAction::Stay
            }
            Does::SshLink(link) => {
                link.to_open().map_or(SettingsAction::Stay, |link| SettingsAction::OpenUrl(link.into()))
            }
            Does::EditFile(path) => SettingsAction::EditFile(path),
            Does::Awareness(mode) => {
                let next = self.orchestrator.choose(mode);
                self.save_orchestrator(next)
            }
            Does::RestartOrchestrator => self.restart_orchestrator(),
            Does::NavToggle(view) => {
                let next = self.navigation.toggle(view);
                self.save_navigation(next)
            }
        }
    }

    /// Whether a command or the Shelbi tag is being typed (it takes the
    /// page's keys).
    fn typing(&self) -> bool {
        self.region == Region::Page && self.nav.page() == SettingsPage::General && self.form.draft().is_some()
    }

    /// A key while the field is typed: Enter saves it, Esc puts it
    /// back, the rest edits the field. Nothing else on the page answers.
    fn field_key(&mut self, k: KeyEvent) -> SettingsAction {
        let Some(field) = self.form.draft_mut() else {
            return SettingsAction::Stay;
        };
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        match k.code {
            KeyCode::Esc => self.form.cancel_edit(),
            KeyCode::Enter => return write(self.form.commit_edit()),
            KeyCode::Backspace => field.backspace(),
            KeyCode::Delete => field.delete(),
            KeyCode::Left => field.left(),
            KeyCode::Right => field.right(),
            KeyCode::Home => field.home(),
            KeyCode::End => field.end(),
            KeyCode::Char('a') if ctrl => field.home(),
            KeyCode::Char('e') if ctrl => field.end(),
            KeyCode::Char('u') if ctrl => field.clear(),
            KeyCode::Char(c) if !ctrl && !k.modifiers.contains(KeyModifiers::ALT) => field.insert(c),
            _ => {}
        }
        SettingsAction::Stay
    }

    // --- input ---------------------------------------------------------------

    /// A key while Settings shows (after the shell took the palette and focus
    /// chords). Every key is Settings': none reaches a session.
    pub(crate) fn handle_key(&mut self, k: KeyEvent, keymaps: &Keymaps) -> SettingsAction {
        if self.nav.page() == SettingsPage::Workspaces && self.workspaces.modal() {
            // The workspace form (or the removal's confirmation) is modal.
            self.region = Region::Page;
            let ask = self.workspaces.layer_key(k);
            return self.ask(ask);
        }
        if self.guard.prompt().is_some() {
            return self.prompt_key(k);
        }
        if self.prompt_saving() {
            // The prompt's save is running: wait for it.
            return SettingsAction::Stay;
        }
        if self.agent_editor.is_some() {
            // The agent editor holds every key (Esc goes Back through its
            // guard).
            let nav = nav_for(k, keymaps);
            let action = self.agent_editor.as_mut().map_or(AgentAction::Stay, |e| e.handle_key(k, nav));
            return self.route_agent(action);
        }
        let on_agents = self.region == Region::Page && self.nav.page() == SettingsPage::Agents;
        if on_agents && self.agents.captures() {
            // A menu, a confirm, the new row or the editor: every key is its.
            let outcome = self.agents.handle_key(k, keymaps);
            return self.outcome(outcome);
        }
        // A capture or the search holds every key (Esc, Tab, digits too).
        if self.keys_focused() && self.keys.holds_keys() {
            return self.keys_key(k, keymaps);
        }
        if self.nav.page() == SettingsPage::Appearance && self.themes.is_open() {
            // Theme's list holds every key.
            self.region = Region::Page;
            let out = self.themes.key(&mut self.form, k, nav_for(k, keymaps));
            return self.theme_outcome(out);
        }
        if self.nav.page() == SettingsPage::General && self.tools.is_open() {
            // A tool's list or the Browse prompt holds every key.
            self.region = Region::Page;
            let change = self.tools.key(&mut self.form, k, nav_for(k, keymaps));
            return write(change);
        }
        if self.nav.page() == SettingsPage::General && self.ssh_layer.is_open() {
            // A machine's menu or the Tailscale SSH dialog holds every key.
            self.region = Region::Page;
            return self.ssh_layer.key(&mut self.ssh, k, nav_for(k, keymaps));
        }
        if self.typing() {
            return self.field_key(k);
        }
        if self.region == Region::Page && self.nav.page() == SettingsPage::Properties && self.properties.typing() {
            // The field being typed holds every key (Esc puts it back, Enter
            // saves it; digits and Tab type).
            let nav = Nav { up: false, down: false, activate: false };
            return match self.properties.key(k, nav) {
                Some(save) => save_properties(save),
                None => SettingsAction::Stay,
            };
        }
        if self.region == Region::Page && self.nav.page() == SettingsPage::Issues && self.issues.holds_keys() {
            // The field being typed holds every key (Esc puts it back, Enter
            // takes it; digits and Tab type), as do the rule editor and
            // Delete's confirm (Esc closes them).
            let nav = Nav { up: false, down: false, activate: false };
            self.issues.key(k, nav);
            return issues_action(&mut self.issues);
        }
        if self.region == Region::Page && self.nav.page() == SettingsPage::Docs && self.docs.typing() {
            // The field being typed holds every key (Esc puts it back, Enter
            // saves it; digits and Tab type).
            let nav = Nav { up: false, down: false, activate: false };
            self.docs.key(k, nav);
            return docs_action(&self.docs);
        }
        if self.region == Region::Page && self.nav.page() == SettingsPage::Changelog && self.changelog.typing() {
            let nav = Nav { up: false, down: false, activate: false };
            self.changelog.key(k, nav);
            return changelog_action(&self.changelog);
        }
        let chord = crate::keymap::chord_from_event(k);
        let sidebar = chord.and_then(|c| keymaps.sidebar.dispatch(c));
        let up = k.code == KeyCode::Up || sidebar == Some(SidebarAction::NavUp);
        let down = k.code == KeyCode::Down || sidebar == Some(SidebarAction::NavDown);
        let activate = sidebar == Some(SidebarAction::Activate)
            || matches!(chord.map(|c| c.code), Some(Key::Enter));
        let nav = Nav { up, down, activate };
        if let Some(editor) = self.editor.as_mut() {
            // The editor holds every key (Esc goes Back through its guard).
            let action = editor.handle_key(k, nav);
            return self.route_editor(action);
        }
        if self.region == Region::Page
            && self.nav.page() == SettingsPage::Phones
            && k.code == KeyCode::Esc
            && self.phones.holds_esc()
        {
            // Esc keeps a phone, or closes the code (and takes its key out).
            self.phones.key(k, nav);
            return phones_action(&self.phones);
        }
        let on_workflows = self.nav.page() == SettingsPage::Workflows;
        if on_workflows && self.workflows.modal_open() {
            // A menu, picker, confirm or name field holds every key (Esc
            // closes it, not Settings; digits and Tab type or pick).
            self.region = Region::Page;
            return self.workflows.handle_key(k, nav);
        }
        match k.code {
            KeyCode::Esc => return self.request(Leave::Back),
            KeyCode::Tab | KeyCode::BackTab => {
                self.region = match self.region {
                    Region::Sidebar => Region::Page,
                    Region::Page => Region::Sidebar,
                };
                return SettingsAction::Stay;
            }
            KeyCode::Char(c) if k.modifiers.difference(KeyModifiers::SHIFT).is_empty() => {
                if let Some(page) = c.to_digit(10).and_then(|n| OFFERED.for_shortcut(n as u8)) {
                    return self.request(Leave::Page(page));
                }
            }
            _ => {}
        }
        match self.region {
            Region::Sidebar => {
                if up || down {
                    self.step_stop(down);
                } else if activate {
                    return self.activate_stop(self.stop);
                }
                SettingsAction::Stay
            }
            Region::Page if on_workflows => self.workflows.handle_key(k, nav),
            Region::Page if self.nav.page() == SettingsPage::Keybindings => self.keys_key(k, keymaps),
            Region::Page if self.nav.page() == SettingsPage::Docs => {
                if self.docs.key(k, nav) {
                    return docs_action(&self.docs);
                }
                match k.code {
                    KeyCode::PageUp => self.scroll = self.scroll.saturating_sub(8),
                    KeyCode::PageDown => self.scroll = self.scroll.saturating_add(8),
                    KeyCode::Home => self.scroll = 0,
                    KeyCode::End => self.scroll = u16::MAX,
                    KeyCode::Char('r') if k.modifiers.is_empty() => {
                        self.docs.refresh();
                        return docs_action(&self.docs);
                    }
                    _ => {}
                }
                SettingsAction::Stay
            }
            Region::Page if self.nav.page() == SettingsPage::Phones => {
                if self.phones.key(k, nav) {
                    return phones_action(&self.phones);
                }
                match k.code {
                    KeyCode::PageUp => self.scroll = self.scroll.saturating_sub(8),
                    KeyCode::PageDown => self.scroll = self.scroll.saturating_add(8),
                    KeyCode::Home => self.scroll = 0,
                    KeyCode::End => self.scroll = u16::MAX,
                    _ => {}
                }
                SettingsAction::Stay
            }
            Region::Page if self.nav.page() == SettingsPage::Changelog => {
                if self.changelog.key(k, nav) {
                    return changelog_action(&self.changelog);
                }
                match k.code {
                    KeyCode::PageUp => self.scroll = self.scroll.saturating_sub(8),
                    KeyCode::PageDown => self.scroll = self.scroll.saturating_add(8),
                    KeyCode::Home => self.scroll = 0,
                    KeyCode::End => self.scroll = u16::MAX,
                    _ => {}
                }
                SettingsAction::Stay
            }
            Region::Page if self.nav.page() == SettingsPage::Issues => {
                if self.issues.key(k, nav) {
                    return issues_action(&mut self.issues);
                }
                match k.code {
                    KeyCode::PageUp => self.scroll = self.scroll.saturating_sub(8),
                    KeyCode::PageDown => self.scroll = self.scroll.saturating_add(8),
                    KeyCode::Home => self.scroll = 0,
                    KeyCode::End => self.scroll = u16::MAX,
                    KeyCode::Char('r') if k.modifiers.is_empty() => return SettingsAction::Reload,
                    _ => {}
                }
                SettingsAction::Stay
            }
            Region::Page if self.nav.page() == SettingsPage::Properties => match self.properties.key(k, nav) {
                Some(save) => save_properties(save),
                None => {
                    match k.code {
                        KeyCode::PageUp => self.scroll = self.scroll.saturating_sub(8),
                        KeyCode::PageDown => self.scroll = self.scroll.saturating_add(8),
                        KeyCode::Home => self.scroll = 0,
                        KeyCode::End => self.scroll = u16::MAX,
                        KeyCode::Char('r') if k.modifiers.is_empty() => return SettingsAction::Reload,
                        _ => {}
                    }
                    SettingsAction::Stay
                }
            },
            Region::Page if self.nav.page() == SettingsPage::Workspaces => {
                if up || down {
                    self.workspaces.step(down);
                } else if activate {
                    let ask = self.workspaces.activate(self.workspaces.cursor());
                    return self.ask(ask);
                } else if let Some(ask) = self.workspaces.page_key(k) {
                    return self.ask(ask);
                } else {
                    match k.code {
                        KeyCode::PageUp => self.scroll = self.scroll.saturating_sub(8),
                        KeyCode::PageDown => self.scroll = self.scroll.saturating_add(8),
                        KeyCode::Home => self.scroll = 0,
                        KeyCode::End => self.scroll = u16::MAX,
                        KeyCode::Char('r') if k.modifiers.is_empty() => return SettingsAction::Reload,
                        _ => {}
                    }
                }
                SettingsAction::Stay
            }
            Region::Page if on_agents => {
                match self.agents.handle_key(k, keymaps) {
                    Outcome::Pass => {}
                    outcome => return self.outcome(outcome),
                }
                match k.code {
                    KeyCode::PageUp => self.scroll = self.scroll.saturating_sub(8),
                    KeyCode::PageDown => self.scroll = self.scroll.saturating_add(8),
                    KeyCode::Home => self.scroll = 0,
                    KeyCode::End => self.scroll = u16::MAX,
                    KeyCode::Char('r') if k.modifiers.is_empty() => return SettingsAction::Reload,
                    _ => {}
                }
                SettingsAction::Stay
            }
            Region::Page => {
                let actions = self.actions();
                let n = actions.len();
                let on = actions.get(self.action).map(|a| &a.does);
                let sideways = matches!(k.code, KeyCode::Left | KeyCode::Right);
                let step = if k.code == KeyCode::Left { -1 } else { 1 };
                let moving = (up || down) && k.modifiers.intersects(KeyModifiers::SHIFT | KeyModifiers::ALT);
                if let (true, Some(Does::NavToggle(view))) = (moving, on) {
                    // Shift+↑/↓ move the focused view's row; the focus
                    // goes with it.
                    let view = *view;
                    let next = self.navigation.move_by(view, if down { 1 } else { -1 });
                    if let Some(i) = self.navigation.rows().iter().position(|v| *v == view) {
                        self.action = i;
                    }
                    return self.save_navigation(next);
                }
                if n == 0 && (up || down) {
                    // Nothing to choose: the arrows scroll.
                    self.scroll = if down { self.scroll.saturating_add(1) } else { self.scroll.saturating_sub(1) };
                } else if up {
                    self.action = self.action.saturating_sub(1);
                } else if down {
                    self.action = (self.action + 1).min(n.saturating_sub(1));
                } else if sideways && on == Some(&Does::Mode) {
                    return write(self.form.step_mode(step, &crate::theme::environment()));
                } else if sideways && on == Some(&Does::AppIcon) {
                    return write(self.form.step_app_icon(step));
                } else if sideways && on == Some(&Does::DefaultShell) {
                    return write(self.form.step_shell(step));
                } else if sideways && on == Some(&Does::Tailscale) {
                    return write(self.form.set_tailscale_enabled(k.code == KeyCode::Right));
                } else if sideways && on == Some(&Does::TailscaleSsh) {
                    return write(self.form.set_tailscale_ssh(k.code == KeyCode::Right));
                } else if sideways && matches!(on, Some(Does::Awareness(_))) {
                    let next = self.orchestrator.step(step);
                    let action = self.save_orchestrator(next);
                    // The focus follows the choice, as a radio group's does.
                    let mode = self.orchestrator.mode();
                    if let Some(i) = actions.iter().position(|a| a.does == Does::Awareness(mode)) {
                        self.action = i;
                    }
                    return action;
                } else if sideways && matches!(on, Some(Does::NavToggle(_))) {
                    let Some(Does::NavToggle(view)) = on.cloned() else {
                        return SettingsAction::Stay;
                    };
                    let next = self.navigation.set(view, k.code == KeyCode::Right);
                    return self.save_navigation(next);
                } else if activate {
                    return self.run_action(self.action);
                } else {
                    match k.code {
                        KeyCode::PageUp => self.scroll = self.scroll.saturating_sub(8),
                        KeyCode::PageDown => self.scroll = self.scroll.saturating_add(8),
                        KeyCode::Home => self.scroll = 0,
                        KeyCode::End => self.scroll = u16::MAX,
                        KeyCode::Char('r') if k.modifiers.is_empty() => return SettingsAction::Reload,
                        _ => {}
                    }
                }
                SettingsAction::Stay
            }
        }
    }

    fn keys_key(&mut self, k: KeyEvent, keymaps: &Keymaps) -> SettingsAction {
        let action = self.keys.handle_key(k, keymaps);
        keys_action(action)
    }

    /// Carry out what the Agents page asked for.
    fn outcome(&mut self, outcome: Outcome) -> SettingsAction {
        match outcome {
            Outcome::Stay | Outcome::Pass => SettingsAction::Stay,
            Outcome::Commit(job) => SettingsAction::CommitAgents(Box::new(job)),
            Outcome::Run(effect) => SettingsAction::Run(effect),
            Outcome::EditFile(path) => SettingsAction::EditFile(path),
            Outcome::CloseEditor => self.request(Leave::Editor),
            Outcome::OpenAgent(name) => {
                let project = self.agents.project().map(str::to_string);
                self.open_agent_editor(project.as_deref(), &name)
            }
            Outcome::ShowPage(page) => self.request(Leave::Page(page)),
            Outcome::Reload => SettingsAction::Reload,
        }
    }

    /// A key while the unsaved-edits prompt asks: `s` / Save, `d` / Discard,
    /// Esc / `c` / Cancel; ←/→ and Tab move between the buttons, Enter
    /// presses the focused one.
    fn prompt_key(&mut self, k: KeyEvent) -> SettingsAction {
        match k.code {
            KeyCode::Esc | KeyCode::Char('c') => self.prompt_choose(2),
            KeyCode::Char('s') => self.prompt_choose(0),
            KeyCode::Char('d') => self.prompt_choose(1),
            // The buttons run Cancel, Discard, Save left to right.
            KeyCode::Right | KeyCode::Tab => {
                self.prompt_choice = self.prompt_choice.saturating_sub(1);
                SettingsAction::Stay
            }
            KeyCode::Left | KeyCode::BackTab => {
                self.prompt_choice = (self.prompt_choice + 1).min(PROMPT_BUTTONS.len() - 1);
                SettingsAction::Stay
            }
            KeyCode::Enter | KeyCode::Char(' ') => self.prompt_choose(self.prompt_choice),
            _ => SettingsAction::Stay,
        }
    }

    fn prompt_choose(&mut self, choice: usize) -> SettingsAction {
        match choice {
            0 => {
                self.guard.save();
                if let Some(editor) = self.editor.as_mut() {
                    let action = editor.save_for_settings();
                    if action == EditorAction::Stay {
                        // A field refused its text: stay, its error showing.
                        self.guard.forget_save();
                    }
                    return self.route_editor(action);
                }
                if let Some(editor) = self.agent_editor.as_mut() {
                    let action = editor.save_for_settings();
                    if action == AgentAction::Stay {
                        self.guard.forget_save();
                    }
                    return self.route_agent(action);
                }
                SettingsAction::Save
            }
            1 => {
                self.discard_edits();
                match self.guard.discard() {
                    Some(leave) => self.go(leave),
                    None => SettingsAction::Stay,
                }
            }
            _ => {
                self.guard.cancel();
                SettingsAction::Stay
            }
        }
    }

    /// A mouse event over Settings (the sidebar column or the main area).
    pub(crate) fn handle_mouse(&mut self, m: MouseEvent, sidebar: Rect, main: Rect) -> SettingsAction {
        let hit = self
            .hits
            .iter()
            .find(|(r, _)| panel::in_rect(*r, m.column, m.row))
            .map(|(_, h)| *h);
        let over_sidebar = panel::in_rect(sidebar, m.column, m.row);
        let over_main = panel::in_rect(main, m.column, m.row);
        if self.nav.page() == SettingsPage::Workspaces && self.workspaces.modal() {
            let ask = self.workspaces.layer_mouse(m);
            return self.ask(ask);
        }
        if self.guard.prompt().is_none() {
            if let Some(editor) = self.editor.as_mut() {
                let action = editor.handle_mouse(m);
                return self.route_editor(action);
            }
            if let Some(editor) = self.agent_editor.as_mut() {
                let action = editor.handle_mouse(m);
                return self.route_agent(action);
            }
        }
        let on_workflows = self.nav.page() == SettingsPage::Workflows;
        if on_workflows && self.workflows.modal_open() && self.guard.prompt().is_none() {
            if let MouseEventKind::Down(MouseButton::Left) = m.kind {
                if let Some(action) = self.workflows.click_modal(m.column, m.row) {
                    return action;
                }
            } else if !matches!(m.kind, MouseEventKind::ScrollUp | MouseEventKind::ScrollDown) {
                return SettingsAction::Stay;
            }
        }
        if self.nav.page() == SettingsPage::Appearance && self.themes.is_open() && self.guard.prompt().is_none() {
            // Theme's list is modal.
            let out = self.themes.mouse(&mut self.form, m);
            return self.theme_outcome(out);
        }
        if self.nav.page() == SettingsPage::General && self.tools.is_open() && self.guard.prompt().is_none() {
            // A tool's list or the Browse prompt is modal.
            let change = self.tools.mouse(&mut self.form, m);
            return write(change);
        }
        if self.nav.page() == SettingsPage::General && self.ssh_layer.is_open() && self.guard.prompt().is_none() {
            return self.ssh_layer.mouse(&mut self.ssh, m);
        }
        if self.guard.prompt().is_some() {
            // The prompt is modal: only its buttons answer.
            return match (m.kind, hit) {
                (MouseEventKind::Down(MouseButton::Left), Some(Hit::PromptSave)) => self.prompt_choose(0),
                (MouseEventKind::Down(MouseButton::Left), Some(Hit::PromptDiscard)) => self.prompt_choose(1),
                (MouseEventKind::Down(MouseButton::Left), Some(Hit::PromptCancel)) => self.prompt_choose(2),
                _ => SettingsAction::Stay,
            };
        }
        // The Agents page's actions menu is modal too: a click outside it
        // closes it.
        if self.nav.page() == SettingsPage::Agents
            && self.agents.menu_open()
            && matches!(m.kind, MouseEventKind::Down(MouseButton::Left))
            && !matches!(hit, Some(Hit::Agents(AgentsHit::MenuItem(_))))
        {
            self.agents.close_menu();
            return SettingsAction::Stay;
        }
        if self.typing() && over_main && hit != Some(Hit::Action(self.action)) {
            // The command being typed keeps the page: Enter saves it, Esc
            // puts it back. The sidebar still answers (through the prompt).
            return SettingsAction::Stay;
        }
        match m.kind {
            _ if over_main && self.nav.page() == SettingsPage::Keybindings => {
                if matches!(m.kind, MouseEventKind::Down(MouseButton::Left)) {
                    self.region = Region::Page;
                }
                keys_action(self.keys.handle_mouse(m))
            }
            MouseEventKind::ScrollUp | MouseEventKind::ScrollDown => {
                let down = matches!(m.kind, MouseEventKind::ScrollDown);
                if over_sidebar {
                    self.region = Region::Sidebar;
                    self.step_stop(down);
                } else if over_main {
                    self.scroll = if down {
                        self.scroll.saturating_add(1)
                    } else {
                        self.scroll.saturating_sub(1)
                    };
                }
                SettingsAction::Stay
            }
            MouseEventKind::Down(MouseButton::Left) => {
                if over_sidebar {
                    self.set_region(Region::Sidebar);
                } else if over_main {
                    self.region = Region::Page;
                }
                match hit {
                    Some(Hit::Stop(stop)) => self.activate_stop(stop),
                    // A click in the field being typed leaves it typing.
                    Some(Hit::Action(i)) if self.typing() && i == self.action => SettingsAction::Stay,
                    Some(Hit::Action(i)) if on_workflows => self.workflows.click_item(i),
                    Some(Hit::Action(i)) if self.nav.page() == SettingsPage::Workspaces => {
                        let ask = self.workspaces.activate(i);
                        self.ask(ask)
                    }
                    Some(Hit::Action(i)) if self.nav.page() == SettingsPage::Properties => {
                        if self.properties.typing() {
                            // A click in the field being typed leaves it
                            // typing; one elsewhere saves it first.
                            if i == self.properties.cursor() {
                                return SettingsAction::Stay;
                            }
                            return save_properties(self.properties.commit_typing());
                        }
                        save_properties(self.properties.activate(i))
                    }
                    Some(Hit::Action(i)) if self.nav.page() == SettingsPage::Issues => {
                        if self.issues.typing() {
                            // A click in the field being typed leaves it
                            // typing; one elsewhere takes what's typed first.
                            if i == self.issues.cursor() {
                                return SettingsAction::Stay;
                            }
                            self.issues.commit_typing();
                        }
                        self.issues.activate(i);
                        issues_action(&mut self.issues)
                    }
                    Some(Hit::Action(i)) if self.nav.page() == SettingsPage::Docs => {
                        if self.docs.typing() {
                            // A click in the field being typed leaves it
                            // typing; one elsewhere saves it first.
                            if i == self.docs.cursor() {
                                return SettingsAction::Stay;
                            }
                            self.docs.commit_typing();
                        }
                        self.docs.activate(i);
                        docs_action(&self.docs)
                    }
                    Some(Hit::Action(i)) if self.nav.page() == SettingsPage::Phones => {
                        self.phones.activate(i);
                        phones_action(&self.phones)
                    }
                    Some(Hit::Action(i)) if self.nav.page() == SettingsPage::Changelog => {
                        if self.changelog.typing() {
                            if i == self.changelog.cursor() {
                                return SettingsAction::Stay;
                            }
                            self.changelog.commit_typing();
                        }
                        self.changelog.activate(i);
                        changelog_action(&self.changelog)
                    }
                    Some(Hit::Action(i)) => self.run_action(i),
                    Some(Hit::Agents(h)) => {
                        let column = m.column.saturating_sub(self.page_x);
                        let outcome = self.agents.click(h, column);
                        self.outcome(outcome)
                    }
                    Some(Hit::Theme(mode)) => {
                        self.open_theme_list_on(Some(mode));
                        SettingsAction::Stay
                    }
                    Some(Hit::Mode(mode)) => {
                        if let Some(i) = self.actions().iter().position(|a| a.does == Does::Mode) {
                            self.action = i;
                        }
                        write(self.form.choose_mode(mode, &crate::theme::environment()))
                    }
                    Some(Hit::AppIcon(icon)) => {
                        if let Some(i) = self.actions().iter().position(|a| a.does == Does::AppIcon) {
                            self.action = i;
                        }
                        write(self.form.choose_app_icon(icon))
                    }
                    _ => SettingsAction::Stay,
                }
            }
            _ => SettingsAction::Stay,
        }
    }

    // --- drawing -------------------------------------------------------------

    /// Draw the settings sidebar into `sidebar` (the sidebar column's content
    /// rect) and the shown page into `main`.
    pub(crate) fn render(&mut self, f: &mut Frame, sidebar: Rect, main: Rect, chrome: &Chrome<'_>) {
        self.render_layers(f, sidebar, main, chrome);
        // The button under the pointer lifts, found in what was drawn last
        // (whatever layer is on top).
        let x = sidebar.x.min(main.x);
        let area = Rect { x, width: main.right().saturating_sub(x), ..main };
        self.buttons = button::drawn(f.buffer_mut(), area);
        self.button_lit = button::light_hovered(f.buffer_mut(), &self.buttons, chrome.pointer);
    }

    fn render_layers(&mut self, f: &mut Frame, sidebar: Rect, main: Rect, chrome: &Chrome<'_>) {
        self.hits.clear();
        self.hover_rects.clear();
        self.hover_shown = None;
        let moves = moves(chrome.keymaps, chrome.style);
        self.has_project = chrome.has_project;
        if let Some(editor) = self.editor.as_mut() {
            // Both columns, as the desktop's editor takes the window.
            let x = sidebar.x.min(main.x);
            let area = Rect { x, width: main.right().saturating_sub(x), ..main };
            editor.render(f, area, chrome.status, &moves);
            if self.guard.prompt().is_some() {
                self.render_prompt(f, area);
            }
            return;
        }
        if let Some(editor) = self.agent_editor.as_mut() {
            let x = sidebar.x.min(main.x);
            let area = Rect { x, width: main.right().saturating_sub(x), ..main };
            editor.render(f, area, chrome.status, &moves);
            if self.guard.prompt().is_some() {
                self.render_prompt(f, area);
            }
            return;
        }
        self.render_sidebar(f, sidebar, chrome.project_label);
        let on_workflows = self.nav.page() == SettingsPage::Workflows;
        let hints = if self.keys_focused() {
            self.keys.hints()
        } else if on_workflows && (self.region == Region::Page || self.workflows.modal_open()) {
            self.workflows.hints(&moves)
        } else if self.region == Region::Page && self.nav.page() == SettingsPage::Agents {
            self.agents.hints(&moves)
        } else if self.nav.page() == SettingsPage::Appearance && self.themes.is_open() {
            theme_list::HINTS.to_string()
        } else if self.nav.page() == SettingsPage::General && self.tools.is_open() {
            self.tools.hints(&moves)
        } else if self.nav.page() == SettingsPage::General && self.ssh_layer.is_open() {
            self.ssh_layer.hints(&moves)
        } else {
            hints(self.region, self.nav.page(), self.typing(), &moves)
        };
        self.has_project = chrome.has_project;
        // What's over the page (a prompt, a menu, a form) takes the pointer.
        let pointer = chrome.pointer.filter(|_| !self.page_covered());
        self.render_page(f, main, chrome.status, &hints, pointer);
        if on_workflows {
            self.workflows.render_modal(f, main);
        }
        if self.nav.page() == SettingsPage::Agents {
            self.render_agents_menu(f, main);
        }
        if self.nav.page() == SettingsPage::General {
            self.tools.render(&self.form, f, main);
            self.ssh_layer.render(&self.ssh, f, main);
        }
        if self.nav.page() == SettingsPage::Appearance {
            self.themes.render(f, main);
        }
        if self.nav.page() == SettingsPage::Workspaces {
            self.workspaces.render_layer(f, main);
        }
        if self.guard.prompt().is_some() || self.prompt_saving() {
            self.render_prompt(f, main);
        }
    }

    fn render_sidebar(&mut self, f: &mut Frame, area: Rect, project_label: &str) {
        if area.width == 0 || area.height == 0 {
            return;
        }
        let focused = self.region == Region::Sidebar;
        let bottom = area.bottom();
        let mut y = area.y;
        let back = Rect {
            y,
            height: panel::BACK_BLOCK_H.min(area.height),
            ..area
        };
        panel::render_back_button(
            f,
            back,
            focused && self.stop == Stop::Back,
            "Settings",
            Style::default().fg(palette().white).add_modifier(Modifier::BOLD),
        );
        self.hits.push((back, Hit::Stop(Stop::Back)));
        y = (y + panel::BACK_BLOCK_H + 1).min(bottom);
        let inner_x = area.x + 1;
        let inner_w = area.width.saturating_sub(2);
        let sections = self.nav.available().sections();
        // Each page is a nav block's line with a separator between (two
        // lines a page). A terminal too short for every page that way (an
        // 80x24 one) draws a line a page, so none falls off the bottom.
        let spaced: u16 = sections
            .iter()
            .map(|s| {
                let header = match s.header {
                    Header::Title(_) => 1,
                    Header::Project => 2,
                };
                let pages = if s.pages.is_empty() { 0 } else { 2 * s.pages.len() as u16 + 1 };
                header + pages
            })
            .sum();
        let compact = spaced > bottom - y;
        for section in sections {
            if y >= bottom {
                break;
            }
            match section.header {
                Header::Title(title) => {
                    let row = Rect { x: area.x + PAD, y, width: area.width.saturating_sub(PAD), height: 1 };
                    f.render_widget(
                        Paragraph::new(Span::styled(
                            title.to_string(),
                            Style::default().fg(palette().muted).add_modifier(Modifier::BOLD),
                        )),
                        row,
                    );
                    y += 1;
                }
                Header::Project => {
                    // A divider, then the switcher's row.
                    if y < bottom {
                        let rule = Rect { x: inner_x, y, width: inner_w, height: 1 };
                        f.render_widget(
                            Paragraph::new(Span::styled(
                                "─".repeat(inner_w as usize),
                                Style::default().fg(palette().ansi_dark_gray),
                            )),
                            rule,
                        );
                        y += 1;
                    }
                    if y < bottom {
                        let row = Rect { x: inner_x, y, width: inner_w, height: 1 };
                        let selected = self.stop == Stop::Switcher;
                        // The desktop's switcher: the project's name, its
                        // chevron at the right (a dropdown's `▾` here).
                        let w = inner_w as usize;
                        let name = panel::truncate_right(&format!(" {project_label}"), w.saturating_sub(3));
                        let pad = w.saturating_sub(panel::display_width(&name) + 2);
                        let text = format!("{name}{}▾ ", " ".repeat(pad));
                        let line = if selected {
                            Line::from(Span::styled(text, selected_style(focused)))
                        } else {
                            Line::from(vec![
                                Span::styled(name, Style::default().fg(palette().white).add_modifier(Modifier::BOLD)),
                                Span::raw(" ".repeat(pad)),
                                Span::styled("▾ ", Style::default().fg(palette().muted)),
                            ])
                        };
                        f.render_widget(Paragraph::new(line), row);
                        self.hits.push((Rect { x: area.x, width: area.width, ..row }, Hit::Stop(Stop::Switcher)));
                        y += 1;
                    }
                }
            }
            if section.pages.is_empty() {
                continue;
            }
            // The pages as a nav block (the sidebar's half-block selection).
            let selected = section.pages.iter().position(|p| self.stop == Stop::Page(*p));
            let width = inner_w as usize;
            let content: Vec<Line> = section
                .pages
                .iter()
                .enumerate()
                .map(|(i, p)| {
                    page_line(*p, selected == Some(i), focused, *p == self.nav.page(), width)
                })
                .collect();
            let (lines, step, first) = if compact {
                (content, 1, 0)
            } else {
                (crate::sidebar::bleed_block_lines(content, selected, width, palette().selection), 2, 1)
            };
            let height = (lines.len() as u16).min(bottom - y);
            f.render_widget(
                Paragraph::new(lines),
                Rect { x: inner_x, y, width: inner_w, height },
            );
            for (i, p) in section.pages.iter().enumerate() {
                let row_y = y + step * i as u16 + first;
                if row_y < bottom {
                    self.hits.push((
                        Rect { x: area.x, y: row_y, width: area.width, height: 1 },
                        Hit::Stop(Stop::Page(*p)),
                    ));
                }
            }
            y = (y + height).min(bottom);
        }
    }

    /// Whether something drawn over the page holds it: the unsaved-edits
    /// prompt, a page's menu, modal or form.
    fn page_covered(&self) -> bool {
        self.guard.prompt().is_some()
            || match self.nav.page() {
                SettingsPage::Workflows => self.workflows.modal_open(),
                SettingsPage::Agents => self.agents.menu_open(),
                SettingsPage::Workspaces => self.workspaces.modal(),
                SettingsPage::General => self.tools.is_open() || self.ssh_layer.is_open(),
                SettingsPage::Appearance => self.themes.is_open(),
                _ => false,
            }
    }

    /// Whether the pointer at `pointer` lights a different table row than
    /// the last draw did (the shell repaints when it does).
    pub(crate) fn hover_moved(&self, pointer: Option<(u16, u16)>) -> bool {
        let button = pointer.and_then(|(x, y)| self.buttons.iter().copied().find(|r| panel::in_rect(*r, x, y)));
        hovered(&self.hover_rects, pointer) != self.hover_shown || button != self.button_lit
    }

    fn render_page(&mut self, f: &mut Frame, area: Rect, status: Option<&str>, hints: &str, pointer: Option<(u16, u16)>) {
        if area.width == 0 || area.height == 0 {
            return;
        }
        // The bottom rows: the status line (when there is one) over the key
        // hints. A one-row area keeps only the hints.
        let mut body = area;
        let hint_row = Rect { y: area.bottom() - 1, height: 1, ..area };
        body.height -= 1;
        render_band(f, hint_row, hints, Style::default().fg(palette().muted).bg(palette().status_bar));
        if let Some(status) = status.filter(|s| !s.is_empty()) {
            if body.height > 1 {
                let row = Rect { y: body.bottom() - 1, height: 1, ..body };
                body.height -= 1;
                render_band(f, row, status, Style::default().fg(palette().yellow));
            }
        }
        let content = Rect {
            x: area.x + PAD,
            y: body.y + 1.min(body.height),
            width: area.width.saturating_sub(PAD * 2),
            height: body.height.saturating_sub(1),
        };
        if content.width == 0 || content.height == 0 {
            return;
        }
        if self.nav.page() == SettingsPage::Keybindings {
            let focused = self.region == Region::Page;
            self.hover_shown = self.keys.render(f, content, focused, pointer, &mut self.hover_rects);
            return;
        }
        self.page_x = content.x;
        let actions = self.actions();
        self.action = self.action.min(actions.len().saturating_sub(1));
        let rows = self.page_rows(content.width as usize, content.height as usize, &actions);
        let focus = match self.nav.page() {
            SettingsPage::Workflows => self.workflows.cursor(),
            SettingsPage::Workspaces => self.workspaces.cursor(),
            SettingsPage::Properties => self.properties.cursor(),
            SettingsPage::Issues => self.issues.cursor(),
            SettingsPage::Docs => self.docs.cursor(),
            SettingsPage::Changelog => self.changelog.cursor(),
            SettingsPage::Phones => self.phones.cursor(),
            _ => self.action,
        };
        // Keep the focused rows in view: the last marked, then the first (an
        // editor marks its caret and its buttons), then clamp to the content.
        let max = (rows.len() as u16).saturating_sub(content.height);
        if self.region == Region::Page {
            let focused = |r: &Row| r.focus || (r.action.is_some() && r.action == Some(focus));
            let first = rows.iter().position(focused);
            let last = rows.iter().rposition(focused);
            for at in [last, first].into_iter().flatten() {
                // A row with more below it stays off the last line, which
                // says "↓ more".
                let room = if at + 1 < rows.len() { content.height.saturating_sub(1).max(1) } else { content.height };
                let at = at as u16;
                if at < self.scroll {
                    self.scroll = at;
                } else if at >= self.scroll + room {
                    self.scroll = at + 1 - room;
                }
            }
        }
        self.scroll = self.scroll.min(max);
        let clipped_below = self.scroll < max;
        let shown = rows.iter().skip(self.scroll as usize).take(content.height as usize);
        let shown_h = (content.height as usize).saturating_sub(usize::from(clipped_below));
        // Each table line's rect (out in the gutter), then the row the
        // pointer is on: all its lines draw lit.
        for (i, row) in shown.clone().take(shown_h).enumerate() {
            if let Some(key) = row.table_row {
                let rect = Rect { y: content.y + i as u16, height: 1, ..content };
                self.hover_rects.push((bleed_rect(rect, area), key));
            }
        }
        self.hover_shown = hovered(&self.hover_rects, pointer);
        for (i, row) in shown.enumerate() {
            let rect = Rect { y: content.y + i as u16, height: 1, ..content };
            let last = i as u16 + 1 == content.height;
            if last && clipped_below {
                // There's more below: say so on the last row.
                f.render_widget(
                    Paragraph::new(Span::styled("↓ more", Style::default().fg(palette().muted))),
                    rect,
                );
                continue;
            }
            if row.table_row.is_some() {
                let lit = row.table_row == self.hover_shown;
                let line = row.hover.as_ref().filter(|_| lit).unwrap_or(&row.line);
                f.render_widget(Paragraph::new(line.clone()), bleed_rect(rect, area));
            }
            // Every row comes drawn, its focus included; a table's line
            // draws out in the gutter, above.
            let line = row.table_row.is_none().then(|| row.line.clone());
            if let Some(line) = line {
                f.render_widget(Paragraph::new(line), rect);
            }
            if !row.targets.is_empty() {
                for &(x, w, hit) in &row.targets {
                    let r = Rect { x: content.x + x, width: w, ..rect }.intersection(content);
                    self.hits.push((r, hit));
                }
            } else if let Some(a) = row.action {
                self.hits.push((Rect { x: area.x, width: area.width, ..rect }, Hit::Action(a)));
            }
            if let Some(hit) = row.hit.filter(|_| row.targets.is_empty()) {
                let full = Rect { x: area.x, width: area.width, ..rect };
                match row.split {
                    // Two targets on one row: left of `at`, and from it on.
                    Some((at, right)) => {
                        let at = (content.x + at).min(full.right());
                        self.hits.push((Rect { width: at - full.x, ..full }, hit));
                        self.hits.push((Rect { x: at, width: full.right() - at, ..full }, right));
                    }
                    None => self.hits.push((full, hit)),
                }
            }
        }
    }

    /// The shown page's rows at `width` (`height` rows of content).
    fn page_rows(&mut self, width: usize, height: usize, actions: &[PageAction]) -> Vec<Row> {
        match self.nav.page() {
            SettingsPage::General => {
                let focus = (self.region == Region::Page).then_some(self.action);
                general_rows(&self.general, &self.form, &self.ssh, self.save_error.as_deref(), width, actions, focus)
            }
            SettingsPage::Appearance => {
                let focus = (self.region == Region::Page).then_some(self.action);
                appearance_rows(&self.general, &self.form, self.save_error.as_deref(), width, actions, focus)
            }
            SettingsPage::Terminal => terminal_rows(width),
            SettingsPage::Phones => self.phones.rows(width, self.region == Region::Page),
            SettingsPage::Orchestrator => {
                let focus = (self.region == Region::Page).then_some(self.action);
                let has_project = self.orch_load.project().is_some();
                orchestrator_rows(&self.orchestrator, has_project, width, actions, focus)
            }
            SettingsPage::Navigation => {
                let focus = (self.region == Region::Page).then_some(self.action);
                let has_project = self.nav_load.project().is_some();
                navigation_rows(&self.navigation, has_project, width, actions, focus)
            }
            SettingsPage::Workflows => self.workflows.rows(width, self.region == Region::Page, self.has_project),
            SettingsPage::Properties => self.properties.rows(width, self.region == Region::Page, self.has_project),
            SettingsPage::Issues => self.issues.rows(width, self.region == Region::Page, self.has_project),
            SettingsPage::Docs => self.docs.rows(width, self.region == Region::Page, self.has_project),
            SettingsPage::Changelog => self.changelog.rows(width, self.region == Region::Page, self.has_project),
            SettingsPage::Agents => {
                let focused = self.region == Region::Page;
                self.agents.rows(width, height, focused)
            }
            SettingsPage::Workspaces => self
                .workspaces
                .rows(width, self.region == Region::Page)
                .into_iter()
                .map(|r| Row {
                    action: r.item,
                    table_row: r.table_row,
                    hover: r.hover,
                    targets: r.targets.into_iter().map(|(x, w, i)| (x, w, Hit::Action(i))).collect(),
                    ..Row::text(r.line)
                })
                .collect(),
            // Keybindings draws itself.
            SettingsPage::Keybindings => Vec::new(),
        }
    }

    /// The Agents page's actions menu, over the page: the row's actions,
    /// each with its key; the selected one, when refused, with why.
    fn render_agents_menu(&mut self, f: &mut Frame, area: Rect) {
        let Some((name, items)) = self.agents.menu_lines() else {
            return;
        };
        let width = 46.min(area.width);
        let text_w = width.saturating_sub(4) as usize;
        let mut lines: Vec<(Line, Option<usize>)> = Vec::new();
        for (i, item) in items.iter().enumerate() {
            // The label and its key, as the other menus draw them.
            let (label, key) = match item.label.rsplit_once("  ") {
                Some((label, key)) => (label.to_string(), key.to_string()),
                None => (item.label.clone(), String::new()),
            };
            lines.push((menu_line(&label, &key, text_w + 2, item.selected, item.why.is_some()), Some(i)));
            if let (true, Some(why)) = (item.selected, &item.why) {
                for part in shelbi_app::overlay::error_log::wrap(why, text_w.saturating_sub(2).max(1)) {
                    lines.push((Line::from(Span::styled(format!("   {part}"), Style::default().fg(palette().yellow))), None));
                }
            }
        }
        let height = (lines.len() as u16 + 2).min(area.height);
        if width < 12 || height < 3 {
            return;
        }
        let rect = Rect {
            x: area.x + (area.width - width) / 2,
            y: area.y + (area.height - height) / 2,
            width,
            height,
        };
        let content = overlay_panel(f, rect, area, Some(&name));
        let inner = Rect { x: content.x - 1, width: content.width + 2, ..content };
        for (n, (line, item)) in lines.into_iter().take(inner.height as usize).enumerate() {
            let r = Rect { y: inner.y + n as u16, height: 1, ..inner };
            f.render_widget(Paragraph::new(line), r);
            if let Some(i) = item {
                self.hits.insert(0, (r, Hit::Agents(AgentsHit::MenuItem(i))));
            }
        }
    }

    fn render_prompt(&mut self, f: &mut Frame, area: Rect) {
        // The desktop's leave dialog: "Save changes to {name}?", what's
        // unsaved, then Cancel, Discard and Save at the right.
        let (name, what) = if self.guard.prompt() == Some(&Leave::Editor) {
            ("the shared instructions".to_string(), "the shared instructions")
        } else if let Some(editor) = self.editor.as_ref() {
            (editor.name().to_string(), "this workflow")
        } else if let Some(editor) = self.agent_editor.as_ref() {
            (editor.name().to_string(), "this agent")
        } else {
            (self.nav.page().label().to_string(), "this page")
        };
        let saving = self.prompt_saving();
        let body = if saving { "Saving…".to_string() } else { format!("Your edits to {what} haven’t been saved.") };
        let buttons = leave_buttons(self.prompt_choice, !saving);
        let hint = if saving { "" } else { LEAVE_HINT };
        let title = format!("Save changes to {name}?");
        let at = render_dialog(f, area, 60, &title, &[(body, Style::default().fg(palette().foreground))], &buttons, hint);
        let hits = [Hit::PromptSave, Hit::PromptDiscard, Hit::PromptCancel];
        for (r, i) in at.into_iter().filter(|_| !saving) {
            self.hits.push((r, hits[i]));
        }
    }
}

/// A preference change to save, if there is one.
fn write(change: Option<Change>) -> SettingsAction {
    change.map_or(SettingsAction::Stay, SettingsAction::Write)
}

/// What the shell does for a Keybindings page action.
fn keys_action(action: KeysAction) -> SettingsAction {
    match action {
        KeysAction::Stay => SettingsAction::Stay,
        KeysAction::Save(change) => SettingsAction::SaveKeys(change),
        KeysAction::OpenFile => SettingsAction::OpenKeys,
    }
}

/// One rendered page row: a line of text, or one of the page's actions
/// (drawn with its focus state at render time).
pub(crate) struct Row {
    line: Line<'static>,
    action: Option<usize>,
    /// What a click on it hits (a page that draws its own focus).
    hit: Option<Hit>,
    /// It holds the page's focus: scrolling keeps it in view.
    focus: bool,
    /// A second click target on the row: from this column of the page's
    /// text on, this hit.
    split: Option<(u16, Hit)>,
    /// A table's line: the table row it belongs to (the pointer lights all
    /// of a row's lines), drawn [`table::BLEED`] columns out into the
    /// gutter.
    table_row: Option<HoverKey>,
    /// The table line as drawn while the pointer is on its row.
    hover: Option<Line<'static>>,
    /// Buttons on the row (`x`, `w`, what a click on each hits) in place of
    /// the whole row's `action` or `hit` as click targets.
    targets: Vec<(u16, u16, Hit)>,
}

impl Row {
    fn text(line: Line<'static>) -> Row {
        Row { line, action: None, hit: None, focus: false, split: None, table_row: None, hover: None, targets: Vec::new() }
    }

    /// A line of a [`section_heading`], its buttons running `actions`
    /// (indexed as the heading's buttons were); the row holds the focus of
    /// the first one's action, if any.
    pub(crate) fn heading(h: HeadingLine, actions: &[Option<usize>]) -> Row {
        let action = h.targets.iter().find_map(|&(_, _, b)| actions.get(b).copied().flatten());
        let hits: Vec<Option<Hit>> = actions.iter().map(|a| a.map(Hit::Action)).collect();
        Row { action, ..Row::buttons(h, &hits, false) }
    }

    /// A line holding buttons (a [`section_heading`]'s, a row of
    /// [`button::row`]'s), each hitting `hits[i]`; `focus` when one of them
    /// holds the page's focus.
    pub(crate) fn buttons(h: HeadingLine, hits: &[Option<Hit>], focus: bool) -> Row {
        let targets: Vec<(u16, u16, Hit)> =
            h.targets.iter().filter_map(|&(x, w, b)| hits.get(b).copied().flatten().map(|hit| (x, w, hit))).collect();
        Row { targets, focus, ..Row::text(h.line) }
    }

    /// Table `table`'s line `l`: drawn out in the gutter, lit with its row.
    /// The header and its rule draw out too, but nothing lights them.
    pub(crate) fn table(l: TableLine, table: u8) -> Row {
        let key = (table, l.row.unwrap_or(usize::MAX));
        Row { table_row: Some(key), hover: l.hover, ..Row::text(l.line) }
    }

    /// A row a click hits, drawn focused (or not) by the page.
    fn hit(line: Line<'static>, hit: Hit, focus: bool) -> Row {
        Row { hit: Some(hit), focus, ..Row::text(line) }
    }

    fn blank() -> Row {
        Row::text(Line::raw(""))
    }
}

/// A mode's theme field on the Appearance page: the theme that mode
/// paints, as its row in the list draws it (the swatch strip with its
/// sidebar, then its name), with `⏎` to open the list on its section.
fn theme_field(form: &GeneralForm, mode: Appearance, focused: bool, width: usize) -> Line<'static> {
    use shelbi_app::settings::theme_gallery::Preview;
    use shelbi_app::theme::ThemeChoice;
    let choice = form.client_theme().slot(mode);
    let preview = match choice {
        ThemeChoice::Palette(p) => Preview::from_colors(&p.colors()),
        ThemeChoice::Roadster | ThemeChoice::Omarchy => {
            Preview::from_theme(&shelbi_app::theme::catalog::roadster(mode))
        }
    };
    let name = theme_gallery::card_name(mode, choice);
    let fill = if focused { palette().input_focus } else { palette().input };
    let text = Style::default().fg(palette().foreground).bg(fill);
    let quiet = Style::default().fg(palette().muted).bg(fill);
    let mut spans = vec![Span::styled(" ", text)];
    spans.extend(theme_list::strip(&preview));
    let hint = "⏎ change ";
    let used = 1 + theme_list::STRIP_W + 2 + panel::display_width(name) + 1;
    let gap = width.saturating_sub(used + panel::display_width(hint));
    spans.push(Span::styled(format!("  {name} "), text));
    spans.push(Span::styled(" ".repeat(gap), text));
    spans.push(Span::styled(hint, quiet));
    Line::from(spans)
}

/// What the resolver says about the TUI's theme setting: a key that names
/// nothing Shelbi ships, or the Omarchy mode where Omarchy isn't running.
fn theme_notice(form: &GeneralForm) -> Option<String> {
    use shelbi_app::theme::resolve;
    let unknown = form.saved().map(|p| p.unknown_themes.clone()).unwrap_or_default();
    let resolved = resolve::resolve(form.client_theme(), &crate::theme::environment());
    resolve::with_unknown(resolved, &unknown).notice.map(|n| n.message())
}

/// The Appearance page: the mode, each mode's theme, and the app icon. Each
/// focusable row sits at its index in `actions`.
fn appearance_rows(
    job: &Job<GeneralSummary>,
    form: &GeneralForm,
    save_error: Option<&str>,
    width: usize,
    actions: &[PageAction],
    focus: Option<usize>,
) -> Vec<Row> {
    use shelbi_app::theme::resolve::{self, mode_label, modes};
    let at = |does: &Does| actions.iter().position(|a| a.does == *does);
    let mut rows = vec![Row::text(Line::from(Span::styled(
        "Appearance",
        Style::default().fg(palette().white).add_modifier(Modifier::BOLD),
    )))];
    wrapped(
        &mut rows,
        "The TUI's mode, a theme for each mode, and the app icon, saved to config.yaml as you change them. The desktop app has its own theme.",
        width,
        Style::default().fg(palette().muted),
    );
    if let Some(e) = save_error {
        wrapped(&mut rows, &format!("Couldn't save: {e}"), width, Style::default().fg(palette().red));
    }
    if let Some(message) = form.status().message() {
        let color = match form.status() {
            SaveStatus::Failed(_) => palette().red,
            SaveStatus::Saved => palette().green,
            _ => palette().yellow,
        };
        wrapped(&mut rows, &message, width, Style::default().fg(color));
    }
    rows.push(Row::blank());
    match job.state() {
        JobState::Idle | JobState::Running => {
            rows.push(Row::text(Line::from(Span::styled(
                "Loading…",
                Style::default().fg(palette().muted).add_modifier(Modifier::ITALIC),
            ))));
            return rows;
        }
        JobState::Failed(e) => {
            wrapped(&mut rows, &format!("Couldn't read the settings: {e}"), width, Style::default().fg(palette().red));
            wrapped(&mut rows, "Press r to try again.", width, Style::default().fg(palette().muted));
            return rows;
        }
        JobState::Done(_) => {}
    }
    if let Some(e) = form.unreadable() {
        wrapped(&mut rows, &format!("config.yaml doesn't read: {e}"), width, Style::default().fg(palette().red));
        wrapped(
            &mut rows,
            "Shelbi leaves it as it is. Fix it in your editor; Settings reads it again when you come back.",
            width,
            Style::default().fg(palette().muted),
        );
        return rows;
    }
    let env = crate::theme::environment();
    if let Some(i) = at(&Does::Mode) {
        heading(&mut rows, "Theme");
        // The mode: which of the two themes paints (Omarchy: neither, its
        // own active theme).
        rows.push(Row::text(textbox::label("Mode", focus == Some(i), false, width)));
        let offered = modes(env.omarchy.is_some());
        let labels: Vec<&str> = offered.iter().map(|m| mode_label(*m)).collect();
        let chosen = offered.iter().position(|m| *m == form.mode(&env)).unwrap_or(0);
        let (lines, spots) = button::segmented(&labels, chosen, focus == Some(i), width);
        let targets: Vec<(u16, u16, Hit)> =
            spots.iter().zip(offered).map(|(&(x, w), mode)| (x, w, Hit::Mode(*mode))).collect();
        for line in lines {
            rows.push(Row { action: Some(i), targets: targets.clone(), ..Row::text(line) });
        }
        let follows = crate::theme::omarchy_active()
            .map(|a| theme_gallery::omarchy_theme_name(&a.name))
            .filter(|n| !n.is_empty() && form.mode(&env) == ThemePreference::Omarchy);
        let note = match follows {
            Some(name) => format!("Following Omarchy's theme: {name}."),
            None => "Auto follows your terminal's background, light or dark.".to_string(),
        };
        wrapped(&mut rows, &note, width, Style::default().fg(palette().muted));
        rows.push(Row::blank());
    }
    let active = resolve::resolve(form.client_theme(), &env).section;
    for mode in theme_gallery::SECTION_ORDER {
        let Some(i) = at(&Does::Theme(mode)) else { continue };
        let title = theme_gallery::section_title(mode);
        let label = if active == Some(mode) { format!("{title} · active") } else { title.to_string() };
        rows.push(Row::text(textbox::label(&label, focus == Some(i), false, width)));
        rows.push(Row::hit(theme_field(form, mode, focus == Some(i), width), Hit::Theme(mode), focus == Some(i)));
        rows.push(Row::blank());
    }
    if at(&Does::Theme(Appearance::Dark)).is_some() {
        if let Some(notice) = theme_notice(form) {
            wrapped(&mut rows, &notice, width, Style::default().fg(palette().yellow));
        }
        wrapped(
            &mut rows,
            "⏎ on a theme lists them all: ↑↓ preview each one live, ←→ change the mode, ⏎ keeps it. Roadster Dark follows your terminal's colors; any other theme paints its own.",
            width,
            Style::default().fg(palette().muted),
        );
        rows.push(Row::blank());
    }
    if let Some(i) = at(&Does::AppIcon) {
        // Shared with the desktop app, whose picker shows the icons as
        // tiles: here, one segment per icon, by name.
        rows.push(Row::text(textbox::label("App icon", focus == Some(i), false, width)));
        let labels: Vec<&str> = AppIcon::ALL.iter().map(|icon| icon.label()).collect();
        let chosen = AppIcon::ALL.iter().position(|icon| *icon == form.app_icon()).unwrap_or(0);
        let (mut lines, at) = button::segmented(&labels, chosen, focus == Some(i), width);
        let mut targets: Vec<(u16, u16, Hit)> =
            at.iter().zip(AppIcon::ALL).map(|(&(x, w), icon)| (x, w, Hit::AppIcon(icon))).collect();
        if at.len() < labels.len() {
            // Too narrow for every name (the segments would cut off,
            // the chosen one with them): the chosen one alone, a click
            // on it the next, as Enter and → step.
            let next = AppIcon::ALL[(chosen + 1) % AppIcon::ALL.len()];
            let (one, at) = button::segmented(&labels[chosen..=chosen], 0, focus == Some(i), width);
            lines = one;
            targets = at.iter().map(|&(x, w)| (x, w, Hit::AppIcon(next))).collect();
        }
        for line in lines {
            rows.push(Row { action: Some(i), targets: targets.clone(), ..Row::text(line) });
        }
        wrapped(
            &mut rows,
            "About draws it here, and the desktop app wears it in the Dock and its About.",
            width,
            Style::default().fg(palette().muted),
        );
        rows.push(Row::blank());
    }
    rows
}

/// The General page: the editor and diff tool, then where this
/// computer's settings and the shown project's live, and the Open in editor
/// paths. Each focusable row sits at its index in `actions`.
fn general_rows(
    job: &Job<GeneralSummary>,
    form: &GeneralForm,
    ssh: &SshTable,
    save_error: Option<&str>,
    width: usize,
    actions: &[PageAction],
    focus: Option<usize>,
) -> Vec<Row> {
    let at = |does: &Does| actions.iter().position(|a| a.does == *does);
    let mut rows = vec![Row::text(Line::from(Span::styled(
        "General",
        Style::default().fg(palette().white).add_modifier(Modifier::BOLD),
    )))];
    wrapped(&mut rows, "Your editor and diff tool, saved to config.yaml as you change them.", width, Style::default().fg(palette().muted));
    if let Some(e) = save_error {
        wrapped(&mut rows, &format!("Couldn't save: {e}"), width, Style::default().fg(palette().red));
    }
    if let Some(message) = form.status().message() {
        let color = match form.status() {
            SaveStatus::Failed(_) => palette().red,
            SaveStatus::Saved => palette().green,
            _ => palette().yellow,
        };
        wrapped(&mut rows, &message, width, Style::default().fg(color));
    }
    rows.push(Row::blank());
    let label_w = label_width(width);
    let summary = match job.state() {
        JobState::Idle | JobState::Running => {
            rows.push(Row::text(Line::from(Span::styled(
                "Loading…",
                Style::default().fg(palette().muted).add_modifier(Modifier::ITALIC),
            ))));
            None
        }
        JobState::Failed(e) => {
            wrapped(&mut rows, &format!("Couldn't read the settings: {e}"), width, Style::default().fg(palette().red));
            wrapped(&mut rows, "Press r, or choose Try again.", width, Style::default().fg(palette().muted));
            None
        }
        JobState::Done(summary) => Some(summary),
    };
    if let Some(summary) = summary {
        if let Some(e) = form.unreadable() {
            heading(&mut rows, "Editor and diff tool");
            wrapped(&mut rows, &format!("config.yaml doesn't read: {e}"), width, Style::default().fg(palette().red));
            wrapped(
                &mut rows,
                "Shelbi leaves it as it is. Fix it in your editor; Settings reads it again when you come back.",
                width,
                Style::default().fg(palette().muted),
            );
            rows.push(Row::blank());
        }
        if at(&Does::Tool(ToolSetting::Editor)).is_some() {
            heading(&mut rows, "Editor and diff tool");
            for setting in [ToolSetting::Editor, ToolSetting::DiffTool] {
                if let Some(i) = at(&Does::Tool(setting)) {
                    tool_rows(&mut rows, form, setting, focus == Some(i), i, label_w, width);
                    rows.push(Row::blank());
                }
            }
        }
        if let Some(i) = at(&Does::DefaultShell) {
            default_shell_rows(&mut rows, form, focus == Some(i), i, width);
            rows.push(Row::blank());
        }
        if let Some(group) = form.tailscale_group() {
            tailscale_rows(&mut rows, form, group, ssh, &at, focus, width);
            rows.push(Row::blank());
        }
        heading(&mut rows, "This computer");
        let g = &summary.global;
        field(&mut rows, "Settings folder", &summary::display_path(&g.home), label_w, width, None);
        let (config, color) = match &g.config {
            FileState::Present(_) => ("Your settings".to_string(), None),
            FileState::Missing(_) => ("Not created yet: the defaults apply".to_string(), None),
            FileState::Invalid { error, .. } => (format!("Doesn't read: {error}"), Some(palette().red)),
        };
        field(&mut rows, "config.yaml", &config, label_w, width, color);
        let mut keys = match &g.keys {
            FileState::Present(_) => "Your overrides".to_string(),
            FileState::Missing(_) => "Built-in defaults".to_string(),
            FileState::Invalid { error, .. } => format!("Doesn't read: {error}"),
        };
        let mut keys_color = None;
        if g.keymap_problems > 0 {
            keys.push_str(&format!(" · {}", summary::count(g.keymap_problems, "problem")));
            keys_color = Some(palette().yellow);
        }
        field(&mut rows, "keys.yaml", &keys, label_w, width, keys_color);
        if let Some(i) = actions.iter().position(|a| matches!(a.does, Does::EditFile(_))) {
            rows.push(Row::blank());
            action_buttons(&mut rows, actions, i..i + 1, focus, width);
        }
        rows.push(Row::blank());
        match &summary.project {
            None => {
                heading(&mut rows, "Project");
                wrapped(&mut rows, "No project is open.", width, Style::default().fg(palette().foreground));
                wrapped(
                    &mut rows,
                    "Switch to a project, or add one, to see where its settings live.",
                    width,
                    Style::default().fg(palette().muted),
                );
            }
            Some(Err(e)) => {
                heading(&mut rows, "Project");
                wrapped(&mut rows, &format!("Couldn't read this project's settings: {e}"), width, Style::default().fg(palette().red));
                wrapped(
                    &mut rows,
                    "Try again, fix its project settings in your editor, or switch project.",
                    width,
                    Style::default().fg(palette().muted),
                );
            }
            Some(Ok(p)) => project_rows(&mut rows, p, label_w, width),
        }
    }
    // The summary's own actions, after everything above, then About.
    let about = at(&Does::Run(Effect::OpenAbout)).unwrap_or(actions.len());
    let first = actions[..about]
        .iter()
        .position(|a| matches!(a.does, Does::Run(_) | Does::Reload))
        .unwrap_or(about);
    if first < about {
        rows.push(Row::blank());
        let title = match job.done().and_then(|s| s.project.as_ref()) {
            Some(Ok(_)) => "Open in editor",
            _ => "What you can do",
        };
        heading(&mut rows, title);
        rows.push(Row::blank());
        action_buttons(&mut rows, actions, first..about, focus, width);
    }
    if about < actions.len() {
        rows.push(Row::blank());
        heading(&mut rows, "About");
        rows.push(Row::blank());
        action_buttons(&mut rows, actions, about..about + 1, focus, width);
    }
    rows
}

/// Page actions `range` as Secondary buttons flowing left to right, a new
/// band of three rows when the next won't fit; a lone one has its note
/// (what it opens, the version) beside it.
fn action_buttons(rows: &mut Vec<Row>, actions: &[PageAction], range: std::ops::Range<usize>, focus: Option<usize>, width: usize) {
    let lone = range.len() == 1;
    let mut band: Vec<(Button, Option<usize>)> = Vec::new();
    let mut used = 0;
    for i in range {
        let b = Button::secondary(&actions[i].label).focused(focus == Some(i));
        let w = b.width() + if band.is_empty() { 0 } else { button::GAP };
        if !band.is_empty() && used + w > width {
            button_rows(rows, &band, width, Align::Left);
            band.clear();
            used = 0;
        }
        used += b.width() + if band.is_empty() { 0 } else { button::GAP };
        band.push((b, Some(i)));
    }
    let at = rows.len();
    button_rows(rows, &band, width, Align::Left);
    if let (true, Some((b, Some(i)))) = (lone, band.first()) {
        if let (Some(note), Some(row)) = (&actions[*i].note, rows.get_mut(at + 1)) {
            if b.width() + 2 + panel::display_width(note) <= width {
                row.line.spans.push(Span::styled(format!("  {note}"), Style::default().fg(palette().muted)));
            }
        }
    }
}

/// The Orchestrator page (the shared wireframe): the event delivery radio
/// options, each with its description, then Restart orchestrator with the
/// note that a change applies on restart. The save's and the restart's lines
/// show under the title.
fn orchestrator_rows(
    form: &OrchestratorForm,
    has_project: bool,
    width: usize,
    actions: &[PageAction],
    focus: Option<usize>,
) -> Vec<Row> {
    let at = |does: &Does| actions.iter().position(|a| a.does == *does);
    let muted = Style::default().fg(palette().muted);
    let mut rows = vec![Row::text(Line::from(Span::styled(
        SettingsPage::Orchestrator.label(),
        Style::default().fg(palette().white).add_modifier(Modifier::BOLD),
    )))];
    wrapped(&mut rows, "How events reach this project's orchestrator, saved to the project's settings as you pick.", width, muted);
    if let Some(message) = form.status_message() {
        let color = match form.status() {
            orch::SaveStatus::Failed(_) => palette().red,
            orch::SaveStatus::Saved => palette().green,
            _ => palette().yellow,
        };
        wrapped(&mut rows, &message, width, Style::default().fg(color));
    }
    if let Some(message) = form.restart_status().message() {
        let color = match form.restart_status() {
            orch::RestartStatus::Failed(_) => palette().red,
            orch::RestartStatus::Restarted => palette().green,
            _ => palette().yellow,
        };
        wrapped(&mut rows, &message, width, Style::default().fg(color));
    }
    rows.push(Row::blank());
    if !has_project {
        wrapped(&mut rows, "Open a project to choose how its orchestrator hears about events.", width, muted);
        return rows;
    }
    if let Some(e) = form.unreadable() {
        wrapped(&mut rows, &format!("The project's settings don't read: {e}"), width, Style::default().fg(palette().red));
        wrapped(&mut rows, "Press r, or choose Try again.", width, muted);
        if let Some(i) = at(&Does::Reload) {
            rows.push(Row::blank());
            action_buttons(&mut rows, actions, i..i + 1, focus, width);
        }
    } else if !form.has_config() {
        rows.push(Row::text(Line::from(Span::styled(
            "Loading…",
            Style::default().fg(palette().muted).add_modifier(Modifier::ITALIC),
        ))));
    } else {
        heading(&mut rows, orch::EVENT_DELIVERY_LABEL);
        for mode in orch::MODES {
            let Some(i) = at(&Does::Awareness(mode)) else {
                continue;
            };
            let on = form.mode() == mode;
            let focused = focus == Some(i);
            let mark = if on { "(•) " } else { "( ) " };
            let mut style = Style::default().fg(if on { palette().white } else { palette().gray });
            if focused {
                style = style.add_modifier(Modifier::BOLD | Modifier::UNDERLINED);
            }
            rows.push(Row {
                action: Some(i),
                ..Row::text(Line::from(vec![
                    Span::styled(mark, Style::default().fg(if on { palette().cyan } else { palette().gray })),
                    Span::styled(orch::mode_label(mode), style),
                ]))
            });
            for line in shelbi_app::overlay::error_log::wrap(&form.description(mode), width.saturating_sub(4).max(1)) {
                rows.push(Row {
                    action: Some(i),
                    ..Row::text(Line::from(vec![Span::raw("    "), Span::styled(line, muted)]))
                });
            }
        }
    }
    if let Some(i) = at(&Does::RestartOrchestrator) {
        rows.push(Row::blank());
        action_buttons(&mut rows, actions, i..i + 1, focus, width);
    }
    rows
}

/// A switch as drawn at its row's right; a `dim` one can't be changed.
fn switch(on: bool, dim: bool) -> Span<'static> {
    let color = match (dim, on) {
        (true, _) => palette().muted,
        (false, true) => palette().cyan,
        (false, false) => palette().gray,
    };
    Span::styled(if on { "[■■ on ]" } else { "[ off  ]" }, Style::default().fg(color))
}

/// General's Tailscale group: the switch, and while it's on and running
/// Tailscale SSH's switch, the tag and the machines. Without Tailscale, or with it stopped, one line and its switch.
fn tailscale_rows(
    rows: &mut Vec<Row>,
    form: &GeneralForm,
    group: Group,
    ssh: &SshTable,
    at: &dyn Fn(&Does) -> Option<usize>,
    focus: Option<usize>,
    width: usize,
) {
    let toggle = at(&Does::Tailscale);
    let muted = Style::default().fg(palette().muted);
    let dim = group == Group::NotFound;
    if group.line().is_none() {
        heading(rows, tailscale::TITLE);
    }
    let label = group.line().unwrap_or(tailscale::STATUS_LABEL);
    switch_rows(rows, label, !dim && form.tailscale().enabled(), dim, toggle, focus, width);
    if group.line().is_some() {
        return;
    }
    wrapped(rows, tailscale::STATUS_HELP, width, muted);
    if let Some(i) = at(&Does::TailscaleSsh) {
        rows.push(Row::blank());
        switch_rows(rows, tailscale_ssh::SSH_LABEL, form.tailscale().ssh(), false, Some(i), focus, width);
        wrapped(rows, tailscale_ssh::SSH_HELP, width, muted);
    }
    if let Some(i) = at(&Does::TailscaleTag) {
        rows.push(Row::blank());
        let draft = form.draft().filter(|_| form.typing() == Some(Typing::TailscaleTag));
        let text = draft.map_or_else(|| form.tailscale().tag().to_string(), |d| d.text());
        let field = Textbox::new(&text)
            .caret(draft.map(|d| d.caret()))
            .placeholder(shelbi_state::DEFAULT_TAILSCALE_TAG)
            .focused(focus == Some(i))
            .disabled(!form.editable())
            .invalid(form.draft_error().is_some());
        field_rows(rows, tailscale::TAG_LABEL, field, focus == Some(i), !form.editable(), Some(i), width);
        match form.draft_error() {
            Some(e) if draft.is_some() => wrapped(rows, e, width, Style::default().fg(palette().red)),
            _ => wrapped(rows, tailscale::TAG_HELP, width, muted),
        }
        if !ssh.machines().is_empty() {
            rows.push(Row::blank());
            let actions = |m: &tailscale_ssh::Machine| {
                let link = m.approval.clone().and_then(|link| at(&Does::SshLink(link)));
                (at(&Does::SshMachine(m.id.clone())), link)
            };
            ssh_layer::table_rows(rows, ssh, actions, focus, width);
        }
    }
    rows.push(Row::blank());
    wrapped(rows, tailscale::SCOPE_NOTE, width, muted);
}

/// A switch beside its label, under it when there's no room.
fn switch_rows(
    rows: &mut Vec<Row>,
    label: &str,
    on: bool,
    dim: bool,
    action: Option<usize>,
    focus: Option<usize>,
    width: usize,
) {
    let mut style = Style::default().fg(if dim { palette().muted } else { palette().white });
    if action.is_some() && focus == action {
        style = style.add_modifier(Modifier::BOLD | Modifier::UNDERLINED);
    }
    let switch = switch(on, dim);
    let mut push = |spans: Vec<Span<'static>>| rows.push(Row { action, ..Row::text(Line::from(spans)) });
    if panel::display_width(label) + 2 + switch.width() <= width {
        push(vec![Span::styled(label.to_string(), style), Span::raw("  "), switch]);
    } else {
        for line in shelbi_app::overlay::error_log::wrap(label, width.max(1)) {
            push(vec![Span::styled(line, style)]);
        }
        push(vec![switch]);
    }
}

/// The Navigation page (the shared wireframe): a toggle per view, in the
/// nav's order. The save's line shows under the title.
fn navigation_rows(
    form: &NavigationForm,
    has_project: bool,
    width: usize,
    actions: &[PageAction],
    focus: Option<usize>,
) -> Vec<Row> {
    let at = |does: &Does| actions.iter().position(|a| a.does == *does);
    let muted = Style::default().fg(palette().muted);
    let mut rows = vec![Row::text(Line::from(Span::styled(
        SettingsPage::Navigation.label(),
        Style::default().fg(palette().white).add_modifier(Modifier::BOLD),
    )))];
    wrapped(&mut rows, navpage::HELP, width, muted);
    if let Some(message) = form.status_message() {
        let color = match form.status() {
            navpage::SaveStatus::Failed(_) => palette().red,
            navpage::SaveStatus::Saved => palette().green,
            _ => palette().yellow,
        };
        wrapped(&mut rows, &message, width, Style::default().fg(color));
    }
    rows.push(Row::blank());
    if !has_project {
        wrapped(&mut rows, "Open a project to choose its sidebar's views.", width, muted);
        return rows;
    }
    if let Some(e) = form.unreadable() {
        wrapped(&mut rows, &format!("The project's settings don't read: {e}"), width, Style::default().fg(palette().red));
        wrapped(&mut rows, "Press r, or choose Try again.", width, muted);
        if let Some(i) = at(&Does::Reload) {
            rows.push(Row::blank());
            action_buttons(&mut rows, actions, i..i + 1, focus, width);
        }
    } else if !form.has_config() {
        rows.push(Row::text(Line::from(Span::styled(
            "Loading…",
            Style::default().fg(palette().muted).add_modifier(Modifier::ITALIC),
        ))));
    } else {
        // The label padded to one column, then the toggle.
        let views = form.rows();
        let pad = views.iter().map(|v| navpage::view_label(*v).chars().count()).max().unwrap_or(0) + 2;
        for view in views {
            let Some(i) = at(&Does::NavToggle(view)) else {
                continue;
            };
            let on = form.is_on(view);
            let mut style = Style::default().fg(if on { palette().white } else { palette().gray });
            if focus == Some(i) {
                style = style.add_modifier(Modifier::BOLD | Modifier::UNDERLINED);
            }
            let label = navpage::view_label(view);
            let gap = " ".repeat(pad.saturating_sub(label.chars().count()));
            rows.push(Row {
                action: Some(i),
                ..Row::text(Line::from(vec![Span::styled(label, style), Span::raw(gap), switch(on, false)]))
            });
        }
    }
    rows
}

/// The Terminal page: what the host terminal owns, its sixteen colors as
/// sessions draw them, and a short session drawn the way sessions are.
fn terminal_rows(width: usize) -> Vec<Row> {
    let muted = Style::default().fg(palette().muted);
    let mut rows = vec![Row::text(Line::from(Span::styled(
        "Terminal",
        Style::default().fg(palette().white).add_modifier(Modifier::BOLD),
    )))];
    wrapped(
        &mut rows,
        "Your terminal app draws Shelbi, so it owns how sessions look: the font and its size, the ANSI colors, window opacity and blur, and keyboard options such as Option as Meta. Change them in your terminal's settings.",
        width,
        Style::default().fg(palette().foreground),
    );
    // Roadster leaves the ANSI colors to the terminal; a palette theme
    // paints sessions in its own (the swatches below show them).
    let note = if crate::theme::installed().frame().is_some() {
        "Your theme (General) paints Shelbi and its sessions in its own colors, so the ANSI colors below are the theme's. Roadster leaves them to your terminal, which Shelbi never changes."
    } else {
        "Shelbi never changes your terminal's colors. Roadster, its theme (General), colors only Shelbi's own lists and panels; any other theme paints sessions in its own colors."
    };
    wrapped(&mut rows, note, width, muted);
    rows.push(Row::blank());
    // The desktop's ANSI colors section, read-only here: these are the
    // terminal's own.
    heading(&mut rows, "ANSI colors");
    wrapped(&mut rows, "Regular and bold colors used by terminal applications. These are your terminal's own.", width, muted);
    rows.push(Row::blank());
    swatch_rows(&mut rows, width);
    rows.push(Row::blank());
    heading(&mut rows, "Preview");
    wrapped(&mut rows, "A session as Shelbi draws it here, in those colors.", width, muted);
    rows.extend(preview_lines(width).into_iter().map(Row::text));
    rows.push(Row::blank());
    heading(&mut rows, "The desktop app");
    wrapped(
        &mut rows,
        "The desktop app has its own terminal font, colors and window effects (under desktop: in config.yaml). They don't apply here.",
        width,
        muted,
    );
    rows
}

/// The sixteen ANSI colors as the desktop's table lays them out: a row per
/// color, its name, then its regular and bold swatches, painted as a
/// session's cells are ([`ansi_swatches`](super::terminal_view::ansi_swatches)):
/// the host terminal's own palette, what a session's colors look like here.
fn swatch_rows(rows: &mut Vec<Row>, width: usize) {
    let colors = super::terminal_view::ansi_swatches();
    const NAMES: [&str; 8] = ["Black", "Red", "Green", "Yellow", "Blue", "Magenta", "Cyan", "White"];
    const NAME_W: usize = 10;
    if width < 3 {
        // No room for a pair: each swatch on its own row.
        for color in colors.iter() {
            rows.push(Row::text(Line::from(Span::styled(" ", Style::default().bg(*color)))));
        }
        return;
    }
    // A narrow page narrows the names, then the swatches.
    let name_w = NAME_W.min(width - 3);
    let room = width - name_w;
    let swatch = ((room - 1) / 2).clamp(1, 6);
    let gap = (room - 2 * swatch).clamp(1, 4);
    let head = Style::default().fg(palette().muted).add_modifier(Modifier::BOLD);
    let column = |text: &str, w: usize| format!("{:<w$}", panel::truncate_right(text, w));
    let header = format!("{}{}{}", column("Color", name_w), column("Regular", swatch + gap), "Bold");
    rows.push(Row::text(Line::from(Span::styled(panel::truncate_right(&header, width), head))));
    for (i, name) in NAMES.iter().enumerate() {
        rows.push(Row::text(Line::from(vec![
            Span::styled(column(name, name_w), Style::default().fg(palette().gray)),
            Span::styled(" ".repeat(swatch), Style::default().bg(colors[i])),
            Span::raw(" ".repeat(gap)),
            Span::styled(" ".repeat(swatch), Style::default().bg(colors[i + 8])),
        ])));
    }
}

/// The shared short preview session, run through a session's emulator and
/// drawn with the sessions' own cell mapping, one line per row.
fn preview_lines(width: usize) -> Vec<Line<'static>> {
    let cols = width.clamp(1, 80) as u16;
    let rows = terminal_preview::SHORT_ROWS;
    let pane = super::terminal_view::TerminalPane::canned(
        shelbi_term::Size::new(cols, rows),
        &terminal_preview::short(cols),
    );
    let area = Rect::new(0, 0, cols, rows);
    let mut buf = Buffer::empty(area);
    pane.render(&mut buf, area, true);
    (0..rows).map(|y| buffer_line(&buf, y)).collect()
}

/// Row `y` of `buf` as a line, runs of one style merged.
fn buffer_line(buf: &Buffer, y: u16) -> Line<'static> {
    let mut spans: Vec<Span<'static>> = Vec::new();
    let mut run = String::new();
    let mut style = Style::default();
    for x in 0..buf.area.width {
        let cell = &buf[(x, y)];
        let cell_style = cell.style();
        if cell_style != style && !run.is_empty() {
            spans.push(Span::styled(std::mem::take(&mut run), style));
        }
        style = cell_style;
        run.push_str(cell.symbol());
    }
    let run = run.trim_end().to_string();
    if !run.is_empty() || spans.is_empty() {
        spans.push(Span::styled(run, style));
    }
    Line::from(spans)
}

fn project_rows(rows: &mut Vec<Row>, p: &ProjectSummary, label_w: usize, width: usize) {
    heading(rows, &p.label);
    let lives = if p.in_repo {
        "In the repository, shared through Git"
    } else {
        "On this computer, outside the repository"
    };
    field(rows, "Settings live", lives, label_w, width, None);
    field(rows, "Folder", &summary::display_path(&p.settings_dir), label_w, width, None);
    let (workflows, color) = match &p.workflows {
        Ok((w, s)) => (format!("{} · {}", summary::count(*w, "workflow"), summary::count(*s, "status")), None),
        Err(e) => (format!("Don't read: {e}"), Some(palette().red)),
    };
    // "statuss" never shows: statuses pluralize by hand.
    let workflows = workflows.replace("statuss", "statuses");
    field(rows, "Workflows", &workflows, label_w, width, color);
    let (agents, color) = match &p.agents {
        Ok(n) => (summary::count(*n, "agent"), None),
        Err(e) => (format!("Don't list: {e}"), Some(palette().red)),
    };
    field(rows, "Agents", &agents, label_w, width, color);
    field(rows, "Machines", &summary::count(p.machines, "machine"), label_w, width, None);
}

pub(crate) fn heading(rows: &mut Vec<Row>, text: &str) {
    // The desktop's section title: loud and bold.
    rows.push(Row::text(Line::from(Span::styled(
        text.to_string(),
        Style::default().fg(palette().white).add_modifier(Modifier::BOLD),
    ))));
}

pub(crate) fn wrapped(rows: &mut Vec<Row>, text: &str, width: usize, style: Style) {
    for line in shelbi_app::overlay::error_log::wrap(text, width.max(1)) {
        rows.push(Row::text(Line::from(Span::styled(line, style))));
    }
}

/// A `label  value` row. At a narrow width (no room for both side by side)
/// the value drops to its own line under the label.
fn field(rows: &mut Vec<Row>, label: &str, value: &str, label_w: usize, width: usize, color: Option<ratatui::style::Color>) {
    let value_style = Style::default().fg(color.unwrap_or(palette().foreground));
    let label_style = Style::default().fg(palette().gray);
    let side_by_side = width >= 36 && label_w + 8 <= width;
    if side_by_side {
        let value_w = width - label_w;
        let mut first = true;
        for line in shelbi_app::overlay::error_log::wrap(value, value_w.max(1)) {
            let left = if first {
                format!("{:<label_w$}", panel::truncate_right(label, label_w.saturating_sub(1)))
            } else {
                " ".repeat(label_w)
            };
            first = false;
            rows.push(Row::text(Line::from(vec![
                Span::styled(left, label_style),
                Span::styled(line, value_style),
            ])));
        }
    } else {
        rows.push(Row::text(Line::from(Span::styled(panel::truncate_right(label, width), label_style))));
        for line in shelbi_app::overlay::error_log::wrap(value, width.saturating_sub(2).max(1)) {
            rows.push(Row::text(Line::from(Span::styled(format!("  {line}"), value_style))));
        }
    }
}

/// What an Open in editor row opens.
fn edit_note(target: &EditTarget) -> String {
    match target {
        EditTarget::Project => "project.yaml".into(),
        EditTarget::Agent(_) => "instructions.md".into(),
        EditTarget::ZenMode => "zenmode.md".into(),
        EditTarget::Workflows => "workflows/".into(),
        EditTarget::ChangelogTemplate => "changelog-template.md".into(),
    }
}

/// The label column's width on a page `width` wide.
fn label_width(width: usize) -> usize {
    17.min(width / 2)
}

/// A text field's rows on a page: its label, then `field`'s box (as wide as
/// the page, up to [`textbox::MAX_W`]), every row item `action`'s so a click
/// anywhere on it lands there. The box's text row holds the page's focus
/// while it's typed in.
pub(crate) fn field_rows(rows: &mut Vec<Row>, label: &str, field: Textbox<'_>, focused: bool, disabled: bool, action: Option<usize>, width: usize) {
    rows.push(Row { action, ..Row::text(textbox::label(label, focused, disabled, width)) });
    box_rows(rows, field, action, width);
}

/// [`field_rows`] without the label: a box under one label it shares (a
/// list of commands).
pub(crate) fn box_rows(rows: &mut Vec<Row>, field: Textbox<'_>, action: Option<usize>, width: usize) {
    for (n, line) in field.lines(width.min(textbox::MAX_W)).into_iter().enumerate() {
        rows.push(Row { action, focus: field.typing() && n == 1, ..Row::text(line) });
    }
}

/// One field of [`fields_row`].
pub(crate) struct RowField<'a> {
    pub label: &'a str,
    pub textbox: Textbox<'a>,
    pub focused: bool,
    pub disabled: bool,
    pub action: Option<usize>,
    /// Its width; 0 takes what the others leave.
    pub width: usize,
}

/// The narrowest a flexible field of [`fields_row`] gets before the row
/// stacks.
const ROW_FLEX_MIN: usize = 24;

/// Fields side by side, as the desktop's identity rows set them (Name,
/// Description, Initial status): each its label over its box, two columns
/// apart, each a click target in its own columns. Too narrow for them all,
/// they stack as [`field_rows`] do, a blank row between.
pub(crate) fn fields_row(rows: &mut Vec<Row>, fields: &[RowField<'_>], width: usize) {
    const GAP: usize = 2;
    let fixed: usize = fields.iter().map(|f| f.width).sum::<usize>() + GAP * fields.len().saturating_sub(1);
    let flex = fields.iter().filter(|f| f.width == 0).count();
    let total = width.min(textbox::MAX_W * 2);
    if total < fixed + flex * ROW_FLEX_MIN {
        for (i, f) in fields.iter().enumerate() {
            if i > 0 {
                rows.push(Row::blank());
            }
            field_rows(rows, f.label, f.textbox, f.focused, f.disabled, f.action, width);
        }
        return;
    }
    let share = (total - fixed) / flex.max(1);
    let widths: Vec<usize> = fields.iter().map(|f| if f.width == 0 { share } else { f.width }).collect();
    let mut lines: Vec<Vec<Span<'static>>> = vec![Vec::new(); 1 + textbox::BOX_H];
    let mut targets = Vec::new();
    let mut x = 0;
    for (i, (f, w)) in fields.iter().zip(&widths).enumerate() {
        if i > 0 {
            for l in lines.iter_mut() {
                l.push(Span::raw(" ".repeat(GAP)));
            }
            x += GAP;
        }
        let label = textbox::label(f.label, f.focused, f.disabled, *w);
        let pad = w.saturating_sub(label.width());
        lines[0].extend(label.spans);
        lines[0].push(Span::raw(" ".repeat(pad)));
        for (l, b) in lines.iter_mut().skip(1).zip(f.textbox.lines(*w)) {
            l.extend(b.spans);
        }
        if let Some(a) = f.action {
            targets.push((x as u16, *w as u16, Hit::Action(a)));
        }
        x += w;
    }
    let action = fields.iter().find(|f| f.focused).or(fields.first()).and_then(|f| f.action);
    let typing = fields.iter().any(|f| f.textbox.typing());
    for (n, spans) in lines.into_iter().enumerate() {
        rows.push(Row { action, targets: targets.clone(), focus: typing && n == 2, ..Row::text(Line::from(spans)) });
    }
}

/// The scroll that keeps item `action`'s rows in `height` rows from
/// `scroll`: all of them (a field's label and box), with the lines said
/// under them when they fit, and at least one line below, since the last
/// line shows "↓ more" while rows are clipped below.
pub(crate) fn follow(rows: &[Row], action: usize, scroll: u16, height: u16) -> u16 {
    let Some(at) = rows.iter().position(|r| r.action == Some(action)) else {
        return scroll;
    };
    let own = rows.iter().skip(at).take_while(|r| r.action == Some(action)).count().max(1);
    let notes = rows.iter().skip(at + own).take_while(|r| r.action.is_none() && !r.focus).count();
    let end = (own - 1 + notes.clamp(1, 3)) as u16;
    let at = at as u16;
    if at < scroll {
        at
    } else if at + end >= scroll + height {
        (at + end + 1).saturating_sub(height).min(at)
    } else {
        scroll
    }
}

/// A picker's rows on a page: its label over a box holding the choice, a
/// `▾` at its right (a `dim` one can't be changed now).
pub(crate) fn picker_rows(rows: &mut Vec<Row>, label: &str, value: &str, focused: bool, dim: bool, action: Option<usize>, width: usize) {
    let field = Textbox::new(value).focused(focused).disabled(dim).trail("▾");
    field_rows(rows, label, field, focused, dim, action, width);
}

/// The Default shell's rows (Windows only): its picker showing the current
/// shell, what it is for, and why the saved shell isn't what runs when it
/// isn't installed any more.
fn default_shell_rows(rows: &mut Vec<Row>, form: &GeneralForm, selected: bool, i: usize, width: usize) {
    let picker = form.shell_picker();
    let label = shelbi_state::shells::SETTING_LABEL;
    picker_rows(rows, label, &picker.current_label(), selected, !form.editable(), Some(i), width);
    let hint = format!("{} ⏎ or ←→ picks another installed shell.", shelbi_state::shells::SETTING_HINT);
    wrapped(rows, &hint, width, Style::default().fg(palette().muted));
    if let Some(notice) = picker.notice() {
        wrapped(rows, &notice, width, Style::default().fg(palette().yellow));
    }
}

/// A tool setting's rows: its picker (the current choice), the command
/// field under it while "Other command…" is typed, what it is for, and
/// what Shelbi runs for it. Every row of the picker and the field is action
/// `i`'s, so a click anywhere on them lands there.
fn tool_rows(rows: &mut Vec<Row>, form: &GeneralForm, setting: ToolSetting, selected: bool, i: usize, label_w: usize, width: usize) {
    let picker = form.picker(setting);
    let typing = form.draft_setting() == Some(setting);
    let current = match picker.entries().get(picker.selected()) {
        Some(general::PickerEntry::Tool(t)) => tool_picker::tool_label(t),
        _ => picker.current_label(),
    };
    picker_rows(rows, setting.label(), &current, selected && !typing, !form.editable(), Some(i), width);
    let muted = Style::default().fg(palette().muted);
    if let (true, Some(draft)) = (typing, form.draft()) {
        let text = draft.text();
        let field = Textbox::new(&text).caret(Some(draft.caret())).placeholder("code --wait").focused(true);
        box_rows(rows, field, Some(i), width);
        wrapped(rows, "⏎ saves · Esc puts it back · blank clears it", width, Style::default().fg(palette().yellow));
    } else {
        let what = match setting {
            ToolSetting::Editor => "Used by Edit in … for workspaces and reviews.",
            ToolSetting::DiffTool => "Used by View Diff for workspaces and reviews.",
        };
        wrapped(rows, what, width, muted);
    }
    let runs = match setting {
        ToolSetting::Editor => {
            let (runs, source) = form.effective_editor();
            format!("{runs} ({})", general::source_label(source))
        }
        ToolSetting::DiffTool => form.effective_diff_tool(),
    };
    field(rows, "Shelbi runs", &runs, label_w, width, None);
}

/// A page's sidebar row: glyph, label, and its number key at the right.
fn page_line(page: SettingsPage, selected: bool, focused: bool, active: bool, width: usize) -> Line<'static> {
    let left = format!(" {} {}", page_glyph(page), page.label());
    let hint = page.shortcut().map(|n| format!("{n} ")).unwrap_or_default();
    let gap = width.saturating_sub(panel::display_width(&left) + hint.len());
    if selected {
        Line::from(vec![
            Span::styled(left, selected_style(focused)),
            Span::styled(" ".repeat(gap), selected_style(focused)),
            Span::styled(hint, Style::default().fg(palette().muted).bg(palette().selection)),
        ])
    } else {
        let style = if active {
            Style::default().fg(palette().cyan).add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(palette().gray)
        };
        Line::from(vec![
            Span::styled(left, style),
            Span::raw(" ".repeat(gap)),
            Span::styled(hint, Style::default().fg(palette().muted)),
        ])
    }
}

/// The selection fill: white and bold while its list has focus, gray when
/// focus is elsewhere (the sidebar's convention).
pub(crate) fn selected_style(focused: bool) -> Style {
    let style = Style::default().bg(palette().selection);
    if focused {
        style.fg(palette().white).add_modifier(Modifier::BOLD)
    } else {
        style.fg(palette().gray)
    }
}

/// A table row's identity on a page, for the pointer's hover: the table
/// (a page numbers its tables) and the row in it. A table's header and
/// rule are row `usize::MAX`, which never has a hover look.
pub(crate) type HoverKey = (u8, usize);

/// The table row whose drawn line is under `pointer`.
pub(crate) fn hovered(drawn: &[(Rect, HoverKey)], pointer: Option<(u16, u16)>) -> Option<HoverKey> {
    let (x, y) = pointer?;
    drawn.iter().find(|(r, _)| panel::in_rect(*r, x, y)).map(|(_, k)| *k).filter(|k| k.1 != usize::MAX)
}

/// A content row's rect widened by [`table::BLEED`] each side, within
/// `area`: where a table line draws.
pub(crate) fn bleed_rect(rect: Rect, area: Rect) -> Rect {
    let bleed = table::BLEED as u16;
    let x = rect.x.saturating_sub(bleed).max(area.x);
    let right = (rect.right() + bleed).min(area.right());
    Rect { x, width: right.saturating_sub(x), ..rect }
}

/// Clear `rect` for a layer over the page, and [`table::BLEED`] columns
/// each side of it within `within`, so a lit table row's half-block caps
/// behind it don't peek out at its edges.
pub(crate) fn clear_layer(f: &mut Frame, rect: Rect, within: Rect) {
    let wide = bleed_rect(rect, within);
    f.render_widget(Clear, Rect { y: rect.y, height: rect.height, ..wide });
}

/// An overlay over a settings page (a dialog, a prompt, a menu), drawn as
/// the command palette is: cleared (with [`clear_layer`]'s gutter), the
/// [`Theme::search`] panel fill in the dialogs' shared muted border
/// ([`crate::overlay::dialog_frame`]). A menu's `title` sits in its top
/// border; a dialog says its own heading ([`modal_form::dialog_heading`]).
/// Returns the content: inset one column inside the border each side.
///
/// [`Theme::search`]: shelbi_app::theme::Theme::search
pub(crate) fn overlay_panel(f: &mut Frame, rect: Rect, within: Rect, title: Option<&str>) -> Rect {
    clear_layer(f, rect, within);
    crate::overlay::dialog_frame(f.buffer_mut(), rect, Some(palette().search), title)
}

/// A dialog centered over `area`, up to `width` wide, as the desktop's: its
/// heading, `body` (each paragraph wrapped in its style), a blank row, its
/// buttons at the right (in the order drawn, each with the index its owner
/// knows it by), and a muted key `hint` under them. Returns each shown
/// button's click target and index.
pub(crate) fn render_dialog(
    f: &mut Frame,
    area: Rect,
    width: u16,
    title: &str,
    body: &[(String, Style)],
    buttons: &[(Button<'_>, usize)],
    hint: &str,
) -> Vec<(Rect, usize)> {
    let width = width.min(area.width);
    if width < 16 || area.height < 6 {
        return Vec::new();
    }
    let text_w = width.saturating_sub(4) as usize;
    let mut lines = modal_form::dialog_heading(title, None, text_w);
    for (text, style) in body {
        lines.extend(
            shelbi_app::overlay::error_log::wrap(text, text_w.max(1))
                .into_iter()
                .map(|l| Line::from(Span::styled(l, *style))),
        );
    }
    lines.push(Line::raw(""));
    let shown: Vec<Button> = buttons.iter().map(|(b, _)| *b).collect();
    let mut at = Vec::new();
    for (band, band_at) in button::bands(&shown, text_w, Align::Right) {
        let y = lines.len() as u16;
        lines.extend(band);
        at.extend(band_at.into_iter().map(|(x, w, i)| (x, y, w, i)));
    }
    if !hint.is_empty() {
        lines.push(Line::from(Span::styled(panel::truncate_right(hint, text_w), Style::default().fg(palette().muted))));
    }
    let height = (lines.len() as u16 + 2).min(area.height);
    let rect = Rect {
        x: area.x + (area.width - width) / 2,
        y: area.y + (area.height - height) / 2,
        width,
        height,
    };
    let content = overlay_panel(f, rect, area, None);
    f.render_widget(Paragraph::new(lines), content);
    at.into_iter()
        .filter_map(|(x, y, w, b)| {
            let r = Rect { x: content.x + x, y: content.y + y, width: w, height: 3 }.intersection(content);
            (!r.is_empty()).then_some((r, buttons[b].1))
        })
        .collect()
}

/// A menu's entry `width` wide on an overlay's panel: `label` at the left,
/// `note` (its key, `current`) muted at the right; the selected one a pill
/// on the selection fill between half-block caps (the table's lit row), an
/// inert one muted.
pub(crate) fn menu_line(label: &str, note: &str, width: usize, selected: bool, inert: bool) -> Line<'static> {
    let fill = palette().selection;
    let room = width.saturating_sub(2);
    let gap = room.saturating_sub(panel::display_width(label) + panel::display_width(note) + 2);
    let text = panel::truncate_right(&format!(" {label}{}{note} ", " ".repeat(gap)), room);
    let pad = room.saturating_sub(panel::display_width(&text));
    let text = format!("{text}{}", " ".repeat(pad));
    if selected {
        let style = if inert { Style::default().fg(palette().muted) } else { selected_style(true) };
        Line::from(vec![
            Span::styled("▐", Style::default().fg(fill)),
            Span::styled(text, style.bg(fill)),
            Span::styled("▌", Style::default().fg(fill)),
        ])
    } else {
        let fg = if inert { palette().muted } else { palette().foreground };
        Line::from(vec![Span::raw(" "), Span::styled(text, Style::default().fg(fg)), Span::raw(" ")])
    }
}

/// One line of a [`section_heading`]: the line, and the buttons on it
/// (`x`, `w`, the button's index in the heading's).
pub(crate) struct HeadingLine {
    pub line: Line<'static>,
    pub targets: Vec<(u16, u16, usize)>,
}

/// The narrowest a heading's text keeps beside its buttons; narrower, the
/// buttons go under it.
const HEADING_TEXT_MIN: usize = 24;

/// A section's heading as the desktop draws it: its title (loud and bold)
/// over its description (muted), the section's buttons at the right level
/// with them (under them when there's no room beside).
pub(crate) fn section_heading(title: &str, description: Option<&str>, buttons: &[Button<'_>], width: usize) -> Vec<HeadingLine> {
    let title_style = Style::default().fg(palette().white).add_modifier(Modifier::BOLD);
    let desc_style = Style::default().fg(palette().muted);
    let buttons_w = button::row_width(buttons);
    let beside = !buttons.is_empty() && width >= buttons_w + 2 + HEADING_TEXT_MIN;
    let text_w = if beside { width - buttons_w - 2 } else { width };
    let mut text = vec![Line::from(Span::styled(panel::truncate_right(title, text_w), title_style))];
    if let Some(d) = description {
        // A wrap can carry the space it broke at to the next line.
        text.extend(
            shelbi_app::overlay::error_log::wrap(d, text_w.max(1))
                .into_iter()
                .map(|l| Line::from(Span::styled(l.trim_start().to_string(), desc_style))),
        );
    }
    let mut out: Vec<HeadingLine> = Vec::new();
    if beside {
        while text.len() < button::BUTTON_H {
            text.push(Line::raw(""));
        }
        let (row, at) = button::row(buttons, buttons_w, Align::Left);
        let x0 = (width - buttons_w) as u16;
        let left: [Line<'static>; 3] = [text[0].clone(), text[1].clone(), text[2].clone()];
        for line in button::beside(left, row, width, buttons_w) {
            let targets = at.iter().enumerate().map(|(b, &(x, w))| (x0 + x, w, b)).collect();
            out.push(HeadingLine { line, targets });
        }
        out.extend(text.into_iter().skip(button::BUTTON_H).map(|line| HeadingLine { line, targets: Vec::new() }));
    } else {
        out.extend(text.into_iter().map(|line| HeadingLine { line, targets: Vec::new() }));
        if !buttons.is_empty() {
            out.push(HeadingLine { line: Line::raw(""), targets: Vec::new() });
            out.extend(button_lines(buttons, width, Align::Left));
        }
    }
    out
}

/// A row of buttons set to `align` in `width` as three [`HeadingLine`]s.
pub(crate) fn button_lines(buttons: &[Button<'_>], width: usize, align: Align) -> Vec<HeadingLine> {
    button::bands(buttons, width, align)
        .into_iter()
        .flat_map(|(lines, at)| lines.into_iter().map(move |line| HeadingLine { line, targets: at.clone() }))
        .collect()
}

/// A row of buttons among a page's or an editor's rows, set to `align`:
/// each runs its item (a click lands on its own columns), and the rows
/// belong to the focused button's item (else the first's), so scrolling
/// keeps them in view.
pub(crate) fn button_rows(rows: &mut Vec<Row>, buttons: &[(Button<'_>, Option<usize>)], width: usize, align: Align) {
    let shown: Vec<Button> = buttons.iter().map(|(b, _)| *b).collect();
    // Too narrow for one row, they wrap to another.
    for (lines, at) in button::bands(&shown, width, align) {
        let band: Vec<&(Button, Option<usize>)> = at.iter().map(|&(_, _, i)| &buttons[i]).collect();
        let action = band.iter().find(|(b, _)| b.is_focused()).or(band.first()).and_then(|(_, a)| *a);
        let targets: Vec<(u16, u16, Hit)> =
            at.iter().filter_map(|&(x, w, i)| buttons[i].1.map(|a| (x, w, Hit::Action(a)))).collect();
        for line in lines {
            rows.push(Row { action, targets: targets.clone(), ..Row::text(line) });
        }
    }
}

/// A rule across the page between two sections (the desktop's full-width
/// divider), with a blank row each side.
pub(crate) fn section_rule(width: usize) -> [Line<'static>; 3] {
    [
        Line::raw(""),
        Line::from(Span::styled("─".repeat(width), Style::default().fg(palette().table_rule))),
        Line::raw(""),
    ]
}

/// A one-row band of `text`, padded across `area`.
fn render_band(f: &mut Frame, area: Rect, text: &str, style: Style) {
    let w = area.width as usize;
    let text = panel::truncate_right(&format!(" {text}"), w);
    let pad = w.saturating_sub(panel::display_width(&text));
    f.render_widget(Paragraph::new(Span::styled(format!("{text}{}", " ".repeat(pad)), style)), area);
}

/// What `k` means to a list under the user's sidebar keymap.
fn nav_for(k: KeyEvent, keymaps: &Keymaps) -> Nav {
    let chord = crate::keymap::chord_from_event(k);
    let sidebar = chord.and_then(|c| keymaps.sidebar.dispatch(c));
    Nav {
        up: k.code == KeyCode::Up || sidebar == Some(SidebarAction::NavUp),
        down: k.code == KeyCode::Down || sidebar == Some(SidebarAction::NavDown),
        activate: sidebar == Some(SidebarAction::Activate) || matches!(chord.map(|c| c.code), Some(Key::Enter)),
    }
}

/// The up / down hint in the user's sidebar chords.
pub(crate) fn moves(keymaps: &Keymaps, style: DisplayStyle) -> String {
    let letter = |a: SidebarAction| {
        keymaps
            .sidebar
            .chords_for(a)
            .into_iter()
            .find(|c| matches!(c.code, Key::Char(_)))
            .map(|c| crate::keymap::format_chord_or_unbound(Some(c), style))
    };
    match (letter(SidebarAction::NavUp), letter(SidebarAction::NavDown)) {
        (Some(u), Some(d)) => format!("↑↓/{u}{d}"),
        _ => "↑↓".to_string(),
    }
}

/// The key hints for the focused region.
fn hints(region: Region, page: SettingsPage, typing: bool, moves: &str) -> String {
    if typing {
        return "type the command · ⏎ save · Esc put back".to_string();
    }
    match region {
        Region::Sidebar => format!("{moves} move · ⏎ open · Tab page · Esc back"),
        Region::Page if page == SettingsPage::Workspaces => {
            format!("{moves} choose · ⏎ open · n new · e edit · d remove · r reload · Tab sidebar · Esc back")
        }
        Region::Page if page == SettingsPage::General => {
            format!("{moves} choose · ←→ pick · ⏎ run · r reload · Tab sidebar · Esc back")
        }
        Region::Page if page == SettingsPage::Appearance => {
            format!("{moves} choose · ←→ pick · ⏎ open · r reload · Tab sidebar · Esc back")
        }
        Region::Page if page == SettingsPage::Orchestrator => {
            format!("{moves} choose · ←→ pick · ⏎ select · r reload · Tab sidebar · Esc back")
        }
        Region::Page if page == SettingsPage::Navigation => {
            format!("{moves} choose · ⏎ toggle · ←→ off/on · ⇧↑↓ move · r reload · Tab sidebar · Esc back")
        }
        // Nothing on the page acts: the arrows scroll it.
        Region::Page => format!("{moves} scroll · Tab sidebar · Esc back"),
    }
}

/// The installed tools the shell's tests detect in place of the disk.
#[cfg(test)]
pub(crate) fn fixture_detected() -> shelbi_state::tools::DetectedTools {
    use shelbi_state::tools::ToolOption;
    use shelbi_state::{ToolChoice, ToolKind};
    let cli = |name: &str, command: &str| ToolOption { name: name.into(), kind: ToolKind::Cli, choice: command.into(), app_path: None };
    let app = |name: &str, path: &str| ToolOption {
        name: name.into(),
        kind: ToolKind::App,
        choice: ToolChoice::app(path),
        app_path: Some(path.into()),
    };
    shelbi_state::tools::DetectedTools {
        editors: vec![
            cli("Neovim", "nvim"),
            cli("Helix", "hx"),
            app("Visual Studio Code", "/Applications/Visual Studio Code.app"),
            app("Zed", "/Applications/Zed.app"),
        ],
        diff_tools: vec![cli("Difftastic", "difft"), app("Kaleidoscope", "/Applications/Kaleidoscope.app")],
        git_difftool: Some("vimdiff".into()),
        ..Default::default()
    }
}

/// A General summary for `project` with no disk read: what the shell's tests
/// read instead of `~/.shelbi`.
#[cfg(test)]
pub(crate) fn fixture_summary(project: Option<&str>) -> GeneralSummary {
    use shelbi_app::settings::summary::GlobalSummary;
    use std::path::PathBuf;
    GeneralSummary {
        global: GlobalSummary {
            home: PathBuf::from("/h/.shelbi"),
            config: FileState::Present(PathBuf::from("/h/.shelbi/config.yaml")),
            preferences: Ok(general::Preferences::default()),
            env_editor: None,
            keys: FileState::Missing(PathBuf::from("/h/.shelbi/keys.yaml")),
            keymap_problems: 0,
        },
        project: project.map(|p| {
            Ok(ProjectSummary {
                project: p.into(),
                label: p.to_uppercase(),
                settings_dir: PathBuf::from(format!("/h/.shelbi/projects/{p}")),
                in_repo: false,
                workflows: Ok((2, 9)),
                agents: Ok(6),
                machines: 1,
                edit_targets: vec![
                    shelbi_app::command::EditItem {
                        target: EditTarget::Project,
                        title: "Edit Project Settings".into(),
                    },
                    shelbi_app::command::EditItem {
                        target: EditTarget::ZenMode,
                        title: "Edit Zen Mode".into(),
                    },
                ],
            })
        }),
    }
}

/// The `config.yaml` a test shell reads and writes in place of
/// `~/.shelbi`: what it holds (`Err` for a file that doesn't read), a
/// failure to inject into the next writes, and how many writes landed.
#[cfg(test)]
pub(crate) struct FixtureConfig {
    pub config: Result<UserConfig, String>,
    pub fail_writes: Option<String>,
    pub writes: usize,
}

#[cfg(test)]
impl Default for FixtureConfig {
    fn default() -> Self {
        FixtureConfig {
            config: Ok(UserConfig::default()),
            fail_writes: None,
            writes: 0,
        }
    }
}

/// A test shell's reader and writer over one [`FixtureConfig`]: the reader
/// is [`fixture_summary`] with the store's preferences, the writer applies a
/// change to the store as `update_user_config` does to the file (refusing
/// one that doesn't read, keeping it as it was on an injected failure).
#[cfg(test)]
pub(crate) fn fixture_io(
    store: &Arc<std::sync::Mutex<FixtureConfig>>,
) -> (super::SettingsReader, ConfigWriter) {
    let read = store.clone();
    let reader: super::SettingsReader = Arc::new(move |project| {
        let mut summary = fixture_summary(project);
        summary.global.preferences = match &read.lock().unwrap().config {
            Ok(cfg) => Ok(general::Preferences::from_config(cfg)),
            Err(e) => Err(e.clone()),
        };
        summary
    });
    let write = store.clone();
    let writer: ConfigWriter = Arc::new(move |change| {
        let mut store = write.lock().unwrap();
        if let Some(e) = store.fail_writes.clone() {
            return Err(format!("Couldn't save config.yaml: {e}"));
        }
        let cfg = match &mut store.config {
            Ok(cfg) => cfg,
            Err(e) => return Err(format!("Couldn't save config.yaml: {e}")),
        };
        change.apply(cfg);
        let written = cfg.clone();
        store.writes += 1;
        Ok(written)
    });
    (reader, writer)
}

/// The Workspaces page's pool for `project` with no disk read: the shared
/// fixture's local and SSH machines and five workspaces.
#[cfg(test)]
pub(crate) fn fixture_pool(project: &str) -> Result<PoolIndex, String> {
    use shelbi_app::settings::workspaces::fixtures::{project as pool_project, POOL};
    let mut p = pool_project(POOL);
    p.name = project.to_string();
    let mut index = PoolIndex::build(&p, Some(std::path::Path::new("/Users/me")));
    index.file = Some(std::path::PathBuf::from(format!("/h/.shelbi/projects/{project}.yaml")));
    Ok(index)
}

/// A pool service that refuses everything: what a test that doesn't script
/// the service gets, so nothing reaches the hub or a real config.
#[cfg(test)]
pub(crate) fn unavailable_pool_service() -> workspace_form::PoolService {
    let no = || PoolError::Version("no pool service in this test".into());
    workspace_form::PoolService {
        add: std::sync::Arc::new(move |_, _| Err(no())),
        update: std::sync::Arc::new(move |_, _| Err(no())),
        remove: std::sync::Arc::new(move |_, _| Err(no())),
    }
}

/// A readiness service that reaches nothing (tests that don't script one):
/// every check answers unreachable and nothing is recorded.
#[cfg(test)]
pub(crate) fn unavailable_readiness_service() -> shelbi_app::settings::machine_check::ReadinessService {
    use shelbi_app::settings::machine_check::{CheckOutcome, Reach, ReadinessService, Report};
    ReadinessService {
        check: std::sync::Arc::new(|_, _| {
            CheckOutcome::Checked(Report::unreached(Reach::Unreachable, "Couldn’t connect", "no readiness service in this test"))
        }),
        record: std::sync::Arc::new(|_| {}),
    }
}

/// A machine service that refuses everything (tests that don't save).
#[cfg(test)]
pub(crate) fn unavailable_machine_service() -> shelbi_app::settings::machine_form::MachineService {
    let no = || PoolError::Version("no machine service in this test".into());
    shelbi_app::settings::machine_form::MachineService {
        add: std::sync::Arc::new(move |_, _| Err(no())),
        update: std::sync::Arc::new(move |_, _| Err(no())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::style::Color;
    use shelbi_app::settings::tailscale::Tailscale;
    use shelbi_app::settings::tailscale_ssh::test_support::{
        by_hand, every_row, machine as ssh_machine, refused, FakeSsh,
    };
    use shelbi_app::settings::tailscale_ssh::{Offers, Phase, Progress, Turn};
    // What the dialog tests that agree use: Unix only, like them.
    #[cfg(unix)]
    use shelbi_app::settings::tailscale_ssh::{self as ssh, Again, Failed};
    #[cfg(unix)]
    use shelbi_state::tailnet::ssh::{Use, WhyNot};
    use shelbi_state::ThemePreference;

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    /// A writer over a fresh fixture config.
    fn writer() -> ConfigWriter {
        fixture_io(&Arc::new(std::sync::Mutex::new(FixtureConfig::default()))).1
    }

    /// The built-in keymaps (read-only: no disk).
    fn keymaps() -> Keymaps {
        shelbi_state::keymap::validate_keymaps_yaml("", None).0
    }

    #[test]
    fn the_sidebar_stops_run_back_pages_then_switcher() {
        let s = SettingsShell::default();
        assert_eq!(
            s.stops(),
            [
                Stop::Back,
                Stop::Page(SettingsPage::General),
                Stop::Page(SettingsPage::Appearance),
                Stop::Page(SettingsPage::Keybindings),
                Stop::Page(SettingsPage::Terminal),
                Stop::Page(SettingsPage::Phones),
                Stop::Switcher,
                Stop::Page(SettingsPage::Properties),
                Stop::Page(SettingsPage::Navigation),
                Stop::Page(SettingsPage::Orchestrator),
                Stop::Page(SettingsPage::Agents),
                Stop::Page(SettingsPage::Issues),
                Stop::Page(SettingsPage::Docs),
                Stop::Page(SettingsPage::Changelog),
                Stop::Page(SettingsPage::Workflows),
                Stop::Page(SettingsPage::Workspaces)
            ]
        );
        assert_eq!(s.page(), SettingsPage::General);
    }

    #[test]
    fn arrows_and_jk_walk_the_stops_and_stop_at_the_ends() {
        let mut s = SettingsShell::default();
        s.open(None);
        let km = keymaps();
        s.handle_key(key(KeyCode::Char('j')), &km);
        assert_eq!(s.stop, Stop::Page(SettingsPage::Appearance));
        s.handle_key(key(KeyCode::Down), &km);
        assert_eq!(s.stop, Stop::Page(SettingsPage::Keybindings));
        s.handle_key(key(KeyCode::Down), &km);
        assert_eq!(s.stop, Stop::Page(SettingsPage::Terminal));
        s.handle_key(key(KeyCode::Down), &km);
        assert_eq!(s.stop, Stop::Page(SettingsPage::Phones));
        s.handle_key(key(KeyCode::Down), &km);
        assert_eq!(s.stop, Stop::Switcher);
        for page in [
            SettingsPage::Properties,
            SettingsPage::Navigation,
            SettingsPage::Orchestrator,
            SettingsPage::Agents,
            SettingsPage::Issues,
            SettingsPage::Docs,
            SettingsPage::Changelog,
            SettingsPage::Workflows,
            SettingsPage::Workspaces,
        ] {
            s.handle_key(key(KeyCode::Down), &km);
            assert_eq!(s.stop, Stop::Page(page));
        }
        s.handle_key(key(KeyCode::Down), &km);
        assert_eq!(s.stop, Stop::Page(SettingsPage::Workspaces), "stops at the bottom");
        s.handle_key(key(KeyCode::Char('k')), &km);
        s.handle_key(key(KeyCode::Char('k')), &km);
        s.handle_key(key(KeyCode::Char('k')), &km);
        s.handle_key(key(KeyCode::Char('k')), &km);
        s.handle_key(key(KeyCode::Char('k')), &km);
        s.handle_key(key(KeyCode::Char('k')), &km);
        s.handle_key(key(KeyCode::Char('k')), &km);
        s.handle_key(key(KeyCode::Char('k')), &km);
        s.handle_key(key(KeyCode::Char('k')), &km);
        s.handle_key(key(KeyCode::Char('k')), &km);
        s.handle_key(key(KeyCode::Up), &km);
        s.handle_key(key(KeyCode::Up), &km);
        s.handle_key(key(KeyCode::Up), &km);
        s.handle_key(key(KeyCode::Up), &km);
        s.handle_key(key(KeyCode::Up), &km);
        assert_eq!(s.stop, Stop::Back);
        s.handle_key(key(KeyCode::Up), &km);
        assert_eq!(s.stop, Stop::Back, "stops at the top");
        assert_eq!(s.handle_key(key(KeyCode::Enter), &km), SettingsAction::Leave);
    }

    #[test]
    fn enter_on_the_switcher_opens_it_and_tab_moves_focus() {
        let mut s = SettingsShell::default();
        s.open(None);
        let km = keymaps();
        for _ in 0..5 {
            s.handle_key(key(KeyCode::Down), &km);
        }
        assert_eq!(s.handle_key(key(KeyCode::Enter), &km), SettingsAction::OpenSwitcher);
        assert_eq!(s.handle_key(key(KeyCode::Tab), &km), SettingsAction::Stay);
        assert_eq!(s.region(), Region::Page);
        s.handle_key(KeyEvent::new(KeyCode::BackTab, KeyModifiers::SHIFT), &km);
        assert_eq!(s.region(), Region::Sidebar);
    }

    #[test]
    fn a_rebound_nav_key_walks_the_stops() {
        let (km, _) = shelbi_state::keymap::validate_keymaps_yaml(
            "defaults:\n  sidebar:\n    nav_down: w\n",
            None,
        );
        let mut s = SettingsShell::default();
        s.open(None);
        s.handle_key(key(KeyCode::Char('w')), &km);
        assert_eq!(
            s.stop,
            Stop::Page(SettingsPage::Appearance),
            "the user's nav_down moves the selection"
        );
    }

    #[test]
    fn page_actions_follow_the_loaded_summary() {
        let mut s = SettingsShell::default();
        let labels: Vec<String> = s.actions().into_iter().map(|a| a.label).collect();
        assert_eq!(labels, ["About Shelbi"], "only About (it reads nothing) while loading");
        let t = s.begin_load(Some("proj"), false).expect("a first load");
        assert!(s.begin_load(Some("proj"), false).is_none(), "already loading for proj");
        assert!(s.loaded(&t, Ok(fixture_summary(Some("proj")))));
        let labels: Vec<String> = s.actions().into_iter().map(|a| a.label).collect();
        assert_eq!(
            labels,
            ["Editor", "Diff tool", "Edit config.yaml", "Edit Project Settings", "Edit Zen Mode", "About Shelbi"]
        );
        let km = keymaps();
        s.set_region(Region::Page);
        for _ in 0..4 {
            s.handle_key(key(KeyCode::Char('j')), &km);
        }
        assert_eq!(
            s.handle_key(key(KeyCode::Enter), &km),
            SettingsAction::Run(Effect::OpenEditor {
                target: EditTarget::ZenMode
            })
        );
        assert_eq!(s.handle_key(key(KeyCode::Char('r')), &km), SettingsAction::Reload);
        // The last row opens About Shelbi.
        assert_eq!(s.run_action(s.actions().len() - 1), SettingsAction::Run(Effect::OpenAbout));
        let text = screen(&mut s, 100, 60);
        let about = text.lines().find(|l| l.contains("About Shelbi")).unwrap_or_default();
        assert!(about.contains("  Version "), "the button with its note:\n{text}");
        // No project: switch or add one.
        let t = s.begin_load(None, true).unwrap();
        s.loaded(&t, Ok(fixture_summary(None)));
        let labels: Vec<String> = s.actions().into_iter().map(|a| a.label).collect();
        assert_eq!(
            labels,
            ["Editor", "Diff tool", "Edit config.yaml", "Switch project…", "Add project…", "About Shelbi"]
        );
        // A failed read offers Try again.
        let t = s.begin_load(Some("proj"), true).unwrap();
        s.loaded(&t, Err("gone".into()));
        assert_eq!(s.actions()[0].does, Does::Reload);
    }

    #[test]
    fn a_dirty_page_asks_before_leaving_and_esc_cancels_first() {
        let mut s = SettingsShell::default();
        s.open(None);
        s.test_edits = Some(Ok(()));
        let km = keymaps();
        assert_eq!(s.handle_key(key(KeyCode::Esc), &km), SettingsAction::Stay);
        assert!(s.prompting());
        assert_eq!(s.handle_key(key(KeyCode::Char('j')), &km), SettingsAction::Stay, "the prompt holds the keys");
        assert_eq!(s.handle_key(key(KeyCode::Esc), &km), SettingsAction::Stay, "Esc closes the prompt first");
        assert!(!s.prompting());
        s.handle_key(key(KeyCode::Esc), &km);
        assert_eq!(s.handle_key(key(KeyCode::Char('d')), &km), SettingsAction::Leave, "discard goes");
        assert!(s.test_edits.is_none());
    }

    #[test]
    fn save_leaves_once_it_lands_and_a_failed_save_stays_with_its_error() {
        let mut s = SettingsShell::default();
        s.open(None);
        s.test_edits = Some(Err("disk full".into()));
        let km = keymaps();
        s.request(Leave::Project("beta".into()));
        assert_eq!(s.handle_key(key(KeyCode::Enter), &km), SettingsAction::Save, "Save is the default button");
        let Some(SaveStart::Work(ticket, work)) = s.begin_save(Some("proj"), &writer()) else { panic!("a dirty page saves") };
        assert_eq!(s.saved(&ticket, work()), SettingsAction::Stay);
        assert_eq!(s.save_error.as_deref(), Some("disk full"));
        s.test_edits = Some(Ok(()));
        s.request(Leave::Project("beta".into()));
        s.handle_key(key(KeyCode::Char('s')), &km);
        let Some(SaveStart::Work(ticket, work)) = s.begin_save(Some("proj"), &writer()) else { panic!("a dirty page saves") };
        assert_eq!(s.saved(&ticket, work()), SettingsAction::SwitchProject("beta".into()));
        assert!(s.save_error.is_none());
    }

    fn drawn(s: &mut SettingsShell, w: u16, h: u16) -> ratatui::buffer::Buffer {
        let km = keymaps();
        let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(w, h)).unwrap();
        term.draw(|f| {
            let area = f.area();
            let side = Rect { width: 28, ..area };
            let main = Rect { x: 28, width: area.width - 28, ..area };
            let chrome = Chrome {
                project_label: "proj",
                status: None,
                keymaps: &km,
                style: DisplayStyle::Mac,
                has_project: true,
                pointer: None,
            };
            s.render(f, side, main, &chrome);
        })
        .unwrap();
        term.backend().buffer().clone()
    }

    fn screen(s: &mut SettingsShell, w: u16, h: u16) -> String {
        let buf = drawn(s, w, h);
        let mut out = String::new();
        for y in 0..buf.area.height {
            for x in 0..buf.area.width {
                out.push_str(buf[(x, y)].symbol());
            }
            out.push('\n');
        }
        out
    }

    #[test]
    fn no_project_and_a_failed_read_say_what_to_do() {
        let mut s = SettingsShell::default();
        let t = s.begin_load(None, false).unwrap();
        s.loaded(&t, Ok(fixture_summary(None)));
        let text = screen(&mut s, 100, 60);
        for want in ["No project is open.", "Switch project…", "Add project…", "This computer"] {
            assert!(text.contains(want), "{want:?}:\n{text}");
        }
        let mut broken = fixture_summary(Some("proj"));
        broken.project = Some(Err("projects/proj.yaml: bad indent".into()));
        let t = s.begin_load(Some("proj"), true).unwrap();
        s.loaded(&t, Ok(broken));
        let text = screen(&mut s, 100, 70);
        for want in ["Couldn't read this project's settings", "proj.yaml: bad", "Try again", "Edit Project Settings"] {
            assert!(text.contains(want), "{want:?}:\n{text}");
        }
        let t = s.begin_load(Some("proj"), true).unwrap();
        assert!(screen(&mut s, 100, 30).contains("Loading…"));
        s.loaded(&t, Err("the read stopped".into()));
        let text = screen(&mut s, 100, 30);
        assert!(text.contains("Couldn't read the settings: the read stopped"), "{text}");
        assert!(text.contains("Press r"), "{text}");
    }

    /// A shell's Settings on General's page, loaded from `summary`, its
    /// focus on the page's first row (the theme).
    fn on_general(summary: GeneralSummary) -> SettingsShell {
        let mut s = SettingsShell::default();
        s.open(None);
        let t = s.begin_load(Some("proj"), false).unwrap();
        assert!(s.loaded(&t, Ok(summary)));
        s.set_region(Region::Page);
        s
    }

    fn on_appearance(summary: GeneralSummary) -> SettingsShell {
        let mut s = SettingsShell::default();
        s.open(Some(SettingsPage::Appearance));
        let t = s.begin_load(Some("proj"), false).unwrap();
        assert!(s.loaded(&t, Ok(summary)));
        s.set_region(Region::Page);
        s
    }

    fn written(theme: ThemePreference, editor: Option<&str>) -> UserConfig {
        let mut cfg = UserConfig {
            editor: editor.map(shelbi_state::ToolChoice::from),
            ..UserConfig::default()
        };
        Change::Theme(ClientTheme::roadster(theme)).apply(&mut cfg);
        cfg
    }

    #[test]
    fn the_mode_saves_at_once_shows_pending_and_a_failure_goes_back() {
        let mut s = on_appearance(fixture_summary(Some("proj")));
        assert_eq!(s.take_theme(), Some(ClientTheme::default()), "a load hands the file's theme to the shell");
        let km = keymaps();
        assert_eq!(
            s.handle_key(key(KeyCode::Left), &km),
            SettingsAction::Write(Change::Theme(ClientTheme::roadster(ThemePreference::Dark))),
            "Auto wraps back to Dark"
        );
        assert!(screen(&mut s, 100, 30).contains("Saving…"), "pending until the write lands");
        assert_eq!(s.handle_key(key(KeyCode::Left), &km), SettingsAction::Stay, "one save at a time");
        s.config_written(Ok(written(ThemePreference::Dark, None)));
        assert_eq!(s.take_theme(), Some(ClientTheme::roadster(ThemePreference::Dark)));
        assert!(screen(&mut s, 100, 30).contains("Saved to ~/.shelbi/config.yaml"));

        // → wraps, Enter steps on; a failed write puts the control back.
        assert_eq!(
            s.handle_key(key(KeyCode::Right), &km),
            SettingsAction::Write(Change::Theme(ClientTheme::roadster(ThemePreference::Auto)))
        );
        s.config_written(Err("Couldn't save config.yaml: read-only file system".into()));
        assert_eq!(
            s.take_theme(),
            Some(ClientTheme::roadster(ThemePreference::Dark)),
            "what the file holds is painted again"
        );
        assert_eq!(s.form().mode(&crate::theme::environment()), ThemePreference::Dark);
        let text = screen(&mut s, 100, 30);
        assert!(text.contains("read-only file system"), "{text}");
        // Enter on a theme field opens the list on its section.
        s.handle_key(key(KeyCode::Down), &km);
        assert_eq!(s.handle_key(key(KeyCode::Enter), &km), SettingsAction::Stay);
        assert!(s.theme_list().is_open());
        assert_eq!(s.theme_list().cursor().map(|c| c.mode), Some(Appearance::Light));
    }

    /// Appearance holds the mode, both modes' themes and the app icon;
    /// General doesn't.
    #[test]
    fn appearance_holds_the_theme_and_app_icon_and_general_doesnt() {
        let mut s = on_appearance(fixture_summary(Some("proj")));
        let text = screen(&mut s, 100, 50);
        for want in ["Appearance", "Mode", "Auto", "Light mode theme", "Dark mode theme · active", "Roadster Light", "Roadster Dark", "App icon"] {
            assert!(text.contains(want), "{want:?}:\n{text}");
        }
        let mut s = on_general(fixture_summary(Some("proj")));
        let text = screen(&mut s, 100, 50);
        for gone in ["Light mode theme", "Dark mode theme", "App icon"] {
            assert!(!text.contains(gone), "{gone:?} left General:\n{text}");
        }
        assert!(text.contains("Editor"), "{text}");
    }

    fn click_at(x: usize, y: usize) -> MouseEvent {
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: x as u16,
            row: y as u16,
            modifiers: KeyModifiers::NONE,
        }
    }

    /// Where `needle` first shows on `text`'s screen (its first column).
    fn find(text: &str, needle: &str) -> (usize, usize) {
        text.lines()
            .enumerate()
            .find_map(|(y, l)| l.find(needle).map(|x| (l[..x].chars().count(), y)))
            .unwrap_or_else(|| panic!("no {needle:?} in\n{text}"))
    }

    /// Each mode's field shows its theme with its swatches; a click opens
    /// the list on its section, whose rows preview with ↓ and keep on a
    /// click.
    #[test]
    fn the_theme_field_opens_the_list_and_a_row_keeps_its_theme() {
        let mut s = on_appearance(fixture_summary(Some("proj")));
        s.take_theme();
        let km = keymaps();
        let text = screen(&mut s, 100, 40);
        let (x, y) = find(&text, "Roadster Dark");
        let (side, main) = (Rect::new(0, 0, 28, 40), Rect::new(28, 0, 72, 40));
        assert_eq!(s.handle_mouse(click_at(x, y), side, main), SettingsAction::Stay);
        assert!(s.theme_list().is_open());
        let dark_roadster = shelbi_app::settings::theme_gallery::CardId::new(Appearance::Dark, shelbi_app::theme::ThemeChoice::Roadster);
        assert_eq!(s.theme_list().cursor(), Some(dark_roadster));
        let text = screen(&mut s, 100, 40);
        for row in ["Catppuccin Mocha", "Tokyo Night", "Dark mode theme", "[Auto]"] {
            assert!(text.contains(row), "{row}:\n{text}");
        }
        assert!(!text.contains("Omarchy"), "only on Omarchy");

        // ↓ previews the next theme in its slot (the shell paints it),
        // saving nothing.
        assert_eq!(s.handle_key(key(KeyCode::Down), &km), SettingsAction::Stay);
        let first = shelbi_app::settings::theme_gallery::palettes(Appearance::Dark)[0];
        let preview = ClientTheme::default().with_slot(Appearance::Dark, shelbi_app::theme::ThemeChoice::Palette(first));
        assert_eq!(s.take_theme(), Some(preview));
        // Esc puts back the theme in effect.
        assert_eq!(s.handle_key(key(KeyCode::Esc), &km), SettingsAction::Stay);
        assert_eq!(s.take_theme(), Some(ClientTheme::default()));
        assert!(!s.theme_list().is_open());

        // A click on Tokyo Night's row keeps it.
        s.open_theme_list();
        let text = screen(&mut s, 100, 40);
        let (x, y) = find(&text, "Tokyo Night");
        let tokyo = ClientTheme::default().with_slot(Appearance::Dark, shelbi_app::theme::ThemeChoice::parse("tokyo-night").unwrap());
        assert_eq!(s.handle_mouse(click_at(x, y), side, main), SettingsAction::Write(Change::Theme(tokyo)));
        assert_eq!(s.take_theme(), Some(tokyo), "painted at once");
        assert!(!s.theme_list().is_open());
    }

    /// Change Theme… before config.yaml reads: the list opens when it does.
    #[test]
    fn the_list_waits_for_the_config_to_read() {
        let mut s = SettingsShell::default();
        s.open(Some(SettingsPage::Appearance));
        s.open_theme_list();
        assert!(!s.theme_list().is_open(), "nothing to list yet");
        let ticket = s.begin_load(Some("proj"), false).unwrap();
        assert!(s.loaded(&ticket, Ok(fixture_summary(Some("proj")))));
        assert!(s.theme_list().is_open(), "opened once it read");
    }

    /// Leaving Settings under a preview puts back the theme in effect.
    #[test]
    fn leaving_settings_puts_back_a_preview() {
        let mut s = on_appearance(fixture_summary(Some("proj")));
        s.take_theme();
        s.open_theme_list();
        s.handle_key(key(KeyCode::Down), &keymaps());
        assert!(s.take_theme().is_some());
        s.close();
        assert_eq!(s.take_theme(), Some(ClientTheme::default()));
    }

    /// The App icon row: ←/→ and Enter step through the icons, a click on
    /// a segment picks it, and a write shows pending.
    #[test]
    fn the_app_icon_row_picks_with_keys_and_clicks() {
        let mut s = on_appearance(fixture_summary(Some("proj")));
        let km = keymaps();
        let text = screen(&mut s, 100, 40);
        for want in ["App icon", "Command Grille", " Retro ", " Racing S ", "Retro Racing S"] {
            assert!(text.contains(want), "{want:?}:\n{text}");
        }
        for _ in 0..3 {
            s.handle_key(key(KeyCode::Down), &km);
        }
        assert_eq!(s.handle_key(key(KeyCode::Left), &km), SettingsAction::Write(Change::AppIcon(AppIcon::RetroRacingS)));
        assert_eq!(s.form().app_icon(), AppIcon::RetroRacingS, "pending shows the pick");
        let mut cfg = UserConfig::default();
        cfg.desktop.app_icon = Some(AppIcon::RetroRacingS);
        s.config_written(Ok(cfg));
        assert_eq!(s.handle_key(key(KeyCode::Enter), &km), SettingsAction::Write(Change::AppIcon(AppIcon::CommandGrille)));
        s.config_written(Ok(UserConfig::default()));
        assert_eq!(s.handle_key(key(KeyCode::Right), &km), SettingsAction::Write(Change::AppIcon(AppIcon::Retro)));
        s.config_written(Err("read-only".into()));

        // A click on Racing S's segment picks it.
        let text = screen(&mut s, 100, 40);
        let (x, y) = text
            .lines()
            .enumerate()
            .find_map(|(y, l)| l.find(" Racing S ").map(|x| (l[..x].chars().count() + 1, y)))
            .unwrap_or_else(|| panic!("{text}"));
        let click = MouseEvent { kind: MouseEventKind::Down(MouseButton::Left), column: x as u16, row: y as u16, modifiers: KeyModifiers::NONE };
        assert_eq!(
            s.handle_mouse(click, Rect::new(0, 0, 28, 40), Rect::new(28, 0, 72, 40)),
            SettingsAction::Write(Change::AppIcon(AppIcon::RacingS))
        );
        let mut cfg = UserConfig::default();
        cfg.desktop.app_icon = Some(AppIcon::RacingS);
        s.config_written(Ok(cfg));
        // And on Retro Racing S's, the last of the four.
        let text = screen(&mut s, 100, 40);
        let (x, y) = text
            .lines()
            .enumerate()
            .find_map(|(y, l)| l.find(" Retro Racing S ").map(|x| (l[..x].chars().count() + 1, y)))
            .unwrap_or_else(|| panic!("{text}"));
        let click = MouseEvent { kind: MouseEventKind::Down(MouseButton::Left), column: x as u16, row: y as u16, modifiers: KeyModifiers::NONE };
        assert_eq!(
            s.handle_mouse(click, Rect::new(0, 0, 28, 40), Rect::new(28, 0, 72, 40)),
            SettingsAction::Write(Change::AppIcon(AppIcon::RetroRacingS))
        );
    }

    /// The Default shell (Windows only): ⏎ and ←/→ step through the
    /// installed shells, and a missing one says what runs instead.
    #[test]
    fn the_default_shell_row_steps_through_the_installed_shells() {
        use shelbi_state::shells::{InstalledShell, ShellKind};
        let mut s = on_general(fixture_summary(Some("proj")));
        let mut detected = fixture_detected();
        detected.shells = vec![
            InstalledShell { kind: ShellKind::Pwsh, path: r"C:\Program Files\PowerShell\7\pwsh.exe".into() },
            InstalledShell { kind: ShellKind::GitBash, path: r"C:\Program Files\Git\bin\bash.exe".into() },
        ];
        detected.default_shell = Some(r"C:\Program Files\PowerShell\7\pwsh.exe".into());
        s.tools_detected(detected);
        let text = screen(&mut s, 100, 60);
        if !shelbi_state::shells::offers_setting() {
            assert!(!text.contains("Default shell"), "Windows only:\n{text}");
            return;
        }
        for want in ["Default shell", "PowerShell 7 (pwsh)", "Used for new terminals Shelbi opens."] {
            assert!(text.contains(want), "{want:?}:\n{text}");
        }
        let km = keymaps();
        let row = s.actions().iter().position(|a| a.does == Does::DefaultShell).unwrap();
        while s.action != row {
            s.handle_key(key(KeyCode::Down), &km);
        }
        assert_eq!(s.handle_key(key(KeyCode::Right), &km), SettingsAction::Write(Change::Shell(Some("git-bash".into()))));
        s.config_written(Ok(UserConfig { shell: Some("wsl".into()), ..UserConfig::default() }));
        let text = screen(&mut s, 100, 60);
        assert!(text.contains("WSL (not installed)"), "{text}");
        assert!(text.contains("WSL isn't installed, so Shelbi is using"), "{text}");
        assert_eq!(s.handle_key(key(KeyCode::Enter), &km), SettingsAction::Write(Change::Shell(Some("pwsh".into()))));
    }

    /// Too narrow for the four names, the App icon control shows the
    /// chosen one (never cut off) and a click on it steps to the next.
    #[test]
    fn a_narrow_app_icon_row_keeps_the_chosen_icon() {
        let mut summary = fixture_summary(Some("proj"));
        summary.global.preferences = Ok(general::Preferences { app_icon: AppIcon::RacingS, ..general::Preferences::default() });
        let mut s = on_appearance(summary);
        // The segment showing `name`, alone on its row, clicked.
        let click_alone = |s: &mut SettingsShell, name: &str| {
            let text = screen(s, 60, 50);
            let (x, y) = text
                .lines()
                .enumerate()
                .find_map(|(y, l)| l.find(&format!(" {name} ")).map(|x| (l[..x].chars().count() + 1, y)))
                .unwrap_or_else(|| panic!("{name}:\n{text}"));
            let row = text.lines().nth(y).unwrap_or_default();
            for other in AppIcon::ALL.iter().map(|i| i.label()).filter(|l| *l != name && !name.contains(l)) {
                assert!(!row.contains(other), "{other} beside {name}:\n{text}");
            }
            let click = MouseEvent { kind: MouseEventKind::Down(MouseButton::Left), column: x as u16, row: y as u16, modifiers: KeyModifiers::NONE };
            s.handle_mouse(click, Rect::new(0, 0, 28, 50), Rect::new(28, 0, 32, 50))
        };
        assert_eq!(click_alone(&mut s, "Racing S"), SettingsAction::Write(Change::AppIcon(AppIcon::RetroRacingS)));
        let mut cfg = UserConfig::default();
        cfg.desktop.app_icon = Some(AppIcon::RetroRacingS);
        s.config_written(Ok(cfg));
        assert_eq!(
            click_alone(&mut s, "Retro Racing S"),
            SettingsAction::Write(Change::AppIcon(AppIcon::CommandGrille)),
            "Retro Racing S wraps to the first"
        );
    }

    /// [`on_general`] with the fixture's installed tools detected.
    fn with_tools(summary: GeneralSummary) -> SettingsShell {
        let mut s = on_general(summary);
        s.tools_detected(fixture_detected());
        s
    }

    #[test]
    fn a_click_anywhere_on_a_picker_opens_its_list() {
        let mut s = with_tools(fixture_summary(Some("proj")));
        let km = keymaps();
        let side = Rect::new(0, 0, 28, 40);
        let main = Rect::new(28, 0, 72, 40);
        for (label, setting) in [("Editor", ToolSetting::Editor), ("Diff tool", ToolSetting::DiffTool)] {
            let text = screen(&mut s, 100, 40);
            let at = text.lines().position(|l| l.trim_end().ends_with(&format!("  {label}"))).unwrap_or_else(|| panic!("{text}"));
            let lines: Vec<&str> = text.lines().collect();
            assert!(lines[at + 1].contains("▄▄▄▄") && lines[at + 2].contains("▾") && lines[at + 3].contains("▀▀▀▀"), "{text}");
            for y in at + 1..=at + 3 {
                assert!(!s.tool_layer().is_open());
                let click = MouseEvent {
                    kind: MouseEventKind::Down(MouseButton::Left),
                    column: 60,
                    row: y as u16,
                    modifiers: KeyModifiers::NONE,
                };
                assert_eq!(s.handle_mouse(click, side, main), SettingsAction::Stay);
                assert_eq!(s.tool_layer().setting(), Some(setting), "a click on row {y} opens the list");
                assert_eq!(s.handle_key(key(KeyCode::Esc), &km), SettingsAction::Stay);
                assert_eq!(s.page(), SettingsPage::General, "Esc closed the list, not Settings");
                screen(&mut s, 100, 40);
            }
        }
    }

    #[test]
    fn the_list_draws_the_choices_and_a_click_picks_an_app() {
        let mut s = with_tools(fixture_summary(Some("proj")));
        let km = keymaps();
        s.handle_key(key(KeyCode::Enter), &km);
        let text = screen(&mut s, 100, 40);
        for want in [
            " Editor ",
            "Default ($EDITOR or vim)",
            "Command line",
            "Neovim (nvim)",
            "Applications",
            "Visual Studio Code",
            "Zed",
            "Browse…",
            "Other command…",
            "No setting: runs vim, the default.",
            "⏎ pick · Esc close",
        ] {
            assert!(text.contains(want), "{want:?}:\n{text}");
        }
        let (x, y) = text
            .lines()
            .enumerate()
            .find_map(|(y, l)| l.find("  Zed ").map(|x| (l[..x].chars().count() + 3, y)))
            .unwrap_or_else(|| panic!("{text}"));
        let click = MouseEvent { kind: MouseEventKind::Down(MouseButton::Left), column: x as u16, row: y as u16, modifiers: KeyModifiers::NONE };
        let zed = shelbi_state::ToolChoice::app("/Applications/Zed.app");
        assert_eq!(
            s.handle_mouse(click, Rect::new(0, 0, 28, 40), Rect::new(28, 0, 72, 40)),
            SettingsAction::Write(Change::Editor(Some(zed.clone())))
        );
        assert!(!s.tool_layer().is_open());
        // Pending until the write lands, then saved.
        assert!(screen(&mut s, 100, 40).contains("Saving…"));
        s.config_written(Ok(UserConfig { editor: Some(zed), ..UserConfig::default() }));
        let text = screen(&mut s, 100, 40);
        for want in ["Saved to ~/.shelbi/config.yaml", " Zed ", "Shelbi runs      Zed (your setting)"] {
            assert!(text.contains(want), "{want:?}:\n{text}");
        }
    }

    /// General with this `tailscale.enabled`, after a look that found `found`.
    fn with_tailscale(enabled: bool, found: Tailscale) -> SettingsShell {
        let mut cfg = UserConfig::default();
        cfg.tailscale.set_enabled(enabled);
        let mut summary = fixture_summary(None);
        summary.global.preferences = Ok(general::Preferences::from_config(&cfg));
        let mut s = on_general(summary);
        looked(&mut s, found);
        s
    }

    fn looked(s: &mut SettingsShell, found: Tailscale) {
        let now = std::time::Instant::now();
        with_machines(s, now, found, Vec::new());
    }

    fn with_machines(
        s: &mut SettingsShell,
        now: std::time::Instant,
        found: Tailscale,
        machines: Vec<tailscale_ssh::Machine>,
    ) {
        s.tailscale_read(now, Some(Reading { found, machines, again: std::time::Duration::from_secs(20) }));
    }

    /// General with these machines in Tailscale SSH's table, the keys on
    /// `on`'s row, and the actions its dialog runs.
    fn with_ssh(machines: Vec<tailscale_ssh::Machine>, on: &str) -> (SettingsShell, Arc<FakeSsh>) {
        let mut s = with_tailscale(true, Tailscale::Running);
        with_machines(&mut s, std::time::Instant::now(), Tailscale::Running, machines);
        let fake = Arc::new(FakeSsh::default());
        s.ssh_layer.actions = fake.clone();
        s.action = labels(&s).iter().position(|l| l == on).unwrap_or_else(|| panic!("{on}: {:?}", labels(&s)));
        (s, fake)
    }

    fn press(s: &mut SettingsShell, code: KeyCode) -> SettingsAction {
        s.handle_key(key(code), &keymaps())
    }

    /// Let the dialog's thread get to `until`.
    #[cfg(unix)]
    fn ssh_until(s: &mut SettingsShell, until: impl Fn(&ssh::View) -> bool) -> ssh::View {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        loop {
            s.poll_ssh();
            let view = s.ssh_layer.view().expect("the dialog shows");
            if until(&view) {
                // The view may be newer than the poll, which moves the keys.
                s.poll_ssh();
                return view;
            }
            assert!(std::time::Instant::now() < deadline, "{view:?}");
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
    }

    #[test]
    fn each_machine_says_what_it_offers_and_what_can_be_done() {
        let (mut s, _) = with_ssh(every_row(), "devbox");
        let text = screen(&mut s, 140, 90);
        let row = |name: &str| {
            let is_it = |l: &&str| l.contains(&format!(" {name} ")) && l.contains('│');
            text.lines().find(is_it).unwrap_or_else(|| panic!("{name}:\n{text}"))
        };
        for (name, says, control) in [
            ("devbox", "Yes", "Automatic ▾"),
            ("ours", "Yes", "On ▾"),
            ("switching", "Yes · switches when its workers finish", "Automatic ▾"),
            ("busy", "Yes · fix-login is running on busy (delta)", "Automatic ▾"),
            ("waits", "Yes · needs you to approve the sign-in", "Automatic ▾"),
            ("ohmacky", "No", "Turn On…"),
            ("busy-off", "No · fix-login is running on busy-off (delta)", "Turn On…"),
            ("stopped", "No longer", "Turn On…"),
            ("mac2", "No · uses the Tailscale app, which can't accept it", ""),
            ("nas", "No · Tailscale doesn't support it there", ""),
            ("own-port", "No · your SSH config uses another SSH server there", ""),
            ("away", "Offline · last seen 2h ago", ""),
        ] {
            let cells: Vec<&str> = row(name).rsplit('│').take(2).map(|c| c.trim_matches([' ', '▌', '▐'])).collect();
            assert_eq!(cells, [control, says], "{name}");
        }
        for want in ["waits needs you to approve the sign-in on Tailscale.", "Open Link", "Connect with Tailscale SSH"] {
            assert!(text.contains(want), "{want}:\n{text}");
        }
        // Where nothing can be done, the keys have nowhere to stop.
        assert!(["mac2", "nas", "own-port", "away"].iter().all(|m| !labels(&s).iter().any(|l| l == m)));

        // At 80 columns nothing is cut: the words go on below.
        let text = screen(&mut s, 80, 120).replace('\n', " ");
        for word in ["uses the", "Tailscale app,", "can't accept it"] {
            assert!(text.contains(word), "{word}:\n{text}");
        }
    }

    // Unix only: it agrees in the dialog, which a Windows hub never asks (SSH is refused there; `unsupported_here`).
    #[cfg(unix)]
    #[test]
    fn mac2_offers_to_turn_it_on_until_it_is_known_that_it_cant() {
        let (mut s, fake) = with_ssh(vec![ssh_machine("mac2", Offers::No)], "mac2");
        press(&mut s, KeyCode::Enter);
        assert_eq!(s.ssh_layer.view().unwrap().title(), "Turn on Tailscale SSH on mac2?");
        let why = "mac2 uses the Tailscale app, which can't accept Tailscale SSH.";
        fake.answer(&[], Err(Failed { message: why.into(), policy: None, again: Again::No, ..refused("mac2") }));
        press(&mut s, KeyCode::Tab);
        press(&mut s, KeyCode::Enter);
        let view = ssh_until(&mut s, |v| matches!(v.phase, Phase::Failed(_)));
        assert_eq!(view.buttons().len(), 1, "only Close");
        assert!(screen(&mut s, 120, 60).contains("which can't accept"));
        assert_eq!(press(&mut s, KeyCode::Enter), SettingsAction::LookForTailscale);

        let cant = ssh_machine("mac2", Offers::Cant(WhyNot::App));
        with_machines(&mut s, std::time::Instant::now(), Tailscale::Running, vec![cant]);
        let text = screen(&mut s, 120, 60);
        assert!(text.contains("uses the Tailscale app") && !text.contains("Turn On…"), "{text}");
        assert!(!labels(&s).contains(&"mac2".to_string()));
    }

    // Unix only: it agrees in the dialog, which a Windows hub never asks (SSH is refused there; `unsupported_here`).
    #[cfg(unix)]
    #[test]
    fn nothing_runs_at_a_machine_before_the_user_agrees() {
        let (mut s, fake) = with_ssh(vec![ssh_machine("ohmacky", Offers::No)], "ohmacky");
        press(&mut s, KeyCode::Enter);
        let text = screen(&mut s, 120, 60);
        for want in ["Shelbi will run this on ohmacky:", "  tailscale set --ssh", "will hang, yours", " Cancel "] {
            assert!(text.contains(want), "{want}:\n{text}");
        }
        // Cancel has the keys, so a second Enter only closes it.
        assert_eq!(press(&mut s, KeyCode::Enter), SettingsAction::LookForTailscale);
        assert!(!s.ssh_layer.is_open());
        press(&mut s, KeyCode::Enter);
        press(&mut s, KeyCode::Esc);
        assert!(!s.ssh_layer.is_open() && fake.calls().is_empty());

        // A busy machine isn't asked about, and says why.
        let busy = every_row().into_iter().find(|m| m.name == "busy-off").unwrap();
        let (mut s, fake) = with_ssh(vec![busy], "busy-off");
        press(&mut s, KeyCode::Enter);
        assert!(!s.ssh_layer.is_open() && fake.calls().is_empty());
        let text = screen(&mut s, 140, 60);
        assert!(text.contains("fix-login is running on busy-off (delta). Turn this on when it's done."), "{text}");
    }

    // Unix only: it agrees in the dialog, which a Windows hub never asks (SSH is refused there; `unsupported_here`).
    #[cfg(unix)]
    #[test]
    fn the_dialog_shows_the_approval_and_closing_settings_undoes_the_change() {
        let (mut s, fake) = with_ssh(vec![ssh_machine("ohmacky", Offers::No)], "ohmacky");
        let link = ApprovalLink::read("https://login.tailscale.com/a/123").unwrap();
        fake.waits(&[Progress::Changing, Progress::NeedsApproval { link: link.clone() }]);
        press(&mut s, KeyCode::Enter);
        press(&mut s, KeyCode::Tab);
        press(&mut s, KeyCode::Enter);
        ssh_until(&mut s, |v| v.link().is_some());
        let text = screen(&mut s, 120, 60);
        assert!(text.contains(link.as_str()) && text.contains("Shelbi waits up to"), "{text}");
        // The link opens only when the user says so.
        press(&mut s, KeyCode::Tab);
        assert_eq!(press(&mut s, KeyCode::Enter), SettingsAction::OpenUrl(link.to_string()));
        assert_eq!(fake.calls(), ["turn on ohmacky"]);
        s.close();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while fake.calls() != ["turn on ohmacky", "undone ohmacky"] {
            assert!(std::time::Instant::now() < deadline, "{:?}", fake.calls());
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
    }

    /// The link can come before the dialog first looks at what it runs.
    // Unix only: it agrees in the dialog, which a Windows hub never asks (SSH is refused there; `unsupported_here`).
    #[cfg(unix)]
    #[test]
    fn the_keys_are_on_cancel_however_soon_the_link_comes() {
        let (mut s, fake) = with_ssh(vec![ssh_machine("ohmacky", Offers::No)], "ohmacky");
        let link = ApprovalLink::read("https://login.tailscale.com/a/123").unwrap();
        fake.waits(&[Progress::Changing, Progress::NeedsApproval { link: link.clone() }]);
        press(&mut s, KeyCode::Enter);
        press(&mut s, KeyCode::Tab);
        press(&mut s, KeyCode::Enter);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while s.ssh_layer.view().unwrap().link().is_none() {
            assert!(std::time::Instant::now() < deadline, "{:?}", s.ssh_layer.view());
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        assert!(s.poll_ssh(), "its first look");
        press(&mut s, KeyCode::Tab);
        let pressed = press(&mut s, KeyCode::Enter);
        assert_eq!(pressed, SettingsAction::OpenUrl(link.to_string()), "{:?}", s.ssh_layer.view().unwrap().phase);
    }

    #[test]
    fn a_failure_shows_the_steps_and_each_rule_with_its_copy() {
        let ohmacky = ssh_machine("ohmacky", Offers::No);
        let (mut s, _) = with_ssh(vec![ohmacky.clone()], "ohmacky");
        let failed = by_hand("ohmacky");
        s.ssh_layer.stage(&ohmacky, Turn::On, Phase::Failed(failed.clone()));
        let text = screen(&mut s, 120, 80);
        for want in [
            "needs sudo",
            "2. At ohmacky itself",
            "Add this rule to your tailnet policy",
            "iphone-14-pro",
            "Or allow only this computer",
            "    \"action\": \"accept\",",
            "tag:shelbi-hub",
            "allow port 22",
            "Open Access Controls ›",
            "Check Again",
        ] {
            assert!(text.contains(want), "{want}:\n{text}");
        }
        // The keys go through every Copy, then the policy page, then the buttons.
        let Some(shelbi_state::tailnet::policy::Suggestion::Add { rule, narrower }) = failed.policy.map(|p| *p) else { panic!() };
        for copied in ["sudo tailscale set --ssh", "sudo tailscale set --ssh=false", &rule.text, &narrower.unwrap().text] {
            assert_eq!(press(&mut s, KeyCode::Enter), SettingsAction::Copy(copied.into()));
            press(&mut s, KeyCode::Tab);
        }
        assert_eq!(press(&mut s, KeyCode::Enter), SettingsAction::OpenUrl(tailscale_ssh::ACCESS_CONTROLS.into()));
        assert!(screen(&mut s, 120, 80).contains("Copied"));

        // In a small terminal the keys bring each rule into view, the buttons
        // staying where they are.
        for tabs in 0..6 {
            let text = screen(&mut s, 80, 24);
            assert!(text.contains("Check Again"), "{tabs}:\n{text}");
            press(&mut s, KeyCode::Tab);
        }
    }

    // Unix only: it agrees in the dialog, which a Windows hub never asks (SSH is refused there; `unsupported_here`).
    #[cfg(unix)]
    #[test]
    fn the_menu_saves_a_choice_and_a_refusal_says_why() {
        let (mut s, fake) = with_ssh(every_row(), "devbox");
        press(&mut s, KeyCode::Enter);
        let text = screen(&mut s, 120, 60);
        assert!(text.contains("Use it on devbox") && text.contains("follows the switch above ✓"), "{text}");
        press(&mut s, KeyCode::Down);
        let SettingsAction::ChooseSsh(choice) = press(&mut s, KeyCode::Enter) else { panic!("a choice to save") };
        assert_eq!((choice.name.as_str(), choice.choice), ("devbox", Some(Use::On)));
        assert!(!s.ssh_layer.is_open() && s.ssh.is_saving());
        s.ssh_chosen(Err("devbox has workers running.".into()));
        assert!(screen(&mut s, 120, 80).contains("devbox has workers running."));

        // Off at the machine itself is there only where Shelbi turned it on,
        // and asks first.
        s.action = labels(&s).iter().position(|l| l == "ours").unwrap();
        press(&mut s, KeyCode::Enter);
        press(&mut s, KeyCode::End);
        assert!(screen(&mut s, 120, 60).contains("Turn Off on ours…"));
        press(&mut s, KeyCode::Enter);
        assert_eq!(s.ssh_layer.view().unwrap().title(), "Turn off Tailscale SSH on ours?");
        assert!(fake.calls().is_empty());
    }

    // Unix only: it agrees in the dialog, which a Windows hub never asks (SSH is refused there; `unsupported_here`).
    #[cfg(unix)]
    #[test]
    fn a_click_works_the_table_the_menu_and_the_dialog() {
        let (mut s, _) = with_ssh(vec![ssh_machine("devbox", Offers::Yes), ssh_machine("ohmacky", Offers::No)], "devbox");
        let (side, main) = (Rect::new(0, 0, 28, 60), Rect::new(28, 0, 92, 60));
        let click = |s: &mut SettingsShell, at: &str| {
            let (x, y) = find(&screen(s, 120, 60), at);
            s.handle_mouse(click_at(x, y), side, main)
        };
        click(&mut s, "Automatic ▾");
        assert!(matches!(click(&mut s, " Off "), SettingsAction::ChooseSsh(_)));
        s.ssh_chosen(Ok(()));
        click(&mut s, "Turn On…");
        assert!(s.ssh_layer.view().is_some());
        assert_eq!(click(&mut s, " Cancel "), SettingsAction::LookForTailscale);
        assert!(!s.ssh_layer.is_open());
    }

    /// The table and each step of the dialog, in Light, and with
    /// `SHELBI_THEME_DUMP=<dir>` written there in both, for checking by eye.
    #[test]
    fn tailscale_ssh_reads_in_light() {
        let ohmacky = ssh_machine("ohmacky", Offers::No);
        let link = ApprovalLink::read("https://login.tailscale.com/a/1234567890").unwrap();
        let approval = Phase::Running { progress: Progress::NeedsApproval { link }, cancelled: false };
        for (name, phase) in [
            ("table", None),
            ("menu", None),
            ("ask", Some(Phase::Ask)),
            ("approval", Some(approval)),
            ("rule", Some(Phase::Failed(refused("ohmacky")))),
            ("steps", Some(Phase::Failed(by_hand("ohmacky")))),
        ] {
            let (mut s, _) = with_ssh(every_row(), if name == "menu" { "ours" } else { "busy-off" });
            match phase {
                Some(phase) => s.ssh_layer.stage(&ohmacky, Turn::On, phase),
                None if name == "menu" => drop(press(&mut s, KeyCode::Enter)),
                None => {}
            }
            for (w, h) in [(130, 78), (80, 24)] {
                let name = format!("tailscale-ssh-{name}-{w}x{h}");
                if let Ok(dir) = std::env::var("SHELBI_THEME_DUMP") {
                    let dark = drawn(&mut s, w, h);
                    crate::theme::dump_dark_html(std::path::Path::new(&dir), &format!("{name}-dark"), &dark);
                }
                crate::theme::with_appearance(Appearance::Light, || {
                    crate::theme::assert_light_readable(&name, &drawn(&mut s, w, h));
                });
            }
        }
    }

    #[test]
    fn the_tailscale_ssh_switch_saves_and_looks_again() {
        let (mut s, _) = with_ssh(Vec::new(), tailscale_ssh::SSH_LABEL);
        let now = std::time::Instant::now();
        assert!(!s.begin_tailscale(now));
        assert_eq!(press(&mut s, KeyCode::Right), SettingsAction::Write(Change::TailscaleSsh(true)));
        assert!(screen(&mut s, 120, 60).contains("Connect with Tailscale SSH  [■■ on ]"));
        let mut cfg = UserConfig::default();
        cfg.tailscale.set_ssh(true);
        s.config_written(Ok(cfg));
        assert!(s.begin_tailscale(now));
    }

    fn labels(s: &SettingsShell) -> Vec<String> {
        s.actions().into_iter().map(|a| a.label).collect()
    }

    #[test]
    fn general_shows_each_state_of_the_tailscale_group() {
        let group = |enabled, found| {
            let mut s = with_tailscale(enabled, found);
            (labels(&s)[2..].to_vec(), screen(&mut s, 110, 60))
        };
        let line_with = |text: &str, want: &str| text.lines().any(|l| l.contains(want));

        let (rows, text) = group(true, Tailscale::Running);
        assert_eq!(
            rows[..4],
            ["Use Tailscale for machine status", "Connect with Tailscale SSH", "Shelbi tag", "Edit config.yaml"]
        );
        for want in ["Use Tailscale for machine status  [■■ on ]", "tag:shelbi", tailscale::STATUS_HELP, tailscale::TAG_HELP, tailscale::SCOPE_NOTE] {
            assert!(text.contains(want), "{want:?}:\n{text}");
        }

        let (rows, text) = group(false, Tailscale::Installed);
        assert_eq!(rows[..2], ["Use Tailscale for machine status", "Edit config.yaml"]);
        assert!(text.contains("Use Tailscale for machine status  [ off  ]") && !text.contains("tag:shelbi"), "{text}");

        // Stopped: one line, which can still be turned off.
        let (rows, text) = group(true, Tailscale::NotRunning);
        assert_eq!(rows[..2], ["Use Tailscale for machine status", "Edit config.yaml"]);
        assert!(line_with(&text, &format!("{}  [■■ on ]", tailscale::NOT_RUNNING)), "{text}");
        assert!(!text.contains(tailscale::STATUS_HELP) && !text.contains(tailscale::SCOPE_NOTE), "{text}");

        // No CLI: one line, and nothing on it acts.
        let (rows, text) = group(true, Tailscale::NotFound);
        assert_eq!(rows[0], "Edit config.yaml");
        assert!(line_with(&text, &format!("{}  [ off  ]", tailscale::NOT_FOUND)), "{text}");
        assert!(!text.contains(tailscale::STATUS_LABEL), "{text}");

        // Before the first look: nothing.
        let mut s = on_general(fixture_summary(None));
        assert!(!screen(&mut s, 110, 60).contains("Tailscale"));
    }

    #[test]
    fn the_tailscale_switch_flips_and_a_failed_write_puts_it_back() {
        let mut s = with_tailscale(true, Tailscale::Running);
        let km = keymaps();
        s.handle_key(key(KeyCode::Down), &km);
        s.handle_key(key(KeyCode::Down), &km);
        assert_eq!(s.handle_key(key(KeyCode::Right), &km), SettingsAction::Stay, "already on");
        assert_eq!(s.handle_key(key(KeyCode::Enter), &km), SettingsAction::Write(Change::TailscaleEnabled(false)));
        assert!(screen(&mut s, 110, 60).contains("machine status  [ off  ]"), "shown at once");
        s.config_written(Err("Couldn't save config.yaml: read-only".into()));
        let text = screen(&mut s, 110, 60);
        assert!(text.contains("machine status  [■■ on ]") && text.contains("read-only"), "{text}");
        // A click works too, and once it's saved Settings looks again.
        let now = std::time::Instant::now();
        assert!(!s.begin_tailscale(now), "the last look is recent");
        let (x, y) = find(&text, "[■■ on ]");
        let (side, main) = (Rect::new(0, 0, 28, 60), Rect::new(28, 0, 82, 60));
        assert_eq!(s.handle_mouse(click_at(x, y), side, main), SettingsAction::Write(Change::TailscaleEnabled(false)));
        let mut cfg = UserConfig::default();
        cfg.tailscale.set_enabled(false);
        s.config_written(Ok(cfg));
        assert!(s.begin_tailscale(now));
        assert!(!screen(&mut s, 110, 60).contains("tag:shelbi"));
    }

    #[test]
    fn the_shelbi_tag_is_typed_and_a_bad_one_says_why() {
        let mut s = with_tailscale(true, Tailscale::Running);
        let km = keymaps();
        let tag = labels(&s).iter().position(|l| l == "Shelbi tag").unwrap();
        for _ in 0..tag {
            s.handle_key(key(KeyCode::Down), &km);
        }
        assert_eq!(s.handle_key(key(KeyCode::Enter), &km), SettingsAction::Stay);
        assert!(s.typing());
        s.handle_key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL), &km);
        s.paste("my devices");
        assert_eq!(s.handle_key(key(KeyCode::Enter), &km), SettingsAction::Stay);
        assert!(s.typing());
        assert!(screen(&mut s, 110, 60).contains("only letters, numbers and dashes"));
        s.handle_key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL), &km);
        s.paste("lab");
        assert_eq!(s.handle_key(key(KeyCode::Enter), &km), SettingsAction::Write(Change::TailscaleTag("tag:lab".into())));
        assert!(screen(&mut s, 110, 60).contains("tag:lab"));
    }

    #[test]
    fn the_focus_stays_on_its_row_as_the_group_comes_and_goes() {
        let mut s = on_general(fixture_summary(None));
        let km = keymaps();
        s.handle_key(key(KeyCode::Down), &km);
        s.handle_key(key(KeyCode::Down), &km);
        let on = |s: &SettingsShell| labels(s)[s.action].clone();
        assert_eq!(on(&s), "Edit config.yaml");
        looked(&mut s, Tailscale::Running);
        assert_eq!(on(&s), "Edit config.yaml");
        looked(&mut s, Tailscale::NotFound);
        assert_eq!(on(&s), "Edit config.yaml");
    }

    /// Settings ▸ Workspaces says where Tailscale's settings are, only while
    /// this computer uses it.
    #[test]
    fn workspaces_points_at_general_while_tailscale_is_in_use() {
        let mut s = SettingsShell::default();
        s.open(Some(SettingsPage::Workspaces));
        let t = s.workspaces.begin_load(Some("proj"), true).unwrap();
        s.workspaces.loaded(&t, fixture_pool("proj"));
        for found in [Tailscale::NotFound, Tailscale::Installed, Tailscale::NotRunning] {
            looked(&mut s, found);
            assert!(!screen(&mut s, 110, 80).contains("Tailscale"), "{found:?}");
        }
        looked(&mut s, Tailscale::Running);
        let text = screen(&mut s, 110, 80);
        let (x, y) = find(&text, tailscale::POINTER);
        let (side, main) = (Rect::new(0, 0, 28, 80), Rect::new(28, 0, 82, 80));
        assert_eq!(s.handle_mouse(click_at(x, y), side, main), SettingsAction::Load);
        assert_eq!(s.page(), SettingsPage::General);
    }

    #[test]
    fn a_failed_pick_goes_back_and_says_why() {
        let mut s = with_tools(fixture_summary(Some("proj")));
        let km = keymaps();
        s.handle_key(key(KeyCode::Down), &km);
        s.handle_key(key(KeyCode::Enter), &km);
        assert_eq!(s.tool_layer().setting(), Some(ToolSetting::DiffTool));
        // Past Git's difftool, to Difftastic.
        s.handle_key(key(KeyCode::Down), &km);
        s.handle_key(key(KeyCode::Down), &km);
        assert_eq!(
            s.handle_key(key(KeyCode::Enter), &km),
            SettingsAction::Write(Change::DiffTool(Some("difft".into())))
        );
        assert!(screen(&mut s, 100, 40).contains("Difftastic (difft)"), "pending shows the pick");
        s.config_written(Err("Couldn't save config.yaml: read-only".into()));
        let text = screen(&mut s, 100, 40);
        assert!(text.contains("read-only") && text.contains("Shelbi's diff view"), "{text}");
        assert!(text.contains("Shelbi runs      Shelbi's diff view"), "{text}");
    }

    #[test]
    fn other_command_takes_every_key_while_typed_and_saves_only_on_enter() {
        let mut s = with_tools(fixture_summary(Some("proj")));
        let km = keymaps();
        // The list's last entry: Other command…, which types under the picker.
        s.handle_key(key(KeyCode::Enter), &km);
        s.handle_key(key(KeyCode::End), &km);
        assert_eq!(s.handle_key(key(KeyCode::Enter), &km), SettingsAction::Stay);
        assert!(s.typing() && !s.tool_layer().is_open());
        // Letters, digits, `r`, `q`, the nav keys: all typed, nothing acts.
        for c in "code -w1rqjk".chars() {
            assert_eq!(s.handle_key(key(KeyCode::Char(c)), &km), SettingsAction::Stay);
        }
        assert_eq!(s.form().draft().unwrap().text(), "code -w1rqjk");
        assert_eq!(s.handle_key(key(KeyCode::Tab), &km), SettingsAction::Stay);
        assert_eq!(s.region(), Region::Page, "Tab doesn't leave the field");
        assert!(screen(&mut s, 100, 30).contains("⏎ save · Esc put back"));
        // Esc puts it back without a write.
        assert_eq!(s.handle_key(key(KeyCode::Esc), &km), SettingsAction::Stay);
        assert!(!s.typing() && s.form().editor().is_none());
        assert!(s.region() == Region::Page, "Esc closed the field, not Settings");

        s.handle_key(key(KeyCode::Enter), &km);
        s.handle_key(key(KeyCode::End), &km);
        s.handle_key(key(KeyCode::Enter), &km);
        assert!(s.paste("code --wait"), "a paste types into the field");
        assert_eq!(
            s.handle_key(key(KeyCode::Enter), &km),
            SettingsAction::Write(Change::Editor(Some("code --wait".into())))
        );
        s.config_written(Ok(written(ThemePreference::Auto, Some("code --wait"))));
        let text = screen(&mut s, 100, 40);
        for want in ["Visual Studio Code (code --wait)", "Shelbi runs      code --wait (your setting)"] {
            assert!(text.contains(want), "{want:?}:\n{text}");
        }
        // Default clears it: the fallback again.
        s.handle_key(key(KeyCode::Enter), &km);
        s.handle_key(key(KeyCode::Home), &km);
        assert_eq!(s.handle_key(key(KeyCode::Enter), &km), SettingsAction::Write(Change::Editor(None)));
        s.config_written(Ok(written(ThemePreference::Auto, None)));
        let text = screen(&mut s, 100, 40);
        assert!(text.contains("Default ($EDITOR or vim)") && text.contains("vim (the default)"), "{text}");
    }

    #[test]
    fn browse_opens_a_path_prompt_over_the_page() {
        let mut s = with_tools(fixture_summary(Some("proj")));
        let km = keymaps();
        s.handle_key(key(KeyCode::Enter), &km);
        s.handle_key(key(KeyCode::End), &km);
        s.handle_key(key(KeyCode::Up), &km);
        assert_eq!(s.handle_key(key(KeyCode::Enter), &km), SettingsAction::Stay);
        assert!(s.tool_layer().browsing());
        let text = screen(&mut s, 100, 40);
        for want in [" Browse for an editor ", "/Applications/", "Tab completes", "Cancel", "Choose", "Tab complete"] {
            assert!(text.contains(want), "{want:?}:\n{text}");
        }
        // Keys type into the prompt, never the page; a refused path says why.
        s.handle_key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL), &km);
        assert!(s.paste("/nonexistent/shelbi-tool"));
        assert_eq!(s.handle_key(key(KeyCode::Enter), &km), SettingsAction::Stay);
        let (text, error) = s.tool_layer().browse_text().unwrap();
        assert_eq!(text, "/nonexistent/shelbi-tool");
        assert!(error.unwrap().contains("doesn't exist"));
        assert!(screen(&mut s, 100, 40).contains("doesn't exist"));
        assert_eq!(s.handle_key(key(KeyCode::Esc), &km), SettingsAction::Stay);
        assert!(!s.tool_layer().is_open() && s.page() == SettingsPage::General);
    }

    #[test]
    fn the_fallback_names_editor_from_the_environment() {
        let mut summary = fixture_summary(Some("proj"));
        summary.global.env_editor = Some("nvim -p".into());
        let mut s = on_general(summary);
        assert!(screen(&mut s, 100, 30).contains("nvim -p ($EDITOR)"));
    }

    #[test]
    fn leaving_with_a_typed_command_asks_and_save_writes_it() {
        let mut s = on_general(fixture_summary(Some("proj")));
        let km = keymaps();
        s.handle_key(key(KeyCode::Enter), &km);
        s.handle_key(key(KeyCode::End), &km);
        s.handle_key(key(KeyCode::Enter), &km);
        s.paste("hx");
        // Back from the sidebar (a click, or Ctrl+H then Enter).
        s.set_region(Region::Sidebar);
        assert_eq!(s.request(Leave::Back), SettingsAction::Stay);
        assert!(s.prompting(), "unsaved: the prompt asks");
        assert_eq!(s.handle_key(key(KeyCode::Char('s')), &km), SettingsAction::Save);
        let Some(SaveStart::Work(ticket, work)) = s.begin_save(Some("proj"), &writer()) else { panic!("the typed command saves") };
        let result = work();
        assert_eq!(result.as_ref().unwrap().as_ref().unwrap().editor.as_ref().and_then(shelbi_state::ToolChoice::command), Some("hx"));
        assert_eq!(s.saved(&ticket, result), SettingsAction::Leave);
        assert_eq!(s.form().editor(), Some("hx"));
    }

    #[test]
    fn a_config_that_doesnt_read_offers_no_controls_and_keeps_the_file() {
        let mut summary = fixture_summary(Some("proj"));
        summary.global.config = FileState::Invalid {
            path: PathBuf::from("/h/.shelbi/config.yaml"),
            error: "did not find expected key at line 2".into(),
        };
        summary.global.preferences = Err("did not find expected key at line 2".into());
        let mut s = on_general(summary);
        assert_eq!(s.take_theme(), None, "nothing to apply from a file that doesn't read");
        let labels: Vec<String> = s.actions().into_iter().map(|a| a.label).collect();
        assert_eq!(labels, ["Edit config.yaml", "Edit Project Settings", "Edit Zen Mode", "About Shelbi"]);
        let text = screen(&mut s, 100, 30);
        assert!(text.contains("config.yaml doesn't read: did not find expected key"), "{text}");
        assert_eq!(
            s.handle_key(key(KeyCode::Enter), &keymaps()),
            SettingsAction::EditFile(PathBuf::from("/h/.shelbi/config.yaml"))
        );
    }

    #[test]
    fn general_is_readable_in_light_while_typing() {
        crate::theme::with_appearance(shelbi_app::theme::Appearance::Light, || {
            let mut summary = fixture_summary(Some("proj"));
            summary.global.preferences = Ok(general::Preferences {
                theme: ClientTheme::roadster(ThemePreference::Light),
                editor: Some("code --wait".into()),
                ..general::Preferences::default()
            });
            let mut s = on_general(summary);
            let km = keymaps();
            s.handle_key(key(KeyCode::Down), &km);
            s.handle_key(key(KeyCode::Down), &km);
            s.handle_key(key(KeyCode::Enter), &km);
            let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 40)).unwrap();
            term.draw(|f| {
                let chrome = Chrome { project_label: "proj", status: None, keymaps: &km, style: DisplayStyle::Mac, has_project: true, pointer: None };
                s.render(f, Rect::new(0, 0, 28, 40), Rect::new(28, 0, 72, 40), &chrome);
            })
            .unwrap();
            crate::theme::assert_light_readable("settings-general-typing", term.backend().buffer());
        });
    }

    /// The Terminal page's rows at `width`, as drawn text and their spans.
    fn terminal_page(width: usize) -> Vec<Line<'static>> {
        terminal_rows(width).into_iter().map(|r| r.line).collect()
    }

    #[test]
    fn terminal_explains_what_the_host_owns_and_offers_no_controls() {
        let mut s = SettingsShell::default();
        s.open(None);
        assert_eq!(s.handle_key(key(KeyCode::Char('4')), &keymaps()), SettingsAction::Load);
        assert_eq!(s.page(), SettingsPage::Terminal);
        assert!(s.actions().is_empty(), "nothing on it acts");
        let text = screen(&mut s, 110, 50);
        for want in ["Terminal", "owns how sessions look", "window opacity and blur", "never changes your terminal's colors", "ANSI colors", "Regular", "Bold", "Magenta", "Preview", "Claude Code", "They don't apply here"] {
            assert!(text.contains(want), "{want:?}:\n{text}");
        }
        // No controls for the host's settings.
        for absent in ["Font", "Opacity", "Blur", "Option as Meta:", "Install"] {
            assert!(!text.contains(absent), "{absent:?} is the host's:\n{text}");
        }
    }

    #[test]
    fn the_swatches_paint_the_terminal_s_own_sixteen_colors() {
        let rows = terminal_page(80);
        let backgrounds = |label: &str| -> Vec<Color> {
            let line = rows
                .iter()
                .find(|l| l.spans.first().is_some_and(|s| s.content.starts_with(label)))
                .unwrap_or_else(|| panic!("{label}"));
            line.spans.iter().filter_map(|s| s.style.bg).filter(|c| *c != Color::Reset).collect()
        };
        // Each color's row: its regular swatch, then its bold one.
        let names = ["Black", "Red", "Green", "Yellow", "Blue", "Magenta", "Cyan", "White"];
        let pairs: Vec<Vec<Color>> = names.iter().map(|n| backgrounds(n)).collect();
        let regular: Vec<Color> = pairs.iter().map(|p| p[0]).collect();
        let bold: Vec<Color> = pairs.iter().map(|p| p[1]).collect();
        assert_eq!(regular, [Color::Black, Color::Red, Color::Green, Color::Yellow, Color::Blue, Color::Magenta, Color::Cyan, Color::Gray]);
        assert_eq!(
            bold,
            [Color::DarkGray, Color::LightRed, Color::LightGreen, Color::LightYellow, Color::LightBlue, Color::LightMagenta, Color::LightCyan, Color::White]
        );
    }

    #[test]
    fn the_preview_draws_through_the_session_cell_mapping() {
        let lines = preview_lines(80);
        assert_eq!(lines.len(), terminal_preview::SHORT_ROWS as usize);
        let fg_of = |needle: &str| -> Option<Color> {
            lines.iter().find_map(|l| l.spans.iter().find(|s| s.content.contains(needle)).and_then(|s| s.style.fg))
        };
        assert_eq!(fg_of("▐▛"), Some(Color::LightRed), "the mascot is bright red");
        assert_eq!(fg_of("(crates/"), Some(Color::Cyan));
        assert_eq!(fg_of("(cargo test"), Some(Color::Yellow));
        assert_eq!(fg_of("187 -"), Some(Color::Red));
        assert_eq!(fg_of("187 +"), Some(Color::Green));
        assert_eq!(fg_of("⏵⏵"), Some(Color::LightMagenta));
        let text: Vec<String> = lines.iter().map(|l| l.spans.iter().map(|s| s.content.as_ref()).collect()).collect();
        assert!(text.last().unwrap().starts_with("? for shortcuts"), "{text:#?}");
    }

    #[test]
    fn the_terminal_page_fits_narrow_widths() {
        for width in [60, 40, 24, 12, 3, 1] {
            let rows = terminal_page(width);
            // Text wraps (a heading clips); the swatches and the preview are
            // sized to the page.
            let swatches = rows.iter().filter(|l| l.spans.iter().any(|s| s.style.bg.is_some_and(|c| c != Color::Reset)));
            for line in swatches.chain(preview_lines(width).iter()) {
                assert!(line.width() <= width, "{width}: {:?} is {} wide", line, line.width());
            }
            // Each color still shows, narrower.
            let painted = rows.iter().flat_map(|l| &l.spans).filter(|s| s.style.bg.is_some_and(|c| c != Color::Reset)).count();
            assert_eq!(painted, 16, "{width}: sixteen swatches");
        }
        let mut s = SettingsShell::default();
        s.open(None);
        s.handle_key(key(KeyCode::Char('3')), &keymaps());
        for (w, h) in [(40, 12), (30, 8), (12, 4)] {
            screen(&mut s, w.max(29), h);
        }
    }

    fn heading_text(lines: &[HeadingLine]) -> Vec<String> {
        lines.iter().map(|h| h.line.spans.iter().map(|s| s.content.as_ref()).collect::<String>()).collect()
    }

    #[test]
    fn a_section_heading_sets_its_buttons_beside_its_text_or_under_it() {
        let buttons = [Button::secondary("Edit YAML"), Button::secondary("New status")];
        let wide = section_heading("Statuses", Some("Work transitions through statuses in workflows."), &buttons, 100);
        let text = heading_text(&wide);
        assert!(text[0].starts_with("Statuses") && text[0].trim_end().ends_with('▄'), "{text:#?}");
        assert!(text[1].ends_with("  Edit YAML     New status  "), "{text:#?}");
        // Each button's three rows are its click target, at the right edge.
        assert_eq!(wide[1].targets, vec![(72, 13, 0), (86, 14, 1)]);
        let narrow = section_heading("Statuses", Some("Work transitions through statuses in workflows."), &buttons, 30);
        let text = heading_text(&narrow);
        assert_eq!(text[0], "Statuses");
        assert!(narrow.iter().filter(|h| !h.targets.is_empty()).count() >= 3, "the buttons under it: {text:#?}");
    }

    #[test]
    fn fields_share_a_row_when_they_fit_and_stack_when_they_dont() {
        let fields = |w: usize| {
            let mut rows = Vec::new();
            let f = |label, action, width| RowField { label, textbox: Textbox::new("x"), focused: false, disabled: false, action: Some(action), width };
            fields_row(&mut rows, &[f("Name", 0, 24), f("Description", 1, 0), f("Initial status", 2, 24)], w);
            rows
        };
        let wide = fields(120);
        assert_eq!(wide.len(), 4, "a label row and one box");
        let labels: String = wide[0].line.spans.iter().map(|s| s.content.as_ref()).collect();
        assert!(labels.starts_with("Name") && labels.contains("Description") && labels.trim_end().ends_with("Initial status"), "{labels}");
        assert_eq!(wide[1].targets.iter().map(|t| (t.0, t.1)).collect::<Vec<_>>(), vec![(0, 24), (26, 68), (96, 24)]);
        // Narrow: label over box, each, a blank between.
        let narrow = fields(60);
        assert_eq!(narrow.len(), 3 * 4 + 2);
    }

    #[test]
    fn a_dialog_is_the_palettes_panel_and_keeps_its_buttons_when_narrow() {
        for width in [80u16, 30] {
            let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(width, 24)).unwrap();
            let mut hits = Vec::new();
            term.draw(|f| {
                let buttons = [(Button::secondary("Cancel"), 1), (Button::danger("Remove workspace").focused(true), 0)];
                let body = [("Shelbi stops alpha's session.".to_string(), Style::default())];
                hits = render_dialog(f, f.area(), 56, "Remove alpha?", &body, &buttons, "Tab switch");
            })
            .unwrap();
            let buf = term.backend().buffer();
            assert_eq!(hits.len(), 2, "{width}: both buttons answer");
            // The muted border and the panel's fill, as the palette's.
            let (bx, by) = (0..24u16)
                .flat_map(|y| (0..width).map(move |x| (x, y)))
                .find(|&(x, y)| buf[(x, y)].symbol() == "┌")
                .expect("a border");
            let (ex, ey) = (0..24u16)
                .flat_map(|y| (0..width).map(move |x| (x, y)))
                .find(|&(x, y)| buf[(x, y)].symbol() == "┘")
                .expect("its bottom corner");
            let rect = Rect::new(bx, by, ex + 1 - bx, ey + 1 - by);
            crate::overlay::assert_dialog_border(buf, rect).unwrap_or_else(|e| panic!("{width}: {e}"));
            assert_eq!(buf[(bx + 2, by + 1)].bg, palette().search);
            let (r, i) = hits.iter().find(|(_, i)| *i == 0).unwrap();
            assert_eq!(*i, 0);
            assert_eq!(buf[(r.x + 1, r.y + 1)].bg, palette().button_danger_focus, "{width}: the focused Danger button");
        }
    }

    #[test]
    fn renders_without_panicking_at_tiny_sizes() {
        let mut s = SettingsShell::default();
        let t = s.begin_load(Some("proj"), false).unwrap();
        s.loaded(&t, Ok(fixture_summary(Some("proj"))));
        s.test_edits = Some(Ok(()));
        s.request(Leave::Back);
        let km = keymaps();
        for (w, h) in [(1, 1), (10, 3), (24, 5), (40, 8), (80, 24)] {
            let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(w, h)).unwrap();
            term.draw(|f| {
                let area = f.area();
                let side = Rect { width: area.width / 3, ..area };
                let main = Rect { x: side.right(), width: area.width - side.width, ..area };
                let chrome = Chrome {
                    project_label: "Proj",
                    status: Some("status"),
                    keymaps: &km,
                    style: DisplayStyle::Mac,
                    has_project: true,
                    pointer: None,
                };
                s.render(f, side, main, &chrome);
            })
            .unwrap();
        }
    }
}
