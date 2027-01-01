//! The settings view: the desktop's own preferences plus the shared theme,
//! one page at a time (`dt-settings-sections`): General (the tools, the CLI,
//! notifications), Appearance (Display, the theme, the App icon),
//! Keybindings (`keys.yaml`) and Terminal (the font, its size, the Option
//! key). The settings sidebar picks the page ([`super::settings_nav`]); the
//! view routes to it. General, Appearance and Terminal draw from their own
//! modules (`settings_general.rs`, `settings_appearance.rs`,
//! `settings_terminal.rs`) over the state this view keeps; every other page
//! is a view of its own.
//!
//! Stored in `~/.shelbi/config.yaml` through `shelbi_state::user_config`:
//!
//! - `desktop.terminal_font_family` / `desktop.terminal_font_size`: the
//!   terminals' font, chosen from a picker of the bundled and installed
//!   monospaced fonts ([`FontPicker`]) and a size stepper (8 to 32 points),
//!   `desktop.option_as_meta`: which Option keys are Meta in terminals, and
//!   `desktop.terminal_scrollbar`: when their scrollbar shows (Automatic
//!   follows macOS's "Show scroll bars"; When scrolling; Always).
//!   The terminal element applies them at once through its
//!   `TerminalSettings` global, which a change sets at once (before the
//!   write), and which the view follows, so a size changed elsewhere shows
//!   here too;
//! - `desktop.theme` / `desktop.appearance`, the desktop's own theme (the
//!   TUI has its own, `tui:`): the Theme control (Auto / Dark / Light)
//!   picks Roadster in that appearance. Any other theme the file names is
//!   kept as written until the control is used;
//! - `desktop.cli_path`: the `shelbi` CLI override the platform bootstrap
//!   reads, chosen with Browse and cleared with Reset. Its field is
//!   read-only: it shows the override, or with none the CLI discovery found
//!   at launch ([`crate::app::automatic_cli`]), which is never written.
//!
//! - `desktop.contrast`: how far apart the surfaces and their text sit, a
//!   slider atop Appearance's Display (0 to 100%, 0 not written). It
//!   applies to every open window as it moves ([`crate::theme::contrast`]) and is saved when
//!   it is let go.
//! - `desktop.window_opacity` / `desktop.window_blur`: the windows'
//!   translucency, two sliders under Contrast. A slider applies to every open
//!   window as it moves ([`crate::theme::window`]) and is saved when it is
//!   let go; Reduce Transparency forces the windows opaque and disables them.
//! - `desktop.app_icon`: the app's icon, Command Grille (the default),
//!   Retro, Racing S or Retro Racing S, picked from a tile of each under
//!   Theme. A pick shows in the Dock at once ([`crate::app_icon`]), and in About, and is saved;
//!   unset stays unset until one is picked.
//! - `desktop.notifications`: which system notifications the app posts.
//! - `desktop.restore_session`: whether a launch brings back the previous
//!   session (`restore-session`): General's Startup switch, on unless the
//!   file says `false`. It takes effect at the next launch.
//! - `editor:` / `diff_tool:`, shared with the TUI: what Edit in … and
//!   View Diff open, each picked from a Select ([`ToolSelect`]) over the
//!   shared model ([`GeneralForm`]): the default, the installed CLI tools and
//!   apps (detected off the UI thread), the current setting, Browse… (a
//!   native open panel in `/Applications`, the portal's file chooser in
//!   `/usr/bin` on Linux) and Other command… (a typed
//!   command line, saved on Return). A pick saves only its key at once,
//!   shown pending until the write lands; a failed write puts the picker
//!   back and says why. The window then refreshes what the Workspace and
//!   Review panels say ([`SettingsEvent::ToolsChanged`]).
//! - `desktop.terminal_colors`: the ANSI colors the user changed, regular
//!   and bold for each of the eight, typed as hex. A valid color applies to
//!   every terminal at once (through the same `TerminalSettings` global) and
//!   is saved; a color equal to the theme's isn't written, and Reset clears
//!   them all. Text that isn't a color marks its field and isn't saved.
//!   Above the controls, held under the header while the page scrolls, a
//!   read-only terminal draws a Claude Code session
//!   ([`super::terminal_preview`]) with the font, size and colors as they
//!   are now.
//!
//! The Keybindings page is its own view ([`KeybindingsPage`]): the editor
//! for `keys.yaml`, the key bindings both clients share. So is the project's
//! Workflows page ([`WorkflowsPage`]): its workflows and status catalog,
//! saved through `shelbi_state::workflow_config`. A workflow opened from it
//! shows in its editor ([`WorkflowEditor`]), which takes the whole view (the
//! window hides the settings sidebar while it shows) until it closes back
//! onto the page. The Agents page ([`AgentsPage`]) lists the project's
//! agents and edits their shared instructions, through
//! `shelbi_state::agents_config`; an agent opened from it shows in its
//! details editor ([`AgentEditor`]), which takes the whole view the same
//! way. The Workspaces page ([`WorkspacesPage`]) lists the project's
//! workspace pool and its machines; what its buttons ask for goes to the
//! window ([`SettingsEvent::OpenPoolForm`]), which opens the workspace
//! dialogs itself (`super::workspace_dialog`) and hands Add machine and
//! Configure back here ([`SettingsView::open_pool_form`]). Those open the
//! machine form ([`MachineFormView`]), a dialog the window draws over
//! everything ([`SettingsView::machine_form`]); a save rereads the page,
//! whose change refreshes the window.
//!
//! The rows are the Figma form components (`elements::controls`).
//!
//! Saves go through [`shelbi_state::update_user_config`], which keeps every
//! key this view doesn't own (the zen chord, the review editor, a newer
//! client's settings). Every read and write runs on the background executor.

use shelbi_app::source::ProjectHandle;
use std::path::{Path, PathBuf};
use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Instant;

use gpui::{
    div, prelude::*, App, Context, Entity, EventEmitter, FocusHandle, Focusable, Image,
    PathPromptOptions, ScrollHandle, SharedString, Subscription, Window,
};
use gpui_kit::component::input::{InputEvent, InputState};
use shelbi_app::settings::general::{Change, GeneralForm, PickerEntry, Preferences, SaveStatus, ToolSetting};
use shelbi_app::settings::tailscale::{Reading, Watch};
use shelbi_app::settings::theme_gallery::{self, Arrow, CardId, Gallery};
use shelbi_app::theme::{Appearance, ClientTheme};
use shelbi_state::{
    AppIcon, DesktopConfig, DesktopNotifications, OptionAsMeta, TerminalScrollbar, ThemeClient, ThemePreference,
    ThemeSetting, UserConfig,
};
use shelbi_term::render::Rgb as TermRgb;

use super::agent_editor::{AgentEditor, AgentEditorEvent};
use super::agents::{AgentsEvent, AgentsPage};
use super::font_picker::{FontPicker, FontPickerEvent};
use super::keybindings::{KeybindingsEvent, KeybindingsPage};
use super::machine_form::{self, MachineFormEvent, MachineFormView};
use super::machine_form_state;
use super::navigation::{NavigationEvent, NavigationPage};
use super::orchestrator::OrchestratorPage;
use super::issues_settings::IssuesSettingsPage;
use super::changelog_storage::ChangelogSettingsPage;
use super::settings_phones::PhonesSettings;
use super::docs_settings::DocsSettingsPage;
use super::properties::PropertiesPage;
use super::settings_nav::SettingsPage;
use super::settings_ui::SaveIndicator;
use super::terminal_preview;
use super::tool_select::{self, AppIcons, ToolSelect, ToolSelectEvent};
use super::workflow_editor::{EditorEvent, WorkflowEditor};
use super::workflows::{WorkflowsEvent, WorkflowsPage};
use shelbi_app::settings::workspace_form::Outcome;
use super::workspaces::{WorkspacesEvent, WorkspacesPage};
use shelbi_app::settings::workspaces::Intent;
use crate::app_icon::{self, AppIconSetting};
use crate::elements::controls::{Slider, SliderEvent};
use crate::elements::select::{Search, Select, SelectEvent, SelectGroup, SelectOption};
use crate::elements::terminal::colors::{self, AnsiOverrides};
use crate::elements::terminal::metrics::{DEFAULT_FONT_SIZE, PRIMARY_FAMILY};
use crate::elements::terminal::settings::{FONT_SIZE_RANGE, ZOOM_RANGE};
use crate::elements::terminal::{scrollbar, TerminalPane, TerminalSettings};
use crate::theme::motion::{SharedTrack, SlideTrack};
use crate::theme::style::{Type, Typography};
use crate::theme::window::{self as translucency, Translucency, WindowLook, BLUR_RANGE, OPACITY_RANGE};
use crate::theme::contrast::{self, CONTRAST_RANGE};
use crate::theme::Theme;

// Each page with its own render code: the view routes to it.
#[path = "settings_focus.rs"]
mod focus;
#[path = "settings_general.rs"]
mod general;
#[path = "settings_tailscale_ssh.rs"]
mod tailscale_ssh;
#[path = "settings_sims.rs"]
mod sims;
#[path = "settings_appearance.rs"]
mod appearance;
#[cfg(test)]
pub use appearance::{theme_card_selector, theme_section_selector, THEME_CARD_GAP, THEME_CARD_PAD, THEME_CARD_W, THEME_PREVIEW_H, THEME_WELL_H};
#[path = "settings_terminal.rs"]
mod terminal;

// Tests reach these by their old paths.
#[cfg(test)]
pub use appearance::blur_help;
#[cfg(test)]
pub use general::cli_path_warning;
#[cfg(test)]
pub use general::{RESTORE_SESSION_ID, RESTORE_SESSION_LABEL};
#[cfg(test)]
pub use terminal::PREVIEW_H as TERMINAL_PREVIEW_H;

/// The terminal font size a fresh install uses, in whole points.
const DEFAULT_SIZE: u16 = DEFAULT_FONT_SIZE as u16;

/// The Terminal preview's inset inside its border: the cards' 16, so the
/// 240pt preview keeps room for the session's banner and its colors.
pub(crate) const PREVIEW_INSET: f32 = 16.0;

/// How the app looks for Tailscale (blocking). Unset, it's the real one, and
/// nothing at all under test or in a visual check.
#[derive(Clone)]
pub struct TailscaleReader(pub Arc<dyn Fn() -> Option<Reading> + Send + Sync>);

impl gpui::Global for TailscaleReader {}

impl TailscaleReader {
    fn get(cx: &App) -> Option<TailscaleReader> {
        cx.try_global::<TailscaleReader>()
            .cloned()
            .or_else(|| {
                if cfg!(any(test, feature = "visual-check")) {
                    return None;
                }
                let actions = crate::platform::launch::ssh_actions(cx);
                Some(TailscaleReader(Arc::new(move || {
                    shelbi_app::settings::tailscale::read(&|host, name| actions.busy(host, name))
                })))
            })
    }
}

/// How often an open Settings asks whether a look for Tailscale is due
/// ([`Watch`] says when).
const TAILSCALE_TICK: std::time::Duration = std::time::Duration::from_secs(1);

/// The values the view edits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettingsValues {
    /// The terminal font family (Source Code Pro unless set).
    pub font_family: String,
    /// The terminal font size in points: within [`ZOOM_RANGE`] when set
    /// here, anywhere in [`FONT_SIZE_RANGE`] when `config.yaml` says so.
    pub font_size: u16,
    pub cli_path: String,
    /// The desktop's theme keys (`desktop.theme` / `desktop.appearance`), as
    /// read: kept as written, so a save of another setting doesn't move them.
    pub theme: ThemeSetting,
    pub option_as_meta: OptionAsMeta,
    /// When the terminals' scrollbar shows.
    pub scrollbar: TerminalScrollbar,
    pub notifications: Switches,
    /// The ANSI colors the user changed (`None` keeps the theme's).
    pub ansi: AnsiOverrides,
    /// The windows' opacity and blur.
    pub translucency: Translucency,
    /// The contrast setting, in percent.
    pub contrast: u8,
    /// The app icon picked (`None` until one is: Command Grille, unwritten).
    pub app_icon: Option<AppIcon>,
    /// Whether a launch restores the previous session.
    pub restore_session: bool,
}

/// The notification switches, as the form shows them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Switches {
    pub workspace_blocked: bool,
    pub review_ready: bool,
    pub orchestrator_waiting: bool,
}

impl Default for Switches {
    fn default() -> Self {
        Switches::from(&DesktopNotifications::default())
    }
}

impl From<&DesktopNotifications> for Switches {
    fn from(n: &DesktopNotifications) -> Self {
        Switches {
            workspace_blocked: n.workspace_blocked(),
            review_ready: n.review_ready(),
            orchestrator_waiting: n.orchestrator_waiting(),
        }
    }
}

/// One notification switch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Switch {
    WorkspaceBlocked,
    ReviewReady,
    OrchestratorWaiting,
}

impl Switches {
    fn get(&self, switch: Switch) -> bool {
        match switch {
            Switch::WorkspaceBlocked => self.workspace_blocked,
            Switch::ReviewReady => self.review_ready,
            Switch::OrchestratorWaiting => self.orchestrator_waiting,
        }
    }

    fn toggle(&mut self, switch: Switch) {
        let value = match switch {
            Switch::WorkspaceBlocked => &mut self.workspace_blocked,
            Switch::ReviewReady => &mut self.review_ready,
            Switch::OrchestratorWaiting => &mut self.orchestrator_waiting,
        };
        *value = !*value;
    }
}

impl Default for SettingsValues {
    fn default() -> Self {
        SettingsValues {
            font_family: PRIMARY_FAMILY.to_string(),
            font_size: DEFAULT_SIZE,
            cli_path: String::new(),
            theme: ThemeSetting::default(),
            option_as_meta: OptionAsMeta::default(),
            scrollbar: TerminalScrollbar::default(),
            notifications: Switches::default(),
            ansi: [None; 16],
            translucency: Translucency::default(),
            contrast: 0,
            app_icon: None,
            restore_session: true,
        }
    }
}

/// `size` kept within [`ZOOM_RANGE`] (the stepper's range, and ⌘+ / ⌘−'s).
pub fn clamp_size(size: i32) -> u16 {
    size.clamp(*ZOOM_RANGE.start() as i32, *ZOOM_RANGE.end() as i32) as u16
}

/// The size one stepper step (`delta` points) moves `size` to, or `None`
/// when it can't move that way: at a range end, or from a hand-set size
/// outside the range that the step would only move further away from (the
/// same rule as ⌘+ / ⌘−).
pub fn step_size(size: u16, delta: i32) -> Option<u16> {
    let next = clamp_size(size as i32 + delta);
    let moved = if delta > 0 { next > size } else { next < size };
    moved.then_some(next)
}

impl SettingsValues {
    /// The values a config shows: the terminal font as the terminals use it
    /// (a blank family is Source Code Pro).
    pub fn from_config(cfg: &UserConfig) -> SettingsValues {
        let terminal = TerminalSettings::from_config(&cfg.desktop);
        SettingsValues {
            font_family: terminal.font_family,
            font_size: terminal.font_size.round() as u16,
            cli_path: cfg
                .desktop
                .cli_path
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_default(),
            theme: shelbi_app::theme::resolve::setting(cfg, ThemeClient::Desktop),
            option_as_meta: cfg.desktop.option_as_meta.unwrap_or_default(),
            scrollbar: terminal.scrollbar,
            notifications: Switches::from(&cfg.desktop.notifications),
            ansi: terminal.ansi,
            translucency: Translucency::from_config(&cfg.desktop),
            contrast: contrast::from_config(&cfg.desktop),
            app_icon: cfg.desktop.app_icon,
            restore_session: cfg.desktop.restores_session(),
        }
    }

    /// Write these values into `cfg`. A blank CLI path clears its key; the
    /// default font family and size aren't written (as Option's default
    /// isn't), nor are colors left to the theme, so `config.yaml` keeps only
    /// what was changed.
    pub fn apply(&self, cfg: &mut UserConfig) {
        let blank = |s: &str| {
            let s = s.trim();
            (!s.is_empty()).then(|| s.to_string())
        };
        let family = blank(&self.font_family).filter(|f| f != PRIMARY_FAMILY);
        let size = self.font_size.clamp(*FONT_SIZE_RANGE.start(), *FONT_SIZE_RANGE.end());
        let mut notifications = DesktopNotifications::default();
        let n = self.notifications;
        notifications.set(n.workspace_blocked, n.review_ready, n.orchestrator_waiting);
        cfg.desktop = DesktopConfig {
            theme: self.theme.theme.clone(),
            appearance: self.theme.appearance,
            light_theme: self.theme.light_theme.clone(),
            dark_theme: self.theme.dark_theme.clone(),
            cli_path: blank(&self.cli_path).map(PathBuf::from),
            terminal_font_family: family,
            terminal_font_size: (size != DEFAULT_SIZE).then_some(size),
            // Off is the default, so it isn't written.
            option_as_meta: (self.option_as_meta != OptionAsMeta::Off).then_some(self.option_as_meta),
            // Automatic is the default, so it isn't written either.
            terminal_scrollbar: (self.scrollbar != TerminalScrollbar::Auto).then_some(self.scrollbar),
            notifications,
            terminal_colors: colors::to_config(&self.ansi),
            window_opacity: None,
            window_blur: None,
            contrast: None,
            // Written once picked, whichever it is, so the choice outlives
            // a change of default.
            app_icon: self.app_icon,
            // On is the default, so only off is written.
            restore_session: (!self.restore_session).then_some(false),
        };
        self.translucency.apply(&mut cfg.desktop);
        contrast::apply(self.contrast, &mut cfg.desktop);
    }

    /// The mode saved (`None`: this machine's default).
    #[cfg(test)]
    pub fn mode(&self) -> Option<ThemePreference> {
        self.theme.appearance
    }
}

/// What the settings view tells its window.
#[derive(Debug, Clone)]
pub enum SettingsEvent {
    /// `config.yaml` was written.
    Saved,
    /// `keys.yaml` was written (the Keybindings page), giving these merged
    /// keymaps.
    KeysSaved(Box<shelbi_state::keymap::Keymaps>),
    /// A control on the page gave up the keys (Esc in an empty search): the
    /// page has them now.
    Leave,
    /// Open workflow `name`'s editor (Settings ▸ Workflows' edit button, a
    /// row's click, a workflow just created).
    EditWorkflow(String),
    /// The workflow or agent editor closed: the settings sidebar comes
    /// back, on the page the view now shows.
    EditorClosed,
    /// Open agent `name`'s details (Settings ▸ Agents' edit button, a row's
    /// click, an agent just created).
    EditAgent(String),
    /// Show `page`, as its row in the settings sidebar does (a link on
    /// another page).
    ShowPage(SettingsPage),
    /// Settings ▸ Workspaces asks for a workspace or machine form.
    OpenPoolForm(Intent),
    /// The project's workspaces or machines changed on disk (an edit
    /// landed): what the window shows from them should follow.
    PoolChanged,
    /// `editor:` or `diff_tool:` was saved: the Workspace and Review panels'
    /// Edit in … and View Diff should follow.
    ToolsChanged,
    /// Settings ▸ Navigation saved `nav:`: the sidebar's nav lists these
    /// views now.
    NavChanged(Vec<shelbi_core::NavView>),
    /// Settings ▸ General ▸ Simulators' Set Up Simulators…: the window opens
    /// the setup over itself.
    OpenSimSetup,
}

/// An open machine dialog.
struct OpenForm {
    view: Entity<MachineFormView>,
    /// What had the keyboard when it opened.
    restore: Option<gpui::FocusHandle>,
    /// Stops the form's running check when it closes, however it closes
    /// (Cancel, a save, a project switch dropping this view).
    stop: machine_form::CheckStop,
    _subscription: Subscription,
}

impl Drop for OpenForm {
    fn drop(&mut self) {
        self.stop.close();
    }
}

/// The settings view.
pub struct SettingsView {
    /// The window's project (its pages and editors read through its source).
    project: ProjectHandle,
    /// The page shown.
    page: SettingsPage,
    /// Where the keyboard is on it.
    focus: focus::PageFocus,
    /// The segmented controls, measured for their selection's slide.
    theme_track: SharedTrack,
    scrollbar_track: SharedTrack,
    font_family: Entity<FontPicker>,
    /// The terminal font size, and the field it is typed into.
    font_size: u16,
    font_size_input: Entity<InputState>,
    /// The `desktop.cli_path` override, blank when none is set.
    cli_path: String,
    /// The desktop's theme keys ([`SettingsValues::theme`]).
    theme: ThemeSetting,
    /// The Theme gallery's keyboard cursor and live preview, the key focus
    /// it takes, and its width as last laid out (its arrows' columns).
    gallery: Gallery,
    gallery_focus: FocusHandle,
    gallery_width: Rc<Cell<f32>>,
    /// The windows' translucency, and its two sliders.
    translucency: Translucency,
    opacity_slider: Entity<Slider>,
    blur_slider: Entity<Slider>,
    /// The contrast setting, and its slider.
    contrast: u8,
    contrast_slider: Entity<Slider>,
    /// The app icon picked (`None` shows Command Grille, the default).
    app_icon: Option<AppIcon>,
    option_as_meta: OptionAsMeta,
    scrollbar: TerminalScrollbar,
    notifications: Switches,
    /// The editor and diff tool settings (the shared model: the entries, the
    /// current choices, the save in flight), their pickers, the field an
    /// Other command… is typed in, and the apps' icons.
    tools: GeneralForm,
    editor_select: Entity<ToolSelect>,
    diff_select: Entity<ToolSelect>,
    /// The Default shell's picker (Windows only).
    shell_select: Entity<Select>,
    command_input: Entity<InputState>,
    app_icons: AppIcons,
    /// When to look for Tailscale, its switch's keys, the field the Shelbi
    /// tag is typed in, and the tag last put there.
    tailscale: Watch,
    tailscale_focus: FocusHandle,
    /// "Connect with Tailscale SSH": its table and dialog.
    ssh: tailscale_ssh::SshPart,
    tag_input: Entity<InputState>,
    tag_shown: String,
    /// The Simulators group: what was found, and its install, removal or
    /// save under way.
    sims: sims::SimsPart,
    /// The ANSI colors the user changed, the sixteen fields they are typed
    /// in (regular 0 to 7, then bold 8 to 15), and which of those hold text
    /// that isn't a color.
    ansi: AnsiOverrides,
    ansi_inputs: Vec<Entity<InputState>>,
    ansi_invalid: [bool; 16],
    /// The Terminal page's preview: a read-only terminal.
    preview: Entity<TerminalPane>,
    /// What the Terminal page keeps for itself (its Option key Select, the
    /// colors table, the header's save indicator and ⋯ menu).
    terminal: terminal::TerminalPage,
    /// A test's view saves here, never to `~/.shelbi`.
    #[cfg(test)]
    saved: UserConfig,
    /// A test's next tool save fails with this.
    #[cfg(test)]
    pub(crate) fail_tool_save: Option<String>,
    /// The Keybindings page.
    keybindings: Entity<KeybindingsPage>,
    /// The project's Workflows page.
    workflows: Entity<WorkflowsPage>,
    /// The workflow editor, while a workflow is open in it.
    editor: Option<(Entity<WorkflowEditor>, Subscription)>,
    /// The project's Agents page.
    agents: Entity<AgentsPage>,
    /// The agent details editor, while an agent is open in it.
    agent_editor: Option<(Entity<AgentEditor>, Subscription)>,
    /// The project's Workspaces page.
    workspaces: Entity<WorkspacesPage>,
    /// The project's Orchestrator page.
    orchestrator: Entity<OrchestratorPage>,
    /// The project's Navigation page.
    navigation: Entity<NavigationPage>,
    /// The project's Properties page.
    properties: Entity<PropertiesPage>,
    /// The project's Issues page.
    issues: Entity<IssuesSettingsPage>,
    /// The project's Documentation page.
    docs: Entity<DocsSettingsPage>,
    /// The project's Changelog page: where its changelog is stored.
    changelog: Entity<ChangelogSettingsPage>,
    /// Settings ▸ Phones: the phones paired for Shelbi Remote.
    phones: Entity<PhonesSettings>,
    /// The Add machine / Configure machine dialog while it's open, and what
    /// had the keyboard before it (it gets it back).
    machine_form: Option<OpenForm>,
    /// The page's scroll.
    scroll: ScrollHandle,
    /// False until the config has been read, so an early blur can't save
    /// blank values over it.
    loaded: bool,
    /// Where the last save stands (shared with the TUI's General page):
    /// General and Terminal (both `config.yaml`'s) show it in their
    /// header's save indicator, a failure as a callout.
    state: SaveStatus,
    /// General's and Terminal's header save indicator, following `state`.
    save_indicator: Entity<SaveIndicator>,
    /// The tool whose Browse… pick was refused: `state`'s failure shows on
    /// its row, not as a callout.
    refused: Option<ToolSetting>,
    /// The last tool change written, so a failed write's Retry repeats it.
    last_tool: Option<Change>,
    /// The notification switches' rows' keys, in [`Switch::index`] order.
    notify_focus: [FocusHandle; 3],
    /// Whether a launch restores the previous session, and its switch's key.
    restore_session: bool,
    restore_focus: FocusHandle,
    /// Whether General's header ⋯ menu is open, and where its button is.
    general_menu: bool,
    general_menu_anchor: crate::theme::style::Anchor,
    _subscriptions: Vec<Subscription>,
}

impl SettingsView {
    pub fn new(handle: &ProjectHandle, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let project = handle.name();
        let font_family = cx.new(|cx| FontPicker::new(PRIMARY_FAMILY.to_string(), window, cx));
        let font_size_input = cx.new(|cx| InputState::new(window, cx).default_value(size_text(DEFAULT_SIZE)));
        let defaults = cx.global::<Theme>().terminal.ansi;
        let ansi_inputs: Vec<_> = (0..16)
            .map(|slot| cx.new(|cx| InputState::new(window, cx).default_value(colors::hex(defaults[slot]))))
            .collect();
        let preview = cx.new(|cx| {
            let mut pane = TerminalPane::canned("Preview".into(), terminal_preview::stream, window, cx);
            // Its scrollbar runs down the bordered box's edge, over the inset.
            pane.set_scrollbar_padding(scrollbar::Padding {
                top: PREVIEW_INSET,
                right: PREVIEW_INSET,
                bottom: PREVIEW_INSET,
            });
            pane
        });
        let keybindings = cx.new(|cx| KeybindingsPage::new(project, window, cx));
        let workflows = cx.new(|cx| WorkflowsPage::new(handle, window, cx));
        let agents = cx.new(|cx| AgentsPage::new(handle, window, cx));
        let workspaces = cx.new(|cx| WorkspacesPage::new(handle, window, cx));
        let orchestrator = cx.new(|cx| OrchestratorPage::new(handle, window, cx));
        let navigation = cx.new(|cx| NavigationPage::new(handle, window, cx));
        let properties = cx.new(|cx| PropertiesPage::new(handle, window, cx));
        let issues = cx.new(|cx| IssuesSettingsPage::new(handle, window, cx));
        let docs = cx.new(|cx| DocsSettingsPage::new(handle, window, cx));
        let changelog = cx.new(|cx| ChangelogSettingsPage::new(handle, window, cx));
        let phones = cx.new(PhonesSettings::new);
        let range = |r: &std::ops::RangeInclusive<u8>| *r.start() as i32..=*r.end() as i32;
        let initial = Translucency::default();
        let opacity_slider = cx.new(|cx| {
            Slider::new("settings-window-opacity", initial.opacity.into(), range(&OPACITY_RANGE), (1, 10), "%", cx)
        });
        let blur_slider =
            cx.new(|cx| Slider::new("settings-window-blur", initial.blur.into(), range(&BLUR_RANGE), (1, 5), "", cx));
        let contrast_slider =
            cx.new(|cx| Slider::new("settings-contrast", 0, range(&CONTRAST_RANGE), (1, 10), "%", cx));
        let tools = GeneralForm::default();
        let editor_select = cx.new(|cx| ToolSelect::new(ToolSetting::Editor, tools.picker(ToolSetting::Editor), cx));
        let diff_select = cx.new(|cx| ToolSelect::new(ToolSetting::DiffTool, tools.picker(ToolSetting::DiffTool), cx));
        let shell_select = cx.new(|cx| {
            let mut s = Select::new(general::DEFAULT_SHELL_ID, cx);
            s.set_search(Search::Never, "", cx);
            s
        });
        let command_input = cx.new(|cx| InputState::new(window, cx));
        let tag_input =
            cx.new(|cx| InputState::new(window, cx).placeholder(shelbi_state::DEFAULT_TAILSCALE_TAG));
        let mut subscriptions = vec![
            cx.subscribe(&contrast_slider, |this, _, event: &SliderEvent, cx| this.slide_contrast(*event, cx)),
            cx.subscribe(&opacity_slider, |this, _, event: &SliderEvent, cx| {
                this.slide(|t, v| t.opacity = v, *event, cx)
            }),
            cx.subscribe(&blur_slider, |this, _, event: &SliderEvent, cx| {
                this.slide(|t, v| t.blur = v, *event, cx)
            }),
            // Reduce Transparency changed, or another window's sliders
            // moved: show it.
            cx.observe_global::<WindowLook>(|this, cx| this.follow_window_look(cx)),
            // Another window's settings picked an app icon: show it.
            cx.observe_global::<AppIconSetting>(|this, cx| this.follow_app_icon(cx)),
            cx.subscribe(&keybindings, |_, _, event: &KeybindingsEvent, cx| match event {
                KeybindingsEvent::Saved(keymaps) => cx.emit(SettingsEvent::KeysSaved(keymaps.clone())),
                KeybindingsEvent::Leave => cx.emit(SettingsEvent::Leave),
            }),
            cx.subscribe(&workflows, |_, _, event: &WorkflowsEvent, cx| match event {
                WorkflowsEvent::Edit(name) => cx.emit(SettingsEvent::EditWorkflow(name.clone())),
            }),
            cx.subscribe(&agents, |_, _, event: &AgentsEvent, cx| match event {
                AgentsEvent::Edit(name) => cx.emit(SettingsEvent::EditAgent(name.clone())),
                AgentsEvent::ShowWorkflows => cx.emit(SettingsEvent::ShowPage(SettingsPage::Workflows)),
            }),
            cx.subscribe(&workspaces, |_, _, event: &WorkspacesEvent, cx| match event {
                WorkspacesEvent::Open(intent) => cx.emit(SettingsEvent::OpenPoolForm(intent.clone())),
                WorkspacesEvent::Changed => cx.emit(SettingsEvent::PoolChanged),
                WorkspacesEvent::Leave => cx.emit(SettingsEvent::Leave),
                WorkspacesEvent::ShowGeneral => cx.emit(SettingsEvent::ShowPage(SettingsPage::General)),
            }),
            cx.subscribe(&navigation, |_, _, event: &NavigationEvent, cx| match event {
                NavigationEvent::Saved(views) => cx.emit(SettingsEvent::NavChanged(views.clone())),
            }),
            cx.subscribe_in(&font_size_input, window, |this, _, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::Blur | InputEvent::PressEnter { .. }) {
                    this.commit_size(window, cx);
                }
            }),
            cx.subscribe(&font_family, |this, _, event: &FontPickerEvent, cx| match event {
                FontPickerEvent::Picked(_) => this.save(cx),
            }),
            cx.subscribe_in(&editor_select, window, |this, _, event: &ToolSelectEvent, window, cx| match event {
                ToolSelectEvent::Picked(entry) => this.pick_tool(ToolSetting::Editor, entry, window, cx),
            }),
            cx.subscribe_in(&diff_select, window, |this, _, event: &ToolSelectEvent, window, cx| match event {
                ToolSelectEvent::Picked(entry) => this.pick_tool(ToolSetting::DiffTool, entry, window, cx),
            }),
            cx.subscribe(&shell_select, |this, _, event: &SelectEvent, cx| {
                if let SelectEvent::Picked(ix) = *event {
                    this.pick_shell(ix, cx);
                }
            }),
            cx.subscribe_in(&command_input, window, |this, _, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    this.commit_command(window, cx);
                }
            }),
            cx.subscribe_in(&tag_input, window, |this, _, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::Blur | InputEvent::PressEnter { .. }) {
                    this.commit_tag(window, cx);
                }
            }),
            // The terminal font changed elsewhere (⌘+ / ⌘−, another
            // window's settings): show it.
            cx.observe_global_in::<TerminalSettings>(window, |this, window, cx| {
                this.follow_terminal_settings(window, cx)
            }),
            // The appearance changed: the colors left to the theme are its
            // new ones. Or the contrast moved in another window: show it.
            cx.observe_global_in::<Theme>(window, |this, window, cx| {
                this.show_colors(window, cx);
                this.follow_contrast(cx);
            }),
        ];
        let (terminal_page, terminal_subscriptions) = terminal::TerminalPage::new(cx);
        subscriptions.extend(terminal_subscriptions);
        for (slot, input) in ansi_inputs.iter().enumerate() {
            subscriptions.push(cx.subscribe_in(input, window, move |this, _, event: &InputEvent, window, cx| {
                match event {
                    InputEvent::Change => this.color_edited(slot, cx),
                    InputEvent::Blur | InputEvent::PressEnter { .. } => this.color_committed(slot, window, cx),
                    _ => {}
                }
            }));
        }
        let mut view = SettingsView {
            project: handle.clone(),
            page: SettingsPage::default(),
            focus: focus::PageFocus::new(cx),
            font_family,
            font_size: DEFAULT_SIZE,
            font_size_input,
            cli_path: String::new(),
            theme: ThemeSetting::default(),
            gallery: Gallery::default(),
            gallery_focus: cx.focus_handle().tab_stop(true),
            gallery_width: Rc::new(Cell::new(0.0)),
            translucency: initial,
            opacity_slider,
            blur_slider,
            contrast: 0,
            contrast_slider,
            app_icon: None,
            option_as_meta: OptionAsMeta::Off,
            scrollbar: TerminalScrollbar::Auto,
            notifications: Switches::default(),
            tools,
            editor_select,
            diff_select,
            shell_select,
            command_input,
            app_icons: AppIcons::new(),
            tailscale: Watch::default(),
            tailscale_focus: cx.focus_handle().tab_stop(true),
            ssh: tailscale_ssh::SshPart::new(cx),
            tag_input,
            tag_shown: String::new(),
            sims: sims::SimsPart::default(),
            ansi: [None; 16],
            ansi_inputs,
            ansi_invalid: [false; 16],
            preview,
            terminal: terminal_page,
            #[cfg(test)]
            saved: UserConfig::default(),
            #[cfg(test)]
            fail_tool_save: None,
            keybindings,
            workflows,
            editor: None,
            agents,
            agent_editor: None,
            workspaces,
            orchestrator,
            navigation,
            properties,
            issues,
            docs,
            changelog,
            phones,
            machine_form: None,
            scroll: ScrollHandle::new(),
            loaded: false,
            theme_track: SlideTrack::shared(),
            scrollbar_track: SlideTrack::shared(),
            state: SaveStatus::Idle,
            save_indicator: cx.new(SaveIndicator::new),
            refused: None,
            last_tool: None,
            notify_focus: [cx.focus_handle().tab_stop(true), cx.focus_handle().tab_stop(true), cx.focus_handle().tab_stop(true)],
            restore_session: true,
            restore_focus: cx.focus_handle().tab_stop(true),
            general_menu: false,
            general_menu_anchor: Default::default(),
            _subscriptions: subscriptions,
        };
        view.follow_window_look(cx);
        // A preview still showing when Settings closes gives way to the
        // theme kept.
        cx.on_release(|this: &mut Self, cx| {
            if this.gallery.preview().is_some() {
                crate::theme::preview_setting(this.kept_theme(), cx);
            }
        })
        .detach();
        let blur = view.gallery_focus.clone();
        cx.on_blur(&blur, window, |this, _, cx| this.end_theme_preview(cx)).detach();
        // A test's window never reads the real `~/.shelbi`.
        if !cfg!(test) {
            view.load(window, cx);
        }
        view.watch_tailscale(cx);
        view.look_for_sims(cx);
        view
    }

    /// The page shown.
    pub fn page(&self) -> SettingsPage {
        self.page
    }

    /// Fill the form from `cfg` as reading `config.yaml` does (a test's
    /// view reads no disk), which lets it save.
    #[cfg(any(test, feature = "visual-check"))]
    pub fn load_config(&mut self, cfg: UserConfig, window: &mut Window, cx: &mut Context<Self>) {
        self.fill(&cfg, window, cx);
        #[cfg(test)]
        {
            self.saved = cfg;
        }
    }

    /// The config as a test's view last saved it.
    #[cfg(test)]
    pub fn saved(&self) -> &UserConfig {
        &self.saved
    }

    /// Type `text` into color field `slot` (0 to 7 regular, 8 to 15 bold)
    /// as the user would, then leave it.
    #[cfg(test)]
    pub fn type_color(&mut self, slot: usize, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.ansi_inputs[slot].update(cx, |s, cx| s.set_value(text.to_string(), window, cx));
        self.color_edited(slot, cx);
        self.color_committed(slot, window, cx);
    }

    /// The Terminal page's preview pane (tests, and `--visual-figma`'s
    /// settle, which reports its debounced resizes).
    #[cfg(any(test, feature = "visual-check"))]
    pub fn preview(&self) -> Entity<TerminalPane> {
        self.preview.clone()
    }

    /// Whether Reset has anything to undo.
    #[cfg(test)]
    pub fn can_reset(&self) -> bool {
        self.colors_customized()
    }

    /// A color field's text.
    #[cfg(test)]
    pub fn color_text(&self, slot: usize, cx: &App) -> String {
        self.ansi_inputs[slot].read(cx).value().to_string()
    }

    /// The Keybindings page's view.
    #[cfg(any(test, feature = "visual-check"))]
    pub(crate) fn keybindings(&self) -> Entity<KeybindingsPage> {
        self.keybindings.clone()
    }

    /// Open General's header ⋯ menu.
    #[cfg(feature = "visual-check")]
    pub(crate) fn offscreen_open_general_menu(&mut self, cx: &mut Context<Self>) {
        self.general_menu = true;
        cx.notify();
    }

    /// Scroll the page's own scroll (General's) by `dy` points down, within
    /// its range (a test bringing a row under the Theme gallery into view).
    #[cfg(test)]
    pub fn scroll_by(&mut self, dy: f32, cx: &mut Context<Self>) {
        let max = self.scroll.max_offset().y;
        let y = (self.scroll.offset().y - gpui::px(dy)).clamp(-max, gpui::px(0.0));
        self.scroll.set_offset(gpui::point(gpui::px(0.0), y));
        cx.notify();
    }

    /// Scroll the page to its end (the visual check's lower half, and a
    /// test reaching General's Notifications).
    #[cfg(any(test, feature = "visual-check"))]
    pub(crate) fn offscreen_scroll_to_end(&mut self, cx: &mut Context<Self>) {
        let max = self.scroll.max_offset();
        self.scroll.set_offset(gpui::point(gpui::px(0.0), -max.y));
        cx.notify();
    }

    /// The Workflows page's view.
    #[cfg(any(test, feature = "visual-check"))]
    pub(crate) fn workflows(&self) -> Entity<WorkflowsPage> {
        self.workflows.clone()
    }

    /// The Agents page's view.
    #[cfg(any(test, feature = "visual-check"))]
    pub(crate) fn agents(&self) -> Entity<AgentsPage> {
        self.agents.clone()
    }

    /// The Orchestrator page's view.
    #[cfg(any(test, feature = "visual-check"))]
    pub(crate) fn orchestrator(&self) -> Entity<OrchestratorPage> {
        self.orchestrator.clone()
    }

    /// The Navigation page's view.
    #[cfg(any(test, feature = "visual-check"))]
    pub(crate) fn navigation(&self) -> Entity<NavigationPage> {
        self.navigation.clone()
    }

    /// The shown project was renamed outside Settings: its Project page, if it
    /// has read the config, reads it again.
    pub(crate) fn project_renamed(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.properties.update(cx, |p, cx| p.refresh(window, cx));
    }

    /// The Properties page's view.
    #[cfg(any(test, feature = "visual-check"))]
    pub(crate) fn properties(&self) -> Entity<PropertiesPage> {
        self.properties.clone()
    }

    /// The Issues page's view.
    #[cfg(any(test, feature = "visual-check"))]
    pub(crate) fn issues(&self) -> Entity<IssuesSettingsPage> {
        self.issues.clone()
    }

    /// The Documentation page's view.
    #[cfg(any(test, feature = "visual-check"))]
    pub(crate) fn docs(&self) -> Entity<DocsSettingsPage> {
        self.docs.clone()
    }

    #[cfg(test)]
    pub(crate) fn phones(&self) -> Entity<PhonesSettings> {
        self.phones.clone()
    }

    #[cfg(test)]
    pub(crate) fn changelog(&self) -> Entity<ChangelogSettingsPage> {
        self.changelog.clone()
    }

    /// The Workspaces page's view.
    pub(crate) fn workspaces(&self) -> Entity<WorkspacesPage> {
        self.workspaces.clone()
    }

    /// Open the machine form `intent` asks for (Settings ▸ Workspaces' Add
    /// machine and Configure, through the window): Add machine's empty SSH
    /// draft, or Configure's over the machine as the page last read it. The
    /// window opens the workspace dialogs itself.
    pub fn open_pool_form(&mut self, intent: &Intent, window: &mut Window, cx: &mut Context<Self>) {
        let page = self.workspaces.read(cx).state();
        let project = page.project().to_string();
        let form = match intent {
            Intent::AddMachine => machine_form_state::add(&project),
            Intent::ConfigureMachine(name) => {
                let row = page.index().and_then(|i| i.machines.iter().find(|m| &m.name == name)).cloned();
                let Some(row) = row else {
                    // Gone since the page drew it: show the list as it is now.
                    self.workspaces.update(cx, |p, cx| {
                        p.state_mut().set_error(format!("Machine {name} isn’t declared any more."));
                        p.load(window, cx);
                    });
                    return;
                };
                // A far machine's directory isn't under this Mac's home.
                let home = if self.project.link.is_remote() {
                    None
                } else {
                    std::env::var_os("HOME").map(PathBuf::from)
                };
                machine_form_state::configure(&project, &row.config, row.workspaces, home.as_deref())
            }
            // The window's workspace dialog (`ShelbiWindow::open_pool_form`).
            Intent::NewWorkspace | Intent::EditWorkspace(_) | Intent::RemoveWorkspace(_) => return,
        };
        if self.machine_form.is_some() {
            return;
        }
        let restore = window.focused(cx);
        // A remote project's machines are saved and checked by the far hub.
        let engine = if self.project.link.is_remote() {
            machine_form::Engine::far(&self.project.link)
        } else {
            machine_form::Engine::current(cx)
        };
        let view = cx.new(|cx| MachineFormView::new(form, engine, window, cx));
        if matches!(intent, Intent::AddMachine) {
            let peers = crate::platform::launch::project_peers(self.project.source.clone(), cx);
            view.update(cx, |form, cx| form.offer_tailnet(peers, window, cx));
        }
        let sub = cx.subscribe_in(&view, window, |this, _, event: &MachineFormEvent, window, cx| {
            let saved = matches!(event, MachineFormEvent::Saved(_));
            this.close_machine_form(saved, window, cx);
        });
        let stop = view.read(cx).stopper();
        self.machine_form = Some(OpenForm {
            view,
            restore,
            stop,
            _subscription: sub,
        });
        cx.notify();
    }

    /// The machine dialog, while it's open: the window draws it over
    /// everything.
    pub fn machine_form(&self) -> Option<Entity<MachineFormView>> {
        self.machine_form.as_ref().map(|f| f.view.clone())
    }

    /// The dialog closed (Cancel, Esc, or a save that took): the keyboard
    /// goes back where it was, and after a save the page reads the config
    /// again, so its rows and (through [`SettingsEvent::PoolChanged`]) the
    /// window's sidebar and pickers follow.
    fn close_machine_form(&mut self, saved: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(form) = self.machine_form.take() else {
            return;
        };
        if saved {
            self.workspaces.update(cx, |p, cx| {
                p.note_saved(cx);
                p.load(window, cx);
            });
        }
        match form.restore.clone() {
            Some(handle) => window.focus(&handle, cx),
            None => cx.emit(SettingsEvent::Leave),
        }
        cx.notify();
    }

    /// A workspace dialog closed (`done`: what it changed): read the pool
    /// again after a change, and give the keyboard back to the control that
    /// opened it.
    pub fn pool_dialog_closed(&mut self, done: Option<&Outcome>, window: &mut Window, cx: &mut Context<Self>) {
        self.workspaces.update(cx, |p, cx| {
            // A test's page reads its throwaway home again only if it read it
            // before (never the real `~/.shelbi`).
            if done.is_some() && (!cfg!(test) || p.state().index().is_some()) {
                p.load(window, cx);
            }
            p.restore_focus(done, window, cx);
        });
    }

    /// Open workflow `name` in the editor, over the Workflows page's model
    /// as last loaded (a save checks the files haven't changed since).
    pub fn open_editor(&mut self, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        let config = self.workflows.read(cx).state().config().cloned();
        let project = self.project.clone();
        let editor = cx.new(|cx| WorkflowEditor::new(&project, name, config, window, cx));
        let sub = cx.subscribe_in(&editor, window, |this, _, event: &EditorEvent, window, cx| {
            this.close_editor(*event == EditorEvent::ManageStatuses, window, cx)
        });
        self.page = SettingsPage::Workflows;
        self.editor = Some((editor, sub));
        cx.notify();
    }

    /// Whether the machine dialog or a shortcut's capture has the keyboard.
    pub fn holds_keys(&self, cx: &App) -> bool {
        self.machine_form.is_some() || self.keybindings.read(cx).capturing()
    }

    /// Whether the workflow editor or the agent editor shows.
    pub fn editing(&self) -> bool {
        self.editor.is_some() || self.agent_editor.is_some()
    }

    /// The workflow editor, while it shows.
    #[cfg(any(test, feature = "visual-check"))]
    pub fn editor(&self) -> Option<Entity<WorkflowEditor>> {
        self.editor.as_ref().map(|(e, _)| e.clone())
    }

    /// The agent editor, while it shows.
    #[cfg(any(test, feature = "visual-check"))]
    pub fn agent_editor(&self) -> Option<Entity<AgentEditor>> {
        self.agent_editor.as_ref().map(|(e, _)| e.clone())
    }

    /// Esc while the window holds the keys: the open editor's Back.
    pub fn editor_back(&mut self, cx: &mut Context<Self>) {
        if let Some((editor, _)) = &self.editor {
            editor.update(cx, |e, cx| e.back(cx));
        } else if let Some((editor, _)) = &self.agent_editor {
            editor.update(cx, |e, cx| e.back(cx));
        }
    }

    /// Open agent `name` in the details editor, over the Agents page's
    /// model as last loaded (a save checks the files haven't changed since).
    pub fn open_agent_editor(&mut self, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        let config = self.agents.read(cx).state().config().cloned();
        let project = self.project.clone();
        let editor = cx.new(|cx| AgentEditor::new(&project, name, config, window, cx));
        let sub = cx.subscribe_in(&editor, window, |this, _, event: &AgentEditorEvent, window, cx| match event {
            AgentEditorEvent::Close => this.close_agent_editor(SettingsPage::Agents, window, cx),
            AgentEditorEvent::ShowWorkflows => this.close_agent_editor(SettingsPage::Workflows, window, cx),
            AgentEditorEvent::OpenWorkflow(workflow) => {
                // Straight into the workflow's editor; closing it returns to
                // the Workflows page.
                this.agent_editor = None;
                this.agents.update(cx, |p, _| p.reload_when_drawn());
                this.open_editor(workflow, window, cx);
            }
        });
        self.page = SettingsPage::Agents;
        self.agent_editor = Some((editor, sub));
        cx.notify();
    }

    /// Back onto `page` (Agents, or Workflows for the editor's Manage
    /// assignments link), its files re-read.
    fn close_agent_editor(&mut self, page: SettingsPage, window: &mut Window, cx: &mut Context<Self>) {
        self.agent_editor = None;
        self.page = page;
        // A test's page reads its throwaway home again only if it read it
        // before (never the real `~/.shelbi`).
        match page {
            SettingsPage::Workflows => self.workflows.update(cx, |p, cx| {
                if !cfg!(test) {
                    p.reload_when_drawn();
                } else if p.state().config().is_some() {
                    p.load(window, cx);
                }
            }),
            _ => self.agents.update(cx, |p, cx| {
                if !cfg!(test) {
                    p.reload_when_drawn();
                } else if p.state().config().is_some() {
                    p.load(window, cx);
                }
            }),
        }
        cx.emit(SettingsEvent::EditorClosed);
        cx.notify();
    }

    /// Back onto the Workflows page (its files re-read), at its Statuses
    /// for Manage project statuses.
    fn close_editor(&mut self, to_statuses: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.editor = None;
        self.page = SettingsPage::Workflows;
        self.workflows.update(cx, |p, cx| {
            // A test's page reads its throwaway home again only if it read
            // it before (never the real `~/.shelbi`).
            if !cfg!(test) {
                p.reload_when_drawn();
            } else if p.state().config().is_some() {
                p.load(window, cx);
            }
            p.forget_statuses_bounds();
            if to_statuses {
                p.scroll_to_statuses(cx);
            }
        });
        cx.emit(SettingsEvent::EditorClosed);
        cx.notify();
    }

    /// Show `page`.
    pub fn show_page(&mut self, page: SettingsPage, cx: &mut Context<Self>) {
        if self.page != page {
            // A theme previewed on General gives way to the one kept.
            self.end_theme_preview(cx);
            // A capture on a page out of sight would take its keys.
            self.keybindings.update(cx, |p, cx| p.cancel_capture(cx));
            // The files may have been edited by hand (Edit YAML) since.
            match page {
                SettingsPage::Workflows => self.workflows.update(cx, |p, _| p.reload_when_drawn()),
                SettingsPage::Agents => self.agents.update(cx, |p, _| p.reload_when_drawn()),
                SettingsPage::Workspaces => self.workspaces.update(cx, |p, _| p.reload_when_drawn()),
                SettingsPage::Orchestrator => self.orchestrator.update(cx, |p, _| p.reload_when_drawn()),
                SettingsPage::Navigation => self.navigation.update(cx, |p, _| p.reload_when_drawn()),
                SettingsPage::Properties => self.properties.update(cx, |p, _| p.reload_when_drawn()),
                SettingsPage::Issues => self.issues.update(cx, |p, _| p.reload_when_drawn()),
                SettingsPage::Docs => self.docs.update(cx, |p, _| p.reload_when_drawn()),
                SettingsPage::Changelog => self.changelog.update(cx, |p, _| p.reload_when_drawn()),
                SettingsPage::Phones => self.phones.update(cx, |p, _| p.reload_when_drawn()),
                _ => {}
            }
            self.page = page;
            // These start from the top each time they show; the others keep
            // their place.
            if matches!(
                page,
                SettingsPage::Agents
                    | SettingsPage::Workspaces
                    | SettingsPage::Orchestrator
                    | SettingsPage::Navigation
                    | SettingsPage::Properties
            ) {
                self.page_scroll(cx).set_offset(gpui::Point::default());
            }
            self.look_for_tailscale(cx);
            if page == SettingsPage::General {
                self.look_for_sims(cx);
            }
            cx.notify();
        }
    }

    // --- Tailscale ---------------------------------------------------------

    /// Look for Tailscale while Settings is open, as [`Watch`] says.
    fn watch_tailscale(&mut self, cx: &mut Context<Self>) {
        if TailscaleReader::get(cx).is_none() {
            return;
        }
        cx.spawn(async move |this, cx| {
            while this.update(cx, |this, cx| this.look_for_tailscale(cx)).is_ok() {
                cx.background_executor().timer(TAILSCALE_TICK).await;
            }
        })
        .detach();
    }

    /// Look for Tailscale off the UI thread when a look is due and the page
    /// shown depends on it.
    fn look_for_tailscale(&mut self, cx: &mut Context<Self>) {
        let shown = matches!(self.page, SettingsPage::General | SettingsPage::Workspaces);
        let Some(reader) = TailscaleReader::get(cx).filter(|_| shown) else {
            return;
        };
        if !self.tailscale.begin(Instant::now()) {
            return;
        }
        let look = cx.background_executor().spawn(async move { (reader.0)() });
        cx.spawn(async move |this, cx| {
            let reading = look.await;
            this.update(cx, |this, cx| this.tailscale_read(reading, cx)).ok();
        })
        .detach();
    }

    /// Look now, whenever the next look was due.
    fn look_again(&mut self, cx: &mut Context<Self>) {
        self.tailscale.ask();
        self.look_for_tailscale(cx);
    }

    /// A look for Tailscale ended (`None`: it couldn't look).
    pub(crate) fn tailscale_read(&mut self, reading: Option<Reading>, cx: &mut Context<Self>) {
        self.tailscale.landed(Instant::now(), reading.as_ref());
        if let Some(reading) = reading {
            self.tools.set_found(reading.found);
            self.ssh.table.set_machines(reading.machines);
            self.follow_tailscale(cx);
        }
    }

    /// Settings ▸ Workspaces says where Tailscale's settings are while this
    /// computer uses it.
    fn follow_tailscale(&mut self, cx: &mut Context<Self>) {
        let in_use = self.tools.tailscale_in_use();
        self.workspaces.update(cx, |p, cx| p.set_tailscale(in_use, cx));
        cx.notify();
    }

    /// Flip "Use Tailscale for machine status" and save it.
    pub(crate) fn toggle_tailscale(&mut self, cx: &mut Context<Self>) {
        if let Some(change) = self.tools.toggle_tailscale() {
            self.write_tool(change, cx);
        }
    }

    /// Return in the Shelbi tag's field, or its focus moved on: save the tag
    /// when it changed. One Tailscale couldn't have stays, with why.
    fn commit_tag(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.tag_input.read(cx).value().to_string();
        if text == self.tag_shown || !self.tools.begin_edit_tag() {
            return;
        }
        if let Some(draft) = self.tools.draft_mut() {
            draft.clear();
            draft.paste(&text);
        }
        match self.tools.commit_edit() {
            Some(change) => {
                // As it's being saved, so a failed save has one to put back.
                self.show_tag(window, cx);
                self.write_tool(change, cx);
            }
            // The same tag, typed another way: show it as it's saved.
            None if self.tools.draft_error().is_none() => self.show_tag(window, cx),
            None => {}
        }
        cx.notify();
    }

    /// Esc in the Shelbi tag's field: the saved tag comes back.
    fn cancel_tag(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.tools.cancel_edit();
        self.show_tag(window, cx);
        self.tailscale_focus.focus(window, cx);
        cx.notify();
    }

    /// Show the tag in its field when it isn't the one put there last (read,
    /// saved, or put back by a failed save), and never over what's typed.
    fn follow_tag(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.tag_shown != self.tools.tailscale().tag() {
            self.show_tag(window, cx);
        }
    }

    fn show_tag(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.tag_shown = self.tools.tailscale().tag().to_string();
        let tag = self.tag_shown.clone();
        self.tag_input.update(cx, |s, cx| s.set_value(tag, window, cx));
    }

    /// The Shelbi tag's field (tests).
    #[cfg(test)]
    pub(crate) fn tag_input(&self) -> Entity<InputState> {
        self.tag_input.clone()
    }

    /// Flip a notification switch and save.
    fn toggle_switch(&mut self, switch: Switch, cx: &mut Context<Self>) {
        self.notifications.toggle(switch);
        self.save(cx);
        cx.notify();
    }

    /// Flip Restore previous session on launch and save: the next launch
    /// follows it.
    pub(crate) fn toggle_restore_session(&mut self, cx: &mut Context<Self>) {
        self.restore_session = !self.restore_session;
        self.save(cx);
        cx.notify();
    }

    /// Whether the Startup switch is on.
    #[cfg(test)]
    pub(crate) fn restores_session(&self) -> bool {
        self.restore_session
    }

    /// Read the config off the UI thread and fill the form, and find the
    /// installed editors and diff tools for the pickers.
    fn load(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let detect = cx
            .background_executor()
            .spawn(async { shelbi_state::tools::detected_tools() });
        cx.spawn(async move |this, cx| {
            let detected = detect.await;
            this.update(cx, |this, cx| this.set_detected_tools(detected, cx)).ok();
        })
        .detach();
        let read = cx
            .background_executor()
            .spawn(async { shelbi_state::load_user_config() });
        cx.spawn_in(window, async move |this, cx| {
            let cfg = read.await;
            this.update_in(cx, |this, window, cx| {
                match cfg {
                    Ok(cfg) => this.fill(&cfg, window, cx),
                    Err(e) => {
                        this.set_state(SaveStatus::Failed(format!("Couldn't read config.yaml: {e}")), cx);
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Fill the form from `cfg`, and let it save from now on.
    fn fill(&mut self, cfg: &UserConfig, window: &mut Window, cx: &mut Context<Self>) {
        let values = SettingsValues::from_config(cfg);
        self.font_family
            .update(cx, |p, cx| p.set_family(values.font_family, cx));
        self.show_size(values.font_size, window, cx);
        self.cli_path = values.cli_path;
        self.theme = values.theme;
        self.show_translucency(values.translucency, cx);
        // What config.yaml says is what the windows show.
        translucency::set(values.translucency, cx);
        self.show_contrast(values.contrast, cx);
        crate::theme::set_contrast(values.contrast, cx);
        self.app_icon = values.app_icon;
        app_icon::set(values.app_icon.unwrap_or_default(), cx);
        self.option_as_meta = values.option_as_meta;
        self.scrollbar = values.scrollbar;
        self.notifications = values.notifications;
        self.restore_session = values.restore_session;
        self.ansi = values.ansi;
        self.ansi_invalid = [false; 16];
        self.show_colors(window, cx);
        self.tools.load(Ok(Preferences::from_config(cfg)), std::env::var("EDITOR").ok());
        self.sync_tools(cx);
        self.follow_tailscale(cx);
        self.loaded = true;
    }

    fn values(&self, cx: &Context<Self>) -> SettingsValues {
        SettingsValues {
            font_family: self.font_family.read(cx).family().to_string(),
            font_size: self.font_size,
            cli_path: self.cli_path.clone(),
            theme: self.theme.clone(),
            option_as_meta: self.option_as_meta,
            scrollbar: self.scrollbar,
            notifications: self.notifications,
            ansi: self.ansi,
            translucency: self.translucency,
            contrast: self.contrast,
            app_icon: self.app_icon,
            restore_session: self.restore_session,
        }
    }

    /// Pick the app's icon: the Dock and About show it now, and it is saved.
    fn set_app_icon(&mut self, icon: AppIcon, cx: &mut Context<Self>) {
        self.app_icon = Some(icon);
        app_icon::set(icon, cx);
        self.save(cx);
        cx.notify();
    }

    /// The app icon changed (another window's pick): show it, once the
    /// config is read.
    fn follow_app_icon(&mut self, cx: &mut Context<Self>) {
        let current = app_icon::current(cx);
        if self.loaded && current != self.app_icon.unwrap_or_default() {
            self.app_icon = Some(current);
            cx.notify();
        }
    }

    /// The app icon the picker shows picked.
    #[cfg(test)]
    pub fn app_icon(&self) -> Option<AppIcon> {
        self.app_icon
    }

    /// The contrast slider moved: every window follows at once, and letting
    /// go saves it.
    fn slide_contrast(&mut self, event: SliderEvent, cx: &mut Context<Self>) {
        let (SliderEvent::Changed(v) | SliderEvent::Committed(v)) = event;
        let next = contrast::clamped(v);
        if next != self.contrast {
            self.contrast = next;
            crate::theme::set_contrast(next, cx);
            cx.notify();
        }
        if matches!(event, SliderEvent::Committed(_)) {
            self.save(cx);
        }
    }

    /// Show `value` on the contrast slider.
    fn show_contrast(&mut self, value: u8, cx: &mut Context<Self>) {
        self.contrast = value;
        self.contrast_slider.update(cx, |s, cx| s.set_value(value.into(), cx));
        cx.notify();
    }

    /// The theme changed: show its contrast (once the config is read), so a
    /// slider moved in another window shows here too.
    fn follow_contrast(&mut self, cx: &mut Context<Self>) {
        let current = cx.global::<Theme>().contrast();
        if self.loaded && current != self.contrast {
            self.show_contrast(current, cx);
        }
    }

    /// The contrast slider.
    #[cfg(test)]
    pub fn contrast_slider(&self) -> Entity<Slider> {
        self.contrast_slider.clone()
    }

    /// A slider moved (`set` writes its value into the setting): every
    /// window follows at once, and letting go saves it.
    fn slide(&mut self, set: fn(&mut Translucency, u8), event: SliderEvent, cx: &mut Context<Self>) {
        let (SliderEvent::Changed(v) | SliderEvent::Committed(v)) = event;
        let mut next = self.translucency;
        set(&mut next, v.clamp(0, u8::MAX as i32) as u8);
        let next = Translucency::clamped(next.opacity.into(), next.blur.into());
        if next != self.translucency {
            self.translucency = next;
            translucency::set(next, cx);
            cx.notify();
        }
        if matches!(event, SliderEvent::Committed(_)) {
            self.save(cx);
        }
    }

    /// Show `t` on the sliders.
    fn show_translucency(&mut self, t: Translucency, cx: &mut Context<Self>) {
        self.translucency = t;
        self.opacity_slider.update(cx, |s, cx| s.set_value(t.opacity.into(), cx));
        self.blur_slider.update(cx, |s, cx| s.set_value(t.blur.into(), cx));
        cx.notify();
    }

    /// The installed look changed: show its setting (once the config is
    /// read), and disable the sliders under Reduce Transparency, and the blur
    /// one while the compositor blurs nothing (Hyprland's global blur off).
    fn follow_window_look(&mut self, cx: &mut Context<Self>) {
        let look = WindowLook::current(cx);
        if self.loaded && look.setting != self.translucency {
            self.show_translucency(look.setting, cx);
        }
        let reduced = look.reduce_transparency;
        self.opacity_slider.update(cx, |s, cx| s.set_disabled(reduced, cx));
        self.blur_slider.update(cx, |s, cx| s.set_disabled(reduced || look.compositor_blur_off, cx));
        cx.notify();
    }

    /// The opacity slider.
    #[cfg(test)]
    pub fn opacity_slider(&self) -> Entity<Slider> {
        self.opacity_slider.clone()
    }

    /// The blur slider.
    #[cfg(test)]
    pub fn blur_slider(&self) -> Entity<Slider> {
        self.blur_slider.clone()
    }

    /// Show `size` in the size field (unless it is being typed into).
    fn show_size(&mut self, size: u16, window: &mut Window, cx: &mut Context<Self>) {
        self.font_size = size;
        let typing = self.font_size_input.read(cx).focus_handle(cx).is_focused(window);
        if !typing {
            self.font_size_input
                .update(cx, |s, cx| s.set_value(size_text(size), window, cx));
        }
        cx.notify();
    }

    /// Set the font size (clamped into the range) and save it.
    fn set_size(&mut self, size: i32, window: &mut Window, cx: &mut Context<Self>) {
        let size = clamp_size(size);
        self.font_size = size;
        self.font_size_input
            .update(cx, |s, cx| s.set_value(size_text(size), window, cx));
        self.save(cx);
        cx.notify();
    }

    /// Step the size by `delta` points, if it can move that way.
    fn step(&mut self, delta: i32, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(size) = step_size(self.font_size, delta) {
            self.set_size(size as i32, window, cx);
        }
    }

    /// Take the typed size (`15` or `15pt`): a new number is clamped into
    /// the range and saved, the current size (even a hand-set one outside
    /// the range) is left alone, and anything else puts the current size
    /// back, with its unit.
    fn commit_size(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let typed = parse_size(&self.font_size_input.read(cx).value());
        match typed {
            Some(size) if size != self.font_size as i32 && clamp_size(size) != self.font_size => {
                self.set_size(size, window, cx)
            }
            _ => {
                let size = self.font_size;
                self.font_size_input
                    .update(cx, |s, cx| s.set_value(size_text(size), window, cx));
            }
        }
    }

    /// The terminal settings changed: show their font and size.
    fn follow_terminal_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let settings = TerminalSettings::current(cx);
        let size = settings.font_size.round() as u16;
        if size != self.font_size {
            self.show_size(size, window, cx);
        }
        self.font_family
            .update(cx, |p, cx| p.set_family(settings.font_family, cx));
        if settings.ansi != self.ansi {
            self.ansi = settings.ansi;
            self.show_colors(window, cx);
        }
        if settings.scrollbar != self.scrollbar {
            self.scrollbar = settings.scrollbar;
            cx.notify();
        }
    }

    /// The theme's ANSI colors for the appearance now.
    fn default_colors(cx: &App) -> [TermRgb; 16] {
        cx.global::<Theme>().terminal.ansi
    }

    /// The color `slot` shows: the user's, else the theme's.
    fn color(&self, slot: usize, cx: &App) -> TermRgb {
        self.ansi[slot].unwrap_or(Self::default_colors(cx)[slot])
    }

    /// Whether any color differs from the theme's (what Reset undoes), or
    /// a field holds text that isn't a color.
    fn colors_customized(&self) -> bool {
        self.ansi.iter().any(Option::is_some) || self.ansi_invalid.contains(&true)
    }

    /// Show each color in its field, except one being typed in or holding
    /// text that isn't a color.
    fn show_colors(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        for slot in 0..16 {
            let input = self.ansi_inputs[slot].clone();
            let typing = input.read(cx).focus_handle(cx).is_focused(window);
            if typing || self.ansi_invalid[slot] {
                continue;
            }
            let text = colors::hex(self.color(slot, cx));
            if input.read(cx).value() != text.as_str() {
                input.update(cx, |s, cx| s.set_value(text, window, cx));
            }
        }
        cx.notify();
    }

    /// A color field's text changed: a color applies at once and is saved
    /// (unless it is the one already shown); anything else marks the field.
    fn color_edited(&mut self, slot: usize, cx: &mut Context<Self>) {
        let text = self.ansi_inputs[slot].read(cx).value().to_string();
        match colors::parse_hex(&text) {
            None => self.ansi_invalid[slot] = true,
            Some(color) => {
                self.ansi_invalid[slot] = false;
                // The theme's own color isn't the user's: it isn't written.
                let value = (color != Self::default_colors(cx)[slot]).then_some(color);
                if value != self.ansi[slot] {
                    self.ansi[slot] = value;
                    self.save(cx);
                }
            }
        }
        cx.notify();
    }

    /// Enter in, or focus out of, a color field: a color is written back
    /// the way the table shows them (`#E04F52`); text that isn't one stays,
    /// marked, for the user to fix.
    fn color_committed(&mut self, slot: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.ansi_invalid[slot] {
            return;
        }
        let text = colors::hex(self.color(slot, cx));
        self.ansi_inputs[slot].update(cx, |s, cx| s.set_value(text, window, cx));
    }

    /// Put every color back to the theme's and save.
    fn reset_colors(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.ansi = [None; 16];
        self.ansi_invalid = [false; 16];
        let defaults = Self::default_colors(cx);
        for (input, color) in self.ansi_inputs.clone().iter().zip(defaults) {
            input.update(cx, |s, cx| s.set_value(colors::hex(color), window, cx));
        }
        self.save(cx);
        cx.notify();
    }

    /// Apply the form to open terminals at once, then write it off the UI
    /// thread.
    fn save(&mut self, cx: &mut Context<Self>) {
        if !self.loaded {
            return;
        }
        let values = self.values(cx);
        let applied = {
            let mut cfg = UserConfig::default();
            values.apply(&mut cfg);
            TerminalSettings::from_config(&cfg.desktop)
        };
        // Open terminals pick up the font, its size, the Option key and the
        // colors now.
        TerminalSettings::set(applied, cx);
        #[cfg(test)]
        self.save_in_memory(values, cx);
        #[cfg(not(test))]
        self.write(values, cx);
    }

    /// Keep `values` as a test's saved config.
    #[cfg(test)]
    fn save_in_memory(&mut self, values: SettingsValues, cx: &mut Context<Self>) {
        values.apply(&mut self.saved);
        self.last_tool = None;
        self.set_state(SaveStatus::Saved, cx);
        cx.emit(SettingsEvent::Saved);
        cx.notify();
    }

    /// Where the last save stands now: the header's save indicator follows
    /// it, and a new state clears a Browse… refusal's row error.
    fn set_state(&mut self, state: SaveStatus, cx: &mut Context<Self>) {
        self.state = state;
        self.refused = None;
        self.save_indicator.update(cx, |i, cx| i.follow(&self.state, cx));
        cx.notify();
    }

    /// Retry on General's failure callout: read the config again when it
    /// wouldn't read (`unread`), else repeat the write that failed.
    pub(crate) fn retry_general(&mut self, unread: bool, window: &mut Window, cx: &mut Context<Self>) {
        if unread {
            self.set_state(SaveStatus::Idle, cx);
            self.load(window, cx);
            return;
        }
        match self.last_tool.take() {
            Some(change) => match self.tools.retry(change) {
                Some(change) => self.write_tool(change, cx),
                None => self.set_state(SaveStatus::Idle, cx),
            },
            None => self.save(cx),
        }
    }

    /// General's ⋯ ▸ Open config.yaml: the file in a text editor, off the UI
    /// thread; a failure shows as the page's callout.
    fn open_config(&mut self, cx: &mut Context<Self>) {
        cx.notify();
        if cfg!(test) {
            return;
        }
        let opened = cx.background_executor().spawn(async { general::open_config_yaml() });
        cx.spawn(async move |this, cx| {
            if let Err(e) = opened.await {
                this.update(cx, |this, cx| this.set_state(SaveStatus::Failed(e), cx)).ok();
            }
        })
        .detach();
    }

    /// Write `values` to `config.yaml` off the UI thread.
    #[cfg(not(test))]
    fn write(&mut self, values: SettingsValues, cx: &mut Context<Self>) {
        self.last_tool = None;
        self.set_state(SaveStatus::Saving, cx);
        let write = cx.background_executor().spawn(async move {
            shelbi_state::update_user_config(|cfg| values.apply(cfg))
                .map(|_| ())
                .map_err(|e| format!("Couldn't save config.yaml: {e}"))
        });
        cx.spawn(async move |this, cx| {
            let result = write.await;
            this.update(cx, |this, cx| {
                let state = match result {
                    Ok(()) => {
                        cx.emit(SettingsEvent::Saved);
                        SaveStatus::Saved
                    }
                    Err(e) => SaveStatus::Failed(e),
                };
                this.set_state(state, cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Whether Omarchy runs on this machine (the Omarchy mode is offered
    /// only there).
    fn omarchy_present(cx: &App) -> bool {
        cx.global::<Theme>().environment().omarchy.is_some()
    }

    /// The mode the switcher shows: the saved one, else this machine's
    /// default (Omarchy where it runs, Auto elsewhere).
    pub(crate) fn theme_mode(&self, cx: &App) -> ThemePreference {
        self.kept_theme().mode_or_default(Self::omarchy_present(cx))
    }

    /// Pick the mode `mode`: each mode keeps its own theme. It applies to
    /// the app now and is saved for next time, in the desktop's own keys
    /// (the TUI's are its own).
    pub(crate) fn set_mode(&mut self, mode: ThemePreference, window: &Window, cx: &mut Context<Self>) {
        if !self.loaded {
            return;
        }
        let setting = self.kept_theme().with_mode(mode);
        self.gallery.leave();
        self.keep_setting(setting, window, cx);
    }

    /// The desktop's theme as saved (an id Shelbi doesn't ship for its
    /// mode reads as Roadster).
    pub(crate) fn kept_theme(&self) -> ClientTheme {
        ClientTheme::read(&self.theme).0
    }

    /// The theme the saved keys paint on this machine now, after the
    /// resolver's fallbacks, and the notice saying why it isn't the one
    /// they name, when it isn't.
    pub(crate) fn resolved_theme(&self, cx: &App) -> shelbi_app::theme::Resolved {
        let env = cx.global::<Theme>().environment();
        shelbi_app::theme::resolve::resolve_setting(&self.theme, &env)
    }

    /// The section the current mode paints (none while following Omarchy).
    pub(crate) fn active_section(&self, cx: &App) -> Option<Appearance> {
        self.resolved_theme(cx).section
    }

    /// The two galleries, light then dark, with the cursor kept in step:
    /// on the painted section's theme, else the light one's.
    pub(crate) fn theme_sections(&mut self, cx: &App) -> Vec<theme_gallery::Section> {
        let sections = theme_gallery::sections(crate::theme::roadster_preview);
        let at = theme_gallery::start(self.kept_theme(), self.active_section(cx));
        let ids: Vec<CardId> = sections
            .iter()
            .flat_map(|s| s.cards.iter().map(|c| CardId::new(s.mode, c.choice)))
            .collect();
        if self.gallery.cards() != ids {
            self.gallery = Gallery::new(&sections, at);
        } else {
            self.gallery.follow(at);
        }
        sections
    }

    /// Paint what the gallery shows: the kept theme with the previewed
    /// card in its mode's slot (nothing changes on screen when that mode
    /// isn't the one painted).
    fn paint_preview(&self, cx: &mut Context<Self>) {
        crate::theme::preview_setting(self.gallery.shown(self.kept_theme()), cx);
    }

    /// The pointer moved onto `card`: the whole app shows it, when its mode
    /// is the one painted.
    pub(crate) fn hover_theme(&mut self, card: CardId, cx: &mut Context<Self>) {
        if !self.loaded {
            return;
        }
        if self.gallery.hover(card).is_some() {
            self.paint_preview(cx);
            cx.notify();
        }
    }

    /// The pointer left the galleries, Esc, a blur, another page: the
    /// theme kept shows again.
    pub(crate) fn end_theme_preview(&mut self, cx: &mut Context<Self>) {
        if self.gallery.leave() {
            crate::theme::preview_setting(self.kept_theme(), cx);
            cx.notify();
        }
    }

    /// A click on `card`: keep it as its mode's theme, apply and save it.
    pub(crate) fn pick_theme(&mut self, card: CardId, window: &mut Window, cx: &mut Context<Self>) {
        if !self.loaded || self.gallery.commit_card(card).is_none() {
            return;
        }
        self.keep_theme(card, window, cx);
    }

    fn keep_theme(&mut self, card: CardId, window: &mut Window, cx: &mut Context<Self>) {
        let setting = card.apply(self.kept_theme());
        self.keep_setting(setting, window, cx);
    }

    /// Keep `setting`: apply it, and save it when it changed.
    fn keep_setting(&mut self, setting: ClientTheme, window: &Window, cx: &mut Context<Self>) {
        let changed = self.theme != setting.to_setting();
        self.theme = setting.to_setting();
        crate::theme::apply_setting(setting, window, cx);
        if changed {
            self.save(cx);
        }
        cx.notify();
    }

    /// A key while the galleries have the keyboard: the arrows walk the
    /// cards (on across the two sections) and preview each, Return or Space
    /// keeps the one under the cursor, Esc puts back the theme kept.
    /// Whether the key was the gallery's.
    pub(crate) fn gallery_key(&mut self, key: &str, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if !self.loaded {
            return false;
        }
        let arrow = match key {
            "left" => Some(Arrow::Left),
            "right" => Some(Arrow::Right),
            "up" => Some(Arrow::Up),
            "down" => Some(Arrow::Down),
            _ => None,
        };
        if let Some(arrow) = arrow {
            let columns = theme_gallery::columns(
                self.gallery_width.get(),
                appearance::THEME_CARD_W,
                appearance::THEME_CARD_GAP,
            );
            if self.gallery.arrow(arrow, columns).is_some() {
                self.paint_preview(cx);
            }
            cx.notify();
            return true;
        }
        match key {
            "enter" | "space" => {
                if let Some(card) = self.gallery.commit() {
                    self.keep_theme(card, window, cx);
                }
                true
            }
            "escape" => {
                let at = theme_gallery::start(self.kept_theme(), self.active_section(cx));
                if self.gallery.cancel(at) {
                    crate::theme::preview_setting(self.kept_theme(), cx);
                    cx.notify();
                    true
                } else {
                    false
                }
            }
            _ => false,
        }
    }

    /// Bring the theme galleries into view and give them the keys (Change
    /// Theme…, over Settings ▸ Appearance).
    pub fn focus_theme_gallery(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.scroll.set_offset(gpui::point(gpui::px(0.0), gpui::px(0.0)));
        self.gallery_focus.focus(window, cx);
        cx.notify();
    }

    /// The gallery's key focus.
    pub(crate) fn gallery_focus(&self) -> &FocusHandle {
        &self.gallery_focus
    }

    /// The gallery's width, as its layout reports it.
    pub(crate) fn gallery_width(&self) -> Rc<Cell<f32>> {
        self.gallery_width.clone()
    }

    /// The gallery's state (tests).
    #[cfg(test)]
    pub fn gallery(&self) -> &Gallery {
        &self.gallery
    }

    /// Pick what Option does in terminals; saved and applied at once.
    fn set_option_as_meta(&mut self, value: OptionAsMeta, cx: &mut Context<Self>) {
        self.option_as_meta = value;
        self.save(cx);
        cx.notify();
    }

    /// Pick when the terminals' scrollbar shows; saved and applied at once.
    fn set_scrollbar(&mut self, value: TerminalScrollbar, cx: &mut Context<Self>) {
        self.scrollbar = value;
        self.save(cx);
        cx.notify();
    }

    /// The scrollbar choice shown (tests).
    #[cfg(test)]
    pub fn scrollbar(&self) -> TerminalScrollbar {
        self.scrollbar
    }

    /// Choose the `shelbi` binary in a file dialog; the choice is the
    /// override ([`Self::pick_cli`]).
    fn browse_cli(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Choose".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = paths.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            this.update(cx, |this, cx| this.pick_cli(&path, cx)).ok();
        })
        .detach();
    }

    /// Make `path` the `desktop.cli_path` override: the field shows it and
    /// it is saved.
    pub(crate) fn pick_cli(&mut self, path: &Path, cx: &mut Context<Self>) {
        self.cli_path = path.display().to_string();
        self.save(cx);
        cx.notify();
    }

    /// Clear the override: automatic discovery picks the CLI again, and the
    /// field shows what it found.
    fn reset_cli(&mut self, cx: &mut Context<Self>) {
        self.cli_path.clear();
        self.save(cx);
        cx.notify();
    }

    /// What the Shelbi CLI field shows: the override, else the CLI discovery
    /// found at launch, else [`CLI_NOT_FOUND`].
    pub(crate) fn cli_shown(&self, cx: &App) -> String {
        cli_shown(&self.cli_path, crate::app::automatic_cli(cx))
    }

    /// The installed editors and diff tools arrived: the pickers list them.
    pub(crate) fn set_detected_tools(&mut self, detected: shelbi_state::tools::DetectedTools, cx: &mut Context<Self>) {
        self.tools.set_detected(detected);
        self.sync_tools(cx);
    }

    /// The editor and diff tool form (tests).
    #[cfg(test)]
    pub(crate) fn tools(&self) -> &GeneralForm {
        &self.tools
    }

    /// The save line's state (tests).
    #[cfg(test)]
    pub(crate) fn save_status(&self) -> &SaveStatus {
        &self.state
    }

    /// `setting`'s picker.
    pub(crate) fn tool_select(&self, setting: ToolSetting) -> Entity<ToolSelect> {
        match setting {
            ToolSetting::Editor => self.editor_select.clone(),
            ToolSetting::DiffTool => self.diff_select.clone(),
        }
    }

    /// Show the form's choices in both pickers, and read the icons of apps
    /// they list that aren't read yet.
    fn sync_tools(&mut self, cx: &mut Context<Self>) {
        let enabled = self.tools.editable();
        let mut missing = Vec::new();
        for setting in [ToolSetting::Editor, ToolSetting::DiffTool] {
            let picker = self.tools.picker(setting);
            missing.extend(
                picker
                    .apps
                    .iter()
                    .chain(&picker.custom)
                    .filter_map(|t| t.app_path.clone())
                    .filter(|p| !self.app_icons.contains_key(p)),
            );
            let icons = &self.app_icons;
            self.tool_select(setting).update(cx, |s, cx| s.set(picker, icons, enabled, cx));
        }
        self.load_icons(missing, cx);
        let shells = self.tools.shell_picker();
        let options = shells.entries().iter().map(|e| SelectOption::new(e.label())).collect();
        let pending = matches!(self.tools.pending(), Some(Change::Shell(_)));
        self.shell_select.update(cx, |s, cx| {
            s.set_groups(vec![SelectGroup::new(options)], cx);
            s.set_selected(Some(shells.selected()), cx);
            s.set_enabled(enabled, cx);
            s.set_pending(pending, cx);
        });
        cx.notify();
    }

    /// The Default shell's picker.
    pub(crate) fn shell_select(&self) -> Entity<Select> {
        self.shell_select.clone()
    }

    /// The Default shell's entry at `ix` was picked: saved now, unless it is
    /// what's shown already.
    pub(crate) fn pick_shell(&mut self, ix: usize, cx: &mut Context<Self>) {
        let Some(entry) = self.tools.shell_picker().entries().get(ix).cloned() else {
            return;
        };
        self.cancel_command(cx);
        match self.tools.choose_shell(&entry) {
            Some(change) => self.write_tool(change, cx),
            // Nothing to save: the picker goes back to what's current.
            None => self.sync_tools(cx),
        }
    }

    /// Read the icons of the apps at `paths` off the UI thread (a test's view
    /// draws none).
    fn load_icons(&mut self, mut paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        paths.sort();
        paths.dedup();
        if paths.is_empty() || cfg!(test) {
            return;
        }
        let read = cx.background_executor().spawn(async move {
            paths
                .into_iter()
                .filter_map(|p| {
                    let (format, bytes) = crate::platform::app_icons::image(&p, tool_select::APP_ICON_PX)?;
                    Some((p, Arc::new(Image::from_bytes(format, bytes))))
                })
                .collect::<Vec<_>>()
        });
        cx.spawn(async move |this, cx| {
            let icons = read.await;
            this.update(cx, |this, cx| {
                if !icons.is_empty() {
                    this.app_icons.extend(icons);
                    this.sync_tools(cx);
                }
            })
            .ok();
        })
        .detach();
    }

    /// An entry was picked from `setting`'s picker: the default or a tool
    /// saves now; Browse… opens the open panel and Other command… the field.
    fn pick_tool(&mut self, setting: ToolSetting, entry: &PickerEntry, window: &mut Window, cx: &mut Context<Self>) {
        match entry {
            PickerEntry::Browse => self.browse_tool(setting, window, cx),
            PickerEntry::OtherCommand => self.begin_command(setting, window, cx),
            PickerEntry::Default | PickerEntry::Tool(_) => {
                self.cancel_command(cx);
                if let Some(change) = self.tools.choose_entry(setting, entry) {
                    self.write_tool(change, cx);
                }
            }
        }
    }

    /// Choose an app or a program for `setting` in a native open panel
    /// starting in `/Applications` (`/usr/bin` on Linux, in the portal's
    /// file chooser) ([`Self::browse_picked`]).
    fn browse_tool(&mut self, setting: ToolSetting, window: &mut Window, cx: &mut Context<Self>) {
        let message = match setting {
            ToolSetting::Editor => "Choose an editor: an app, or a program to run in a pane.",
            ToolSetting::DiffTool => "Choose a diff tool: an app, or a program to run in a pane.",
        };
        let picked = crate::platform::open_panel::choose_file(Path::new(crate::platform::os::BROWSE_START), message, crate::platform::open_panel::Kind::Program);
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Some(path)) = picked.await else {
                return;
            };
            this.update(cx, |this, cx| this.browse_picked(setting, &path, cx)).ok();
        })
        .detach();
    }

    /// Browse picked `path` for `setting`: an app or an executable is saved;
    /// anything else says why it can't be one.
    pub(crate) fn browse_picked(&mut self, setting: ToolSetting, path: &Path, cx: &mut Context<Self>) {
        self.cancel_command(cx);
        match self.tools.browse(setting, path) {
            Ok(Some(change)) => self.write_tool(change, cx),
            Ok(None) => {}
            Err(e) => {
                self.set_state(SaveStatus::Failed(e), cx);
                self.refused = Some(setting);
                cx.notify();
            }
        }
    }

    /// Other command…: type a command line for `setting`, starting from its
    /// command (empty for the default or an app).
    pub(crate) fn begin_command(&mut self, setting: ToolSetting, window: &mut Window, cx: &mut Context<Self>) {
        if !self.tools.begin_edit_tool(setting) {
            return;
        }
        let text = self.tools.draft().map(|d| d.text()).unwrap_or_default();
        let focus = self.command_input.update(cx, |s, cx| {
            s.set_value(text, window, cx);
            s.focus_handle(cx)
        });
        window.focus(&focus, cx);
        cx.notify();
    }

    /// Return (or Save) in the command field: the typed command is saved
    /// (a blank one is the default), unless it is the setting already.
    pub(crate) fn commit_command(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.command_input.read(cx).value().to_string();
        let Some(draft) = self.tools.draft_mut() else {
            return;
        };
        draft.clear();
        draft.paste(&text);
        let change = self.tools.commit_edit();
        // The keys go back to the picker the command was typed for.
        if let Some(setting) = change.as_ref().and_then(tool_setting_of) {
            let focus = self.tool_select(setting).read(cx).focus_handle(cx);
            window.focus(&focus, cx);
        }
        match change {
            Some(change) => self.write_tool(change, cx),
            None => self.sync_tools(cx),
        }
    }

    /// Stop typing a command, keeping the setting.
    fn cancel_command(&mut self, cx: &mut Context<Self>) {
        if self.tools.draft().is_some() {
            self.tools.cancel_edit();
            cx.notify();
        }
    }

    /// Write `change` (one key of `config.yaml`) off the UI thread; the
    /// pickers show it pending until it lands.
    fn write_tool(&mut self, change: Change, cx: &mut Context<Self>) {
        self.last_tool = Some(change.clone());
        self.set_state(SaveStatus::Saving, cx);
        self.sync_tools(cx);
        #[cfg(test)]
        {
            let result = match self.fail_tool_save.take() {
                Some(e) => Err(e),
                None => {
                    change.apply(&mut self.saved);
                    Ok(self.saved.clone())
                }
            };
            self.tool_saved(result, cx);
        }
        #[cfg(not(test))]
        {
            let write = cx.background_executor().spawn(async move { change.write() });
            cx.spawn(async move |this, cx| {
                let result = write.await;
                this.update(cx, |this, cx| this.tool_saved(result, cx)).ok();
            })
            .detach();
        }
    }

    /// A tool's write landed: the pickers show what the file holds now, and
    /// the window refreshes the panels.
    fn tool_saved(&mut self, result: Result<UserConfig, String>, cx: &mut Context<Self>) {
        self.tools.saved_result(result);
        self.set_state(self.tools.status().clone(), cx);
        if self.state == SaveStatus::Saved {
            let written = self.last_tool.take();
            cx.emit(SettingsEvent::Saved);
            if written.as_ref().is_none_or(|c| tool_setting_of(c).is_some()) {
                cx.emit(SettingsEvent::ToolsChanged);
            }
            if written.is_some_and(|c| c.is_tailscale_switch()) {
                // Off, the look runs nothing and forgets what it knew; on, it
                // finds out.
                self.look_again(cx);
                self.settle_tailscale(cx);
            }
        }
        self.follow_tailscale(cx);
        self.sync_tools(cx);
    }

}

#[cfg(feature = "visual-check")]
impl SettingsView {
    /// Open the font picker (`--visual-views`).
    pub(crate) fn offscreen_open_font_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.font_family.update(cx, |p, cx| p.open(window, cx));
    }

    /// Whether the font picker is open with the installed families listed.
    pub(crate) fn offscreen_font_picker_ready(&self, cx: &gpui::App) -> bool {
        let picker = self.font_family.read(cx);
        picker.is_open() && picker.fonts_loaded()
    }

    /// Show `icon` picked, without applying or saving it (`--visual-views`'
    /// App icon frames).
    pub(crate) fn offscreen_show_app_icon(&mut self, icon: AppIcon, cx: &mut Context<Self>) {
        self.app_icon = Some(icon);
        cx.notify();
    }

    /// Show General scrolled to its end and open `setting`'s picker
    /// (`--visual-views`).
    pub(crate) fn offscreen_open_tool_menu(&mut self, setting: ToolSetting, window: &mut Window, cx: &mut Context<Self>) {
        self.show_page(SettingsPage::General, cx);
        self.scroll.set_offset(gpui::point(gpui::px(0.0), gpui::px(-10_000.0)));
        self.tool_select(setting).update(cx, |s, cx| s.open(window, cx));
    }

    /// Whether `setting`'s picker is open with the installed tools listed.
    pub(crate) fn offscreen_tool_menu_ready(&self, setting: ToolSetting, cx: &gpui::App) -> bool {
        let detected = self.tools.detected();
        let listed = !(detected.editors.is_empty() && detected.diff_tools.is_empty());
        listed && self.tool_select(setting).read(cx).is_open()
    }

    /// Whether `config.yaml` has been read into the form.
    pub(crate) fn offscreen_loaded(&self) -> bool {
        self.loaded
    }

    /// Show `theme`, `option` and `size` as chosen, without applying or
    /// saving them (`--visual-views`' states the Figma frame doesn't draw).
    pub(crate) fn offscreen_show(
        &mut self,
        theme: ThemePreference,
        option: OptionAsMeta,
        size: u16,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.theme = ClientTheme::roadster(theme).to_setting();
        self.option_as_meta = option;
        self.show_size(size, window, cx);
    }
}

impl EventEmitter<SettingsEvent> for SettingsView {}

/// The tool a change sets, if it's a tool's.
fn tool_setting_of(change: &Change) -> Option<ToolSetting> {
    match change {
        Change::DiffTool(_) => Some(ToolSetting::DiffTool),
        Change::Editor(_) => Some(ToolSetting::Editor),
        Change::Theme(_)
        | Change::AppIcon(_)
        | Change::Shell(_)
        | Change::TailscaleEnabled(_)
        | Change::TailscaleSsh(_)
        | Change::TailscaleTag(_) => None,
    }
}

/// The size field's text: the size alone (the field draws its `pt` unit
/// inside it, after the text).
fn size_text(size: u16) -> String {
    size.to_string()
}

/// A typed size: a whole number of points, with or without the `pt` the
/// field shows.
fn parse_size(text: &str) -> Option<i32> {
    let text = text.trim();
    let text = text.strip_suffix("pt").unwrap_or(text).trim_end();
    text.parse().ok()
}

impl Render for SettingsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(cx);
        if let Some((editor, _)) = &self.editor {
            return div().size_full().child(editor.clone()).into_any_element();
        }
        if let Some((editor, _)) = &self.agent_editor {
            return div().size_full().child(editor.clone()).into_any_element();
        }
        self.focus.drawing(self.page);
        // The segmented controls' selections slide to a new choice.
        let now = Instant::now();
        let mode = self.theme_mode(cx);
        let slide = |track: &SharedTrack, key: Option<String>| {
            let mut track = track.borrow_mut();
            track.select(key.map(Into::into), now, || cx.reduce_motion());
            let chip = track.frame(now);
            if chip.is_some() {
                crate::frame_trace::request(window, "settings-pill");
            }
            chip
        };
        let chips = (
            slide(&self.theme_track, Some(appearance::mode_selector(mode))),
            slide(
                &self.scrollbar_track,
                Some(format!("settings-scrollbar-{}", terminal::scrollbar_label(self.scrollbar))),
            ),
        );
        let status: Option<(SharedString, gpui::Hsla)> = self.state.message().map(|text| {
            let color = match &self.state {
                SaveStatus::Failed(_) => theme.error,
                _ => theme.form_hint,
            };
            (text.into(), color)
        });
        let shown = self.page;
        // General and Appearance are on the Settings scaffold: the page
        // scrolls itself, its save line is the header's indicator.
        if matches!(shown, SettingsPage::General | SettingsPage::Appearance) {
            let body = if shown == SettingsPage::General {
                self.render_general(window, cx)
            } else {
                self.render_appearance_page(chips.0, window, cx)
            };
            return div()
                .id("settings")
                .debug_selector(|| "settings".into())
                .size_full()
                .bg(theme.nested(theme.canvas))
                .child(div().absolute().size_0().debug_selector(move || page_selector(shown).into()))
                .child(body)
                .into_any_element();
        }
        // Settings ▸ Issues and Terminal draw their pages on the Settings
        // scaffold (`settings_ui::page`) with their own scroll: Issues with
        // its form bar pinned to the main area's foot, Terminal with its
        // preview held under the header.
        if matches!(shown, SettingsPage::Issues | SettingsPage::Terminal) {
            let body = if shown == SettingsPage::Terminal {
                self.render_terminal(chips.1, window, cx)
            } else {
                self.issues.clone().into_any_element()
            };
            return div()
                .id("settings")
                .debug_selector(|| "settings".into())
                .relative()
                .size_full()
                .bg(theme.nested(theme.canvas))
                .type_style(Type::Base)
                .text_color(theme.foreground)
                .child(div().absolute().size_0().debug_selector(move || page_selector(shown).into()))
                .child(body)
                .into_any_element();
        }
        let page = div()
            .id("settings")
            .debug_selector(|| "settings".into())
            .flex()
            .flex_col()
            .gap_6()
            .size_full()
            .p_8()
            .bg(theme.nested(theme.canvas))
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .type_style(Type::Base)
            .text_color(theme.foreground)
            .child(div().absolute().size_0().debug_selector(move || page_selector(shown).into()));
        let page = match shown {
            SettingsPage::General | SettingsPage::Appearance => {
                unreachable!("General and Appearance draw on the scaffold above")
            }
            // The Keybindings page is on the Settings scaffold, which lays
            // out and scrolls its own column (and pins its search row).
            SettingsPage::Keybindings => page.p_0().overflow_hidden().child(self.keybindings.clone()),
            // On the Settings scaffold, which lays out and scrolls its own
            // column (and brings Statuses into view itself).
            SettingsPage::Workflows => page.p_0().overflow_hidden().child(self.workflows.clone()),
            // The Agents page is on the Settings scaffold, which lays out
            // and scrolls its own column.
            SettingsPage::Agents => page.p_0().overflow_hidden().child(self.agents.clone()),
            // The Settings scaffold (`settings_ui::page`): the page draws
            // its own scroll, column and padding.
            SettingsPage::Workspaces => page.p_0().overflow_hidden().child(self.workspaces.clone()),
            // On the scaffold too: its event delivery and Restart
            // orchestrator.
            SettingsPage::Orchestrator => page.p_0().overflow_hidden().child(self.orchestrator.clone()),
            // On the scaffold too: the nav's switches.
            SettingsPage::Navigation => page.p_0().overflow_hidden().child(self.navigation.clone()),
            // On the scaffold too: the project YAML's own settings.
            SettingsPage::Properties => page.p_0().overflow_hidden().child(self.properties.clone()),
            // Drawn above, on its own scroll.
            SettingsPage::Issues => page.child(self.issues.clone()),
            // Where the project's docs live and its sync, on the Settings
            // scaffold: the page draws its own scroll, column and padding.
            SettingsPage::Docs => page.p_0().overflow_hidden().child(self.docs.clone()),
            // Where the project's changelog is stored, on the scaffold.
            SettingsPage::Changelog => page.p_0().overflow_hidden().child(self.changelog.clone()),
            // The phones paired for Shelbi Remote, on the scaffold.
            SettingsPage::Phones => page.p_0().overflow_hidden().child(self.phones.clone()),
            // Drawn above, on its own scroll.
            SettingsPage::Terminal => page,
        };
        // `config.yaml`'s save line belongs to the pages that write it.
        let status = status.filter(|_| {
            !matches!(
                shown,
                SettingsPage::General
                    | SettingsPage::Appearance
                    | SettingsPage::Keybindings
                    | SettingsPage::Workflows
                    | SettingsPage::Agents
                    | SettingsPage::Workspaces
                    | SettingsPage::Orchestrator
                    | SettingsPage::Navigation
                    | SettingsPage::Properties
                    | SettingsPage::Issues
                    | SettingsPage::Docs
                    | SettingsPage::Changelog
                    | SettingsPage::Phones
                    | SettingsPage::Terminal
            )
        });
        page.children(status.map(|(text, color)| div().type_style(Type::XSmall).text_color(color).child(text)))
            .into_any_element()
    }
}

/// What the Shelbi CLI field shows when there is no override and discovery
/// found nothing.
pub const CLI_NOT_FOUND: &str = "Not found";

/// The Shelbi CLI field's text: the `desktop.cli_path` override when one is
/// set, else the CLI discovery found (`automatic`), else [`CLI_NOT_FOUND`].
pub fn cli_shown(setting: &str, automatic: Option<PathBuf>) -> String {
    let setting = setting.trim();
    if !setting.is_empty() {
        return setting.to_string();
    }
    automatic.map_or_else(|| CLI_NOT_FOUND.to_string(), |p| p.display().to_string())
}

/// The selector of a page's marker (tests find the page shown by it).
pub fn page_selector(page: SettingsPage) -> &'static str {
    match page {
        SettingsPage::General => "settings-page-general",
        SettingsPage::Appearance => "settings-page-appearance",
        SettingsPage::Keybindings => "settings-page-keybindings",
        SettingsPage::Terminal => "settings-page-terminal",
        SettingsPage::Phones => "settings-page-phones",
        SettingsPage::Workflows => "settings-page-workflows",
        SettingsPage::Agents => "settings-page-agents",
        SettingsPage::Workspaces => "settings-page-workspaces",
        SettingsPage::Orchestrator => "settings-page-orchestrator",
        SettingsPage::Properties => "settings-page-properties",
        SettingsPage::Issues => "settings-page-issues",
        SettingsPage::Docs => "settings-page-docs",
        SettingsPage::Changelog => "settings-page-changelog",
        SettingsPage::Navigation => "settings-page-navigation",
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_cli_warning_says_how_to_reach_an_install_off_the_terminals_path() {
        let home = Some(PathBuf::from("/Users/me"));
        assert_eq!(super::cli_path_warning(None, home.clone()), None);
        assert_eq!(super::cli_path_warning(Some(("/opt/homebrew/bin/shelbi".into(), true)), home.clone()), None);
        let (message, detail) = super::cli_path_warning(Some(("/Users/me/bin/shelbi".into(), false)), home).unwrap();
        assert_eq!(message, "Terminals won't find shelbi: /Users/me/bin isn't on your shell's PATH.");
        assert_eq!(detail, "Add export PATH=\"$HOME/bin:$PATH\" to ~/.zshrc or your shell's startup file.");
    }

    #[test]
    fn the_cli_field_shows_the_override_else_the_found_cli_else_not_found() {
        let found = Some(PathBuf::from("/opt/homebrew/bin/shelbi"));
        assert_eq!(super::cli_shown("~/bin/shelbi", found.clone()), "~/bin/shelbi");
        assert_eq!(super::cli_shown("", found.clone()), "/opt/homebrew/bin/shelbi");
        assert_eq!(super::cli_shown("  ", found), "/opt/homebrew/bin/shelbi", "blank is no override");
        assert_eq!(super::cli_shown("", None), super::CLI_NOT_FOUND);
    }

    use super::*;

    #[test]
    fn values_round_trip_through_the_config() {
        let values = SettingsValues {
            font_family: "Berkeley Mono".into(),
            font_size: 15,
            cli_path: "~/bin/shelbi".into(),
            theme: ThemeSetting {
                theme: None,
                appearance: Some(ThemePreference::Light),
                light_theme: Some("catppuccin-latte".into()),
                dark_theme: Some("roadster".into()),
            },
            option_as_meta: OptionAsMeta::Left,
            scrollbar: TerminalScrollbar::Scrolling,
            notifications: Switches {
                workspace_blocked: true,
                review_ready: false,
                orchestrator_waiting: true,
            },
            ansi: {
                let mut ansi = [None; 16];
                ansi[0] = Some(TermRgb::hex(0x000000));
                ansi[9] = Some(TermRgb::hex(0xe69589));
                ansi
            },
            translucency: Translucency { opacity: 85, blur: 20 },
            contrast: 40,
            app_icon: Some(AppIcon::Retro),
            restore_session: false,
        };
        let mut cfg = UserConfig {
            editor: Some("hx".into()),
            ..Default::default()
        };
        values.apply(&mut cfg);
        assert_eq!(cfg.desktop.terminal_font_family.as_deref(), Some("Berkeley Mono"));
        assert_eq!(cfg.desktop.terminal_font_size, Some(15));
        assert_eq!(
            cfg.desktop.cli_path.as_deref(),
            Some(std::path::Path::new("~/bin/shelbi"))
        );
        assert_eq!(cfg.desktop.theme, None, "the legacy key isn't written");
        assert_eq!(cfg.desktop.appearance, Some(ThemePreference::Light));
        assert_eq!(cfg.desktop.light_theme.as_deref(), Some("catppuccin-latte"));
        assert_eq!(cfg.desktop.dark_theme.as_deref(), Some("roadster"));
        assert_eq!(cfg.tui, Default::default(), "the TUI's theme is its own");
        assert_eq!(cfg.desktop.option_as_meta, Some(OptionAsMeta::Left));
        assert_eq!(cfg.desktop.terminal_scrollbar, Some(TerminalScrollbar::Scrolling));
        assert_eq!(cfg.desktop.restore_session, Some(false), "off is written");
        let ansi = &cfg.desktop.terminal_colors;
        assert_eq!((ansi.black.regular.as_deref(), ansi.red.bold.as_deref()), (Some("#000000"), Some("#E69589")));
        assert_eq!((ansi.black.bold.as_ref(), ansi.green.regular.as_ref()), (None, None), "only what was changed");
        assert_eq!((cfg.desktop.window_opacity, cfg.desktop.window_blur), (Some(85), Some(20)));
        assert_eq!(cfg.desktop.contrast, Some(40));
        assert_eq!(cfg.desktop.app_icon, Some(AppIcon::Retro));
        assert_eq!(cfg.editor.as_ref().and_then(shelbi_state::ToolChoice::command), Some("hx"), "other keys are untouched");
        let back = SettingsValues::from_config(&cfg);
        assert_eq!(back, values);
        assert_eq!(cfg.desktop.notifications.review_ready, Some(false));
        assert_eq!(cfg.desktop.notifications.workspace_blocked, None, "on is the default");
    }

    #[test]
    fn defaults_are_not_written_and_a_bare_config_shows_them() {
        let mut cfg = UserConfig::default();
        cfg.desktop.terminal_font_size = Some(12);
        cfg.desktop.terminal_font_family = Some("Menlo".into());
        cfg.desktop.terminal_colors.set(3, Some("#dbc300".into()));
        (cfg.desktop.window_opacity, cfg.desktop.window_blur) = (Some(60), Some(10));
        cfg.desktop.terminal_scrollbar = Some(TerminalScrollbar::Always);
        cfg.desktop.contrast = Some(70);
        SettingsValues::default().apply(&mut cfg);
        assert!(cfg.desktop.is_empty(), "{:?}", cfg.desktop);

        let shown = SettingsValues::from_config(&UserConfig::default());
        assert_eq!((shown.font_family.as_str(), shown.font_size), ("Source Code Pro", 14));
        assert_eq!(shown, SettingsValues::default());
        assert_eq!(shown.app_icon, None, "unset shows Command Grille and stays unset");
    }

    #[test]
    fn a_save_keeps_the_desktops_theme_and_reads_the_legacy_one() {
        let mut cfg = UserConfig {
            legacy_theme: Some(ThemePreference::Light),
            ..UserConfig::default()
        };
        cfg.tui.theme = Some("nord".into());
        cfg.desktop.theme = Some("kanagawa".into());
        let shown = SettingsValues::from_config(&cfg);
        assert_eq!(shown.theme.theme.as_deref(), Some("kanagawa"));
        let mut saved = cfg.clone();
        SettingsValues { font_size: 16, ..shown }.apply(&mut saved);
        assert_eq!(saved.desktop.theme.as_deref(), Some("kanagawa"), "kept as written");
        assert_eq!((saved.tui.theme.as_deref(), saved.legacy_theme), (Some("nord"), Some(ThemePreference::Light)));

        // No desktop keys yet: the legacy shared key, as the upgrade writes it.
        let cfg = UserConfig {
            legacy_theme: Some(ThemePreference::Light),
            ..UserConfig::default()
        };
        let shown = SettingsValues::from_config(&cfg);
        assert_eq!((shown.theme.theme.as_deref(), shown.mode()), (None, Some(ThemePreference::Light)));
    }

    /// A first launch (no `config.yaml`) shows a new install's look, and the
    /// first settings save writes it with the change: the read and write
    /// [`SettingsView::load`] and [`SettingsView::write`] make, in a throwaway
    /// `SHELBI_HOME`.
    #[test]
    fn a_new_install_shows_and_first_saves_dark_and_translucent() {
        let _env = crate::test_env::lock();
        let home = std::env::temp_dir().join(format!("shelbi-dt-new-install-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(&home).unwrap();
        let previous = std::env::var_os("SHELBI_HOME");
        std::env::set_var("SHELBI_HOME", &home);

        let shown = SettingsValues::from_config(&shelbi_state::load_user_config().unwrap());
        assert_eq!(shown.mode(), Some(ThemePreference::Dark));
        assert_eq!(shown.theme.theme, None, "the theme takes its default");
        assert_eq!(shown.contrast, 50);
        assert_eq!(shown.translucency, Translucency { opacity: 85, blur: 30 });

        let changed = SettingsValues { font_size: 16, ..shown };
        shelbi_state::update_user_config(|cfg| changed.apply(cfg)).unwrap();
        let text = std::fs::read_to_string(home.join("config.yaml")).unwrap();
        assert!(text.contains("  appearance: dark\n  contrast: 50"), "{text}");
        assert!(text.contains("window_opacity: 85") && text.contains("window_blur: 30"), "{text}");
        assert!(text.contains("terminal_font_size: 16"), "{text}");

        match previous {
            Some(v) => std::env::set_var("SHELBI_HOME", v),
            None => std::env::remove_var("SHELBI_HOME"),
        }
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn the_size_field_shows_its_unit_and_takes_a_size_with_or_without_it() {
        assert_eq!(size_text(14), "14");
        assert_eq!(parse_size("14pt"), Some(14));
        assert_eq!(parse_size(" 15 "), Some(15));
        assert_eq!(parse_size("16 pt"), Some(16));
        assert_eq!((parse_size("pt"), parse_size("big")), (None, None));
    }

    #[test]
    fn the_stepper_stays_within_8_to_32_and_a_hand_set_size_is_kept() {
        assert_eq!((clamp_size(2), clamp_size(8), clamp_size(32), clamp_size(200)), (8, 8, 32, 32));
        assert_eq!((step_size(14, 1), step_size(14, -1)), (Some(15), Some(13)));
        assert_eq!((step_size(32, 1), step_size(8, -1)), (None, None));
        // From a hand-set 40, − lands back in range and + does nothing.
        assert_eq!((step_size(40, -1), step_size(40, 1)), (Some(32), None));
        assert_eq!((step_size(6, 1), step_size(6, -1)), (Some(8), None));

        let mut cfg = UserConfig::default();
        cfg.desktop.terminal_font_size = Some(40);
        let shown = SettingsValues::from_config(&cfg);
        assert_eq!(shown.font_size, 40);
        shown.apply(&mut cfg);
        assert_eq!(cfg.desktop.terminal_font_size, Some(40), "an unrelated save keeps it");
        cfg.desktop.terminal_font_size = Some(400);
        assert_eq!(SettingsValues::from_config(&cfg).font_size, 72);
    }
}
