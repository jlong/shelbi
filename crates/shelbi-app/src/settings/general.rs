//! The General page's shared preferences (`tui-settings-general`): the
//! TUI's theme (`tui.theme` / `tui.appearance`), the app icon (`desktop.app_icon`), the editor
//! (`editor:`) and the diff tool (`diff_tool:`) in `~/.shelbi/config.yaml`,
//! and where a save of them stands.
//!
//! All are immediate-save controls, as the desktop app's are: picking a
//! theme or a tool saves it, and an "Other command…" is saved when the user
//! commits it (Enter), never per keystroke. A tool is picked from a
//! [`ToolPicker`]: the default (the fallback), the installed tools Shelbi
//! detected (CLI tools, then apps; [`shelbi_state::tools::detected_tools`],
//! fed in with [`GeneralForm::set_detected`]), the current setting when it
//! is none of those, Browse (a picked `.app` or executable,
//! [`GeneralForm::browse`]) and "Other command…" (a typed command line with
//! flags, `code --wait`). A save is one narrow [`Change`] a client
//! writes off its UI thread through [`shelbi_state::update_user_config`],
//! which reads the file fresh and patches only that key. Until the write
//! lands the control shows the new value as pending ([`SaveStatus::Saving`]);
//! a failed write puts the control back on what the file holds and says why,
//! so a failed save never looks persisted.
//!
//! Toolkit-free: the TUI's General page draws [`GeneralForm`]; the desktop
//! app's Settings shares [`SaveStatus`] (the theme's modes and their labels
//! are [`crate::theme::resolve::modes`] and [`mode_label`]).

use std::path::{Path, PathBuf};

use shelbi_state::shells::{self, Chosen, InstalledShell, ShellKind};
use shelbi_state::tools::{DetectedTools, ToolOption};
use shelbi_state::{
    AppIcon, EditorSource, TailscaleConfig, ThemeClient, ThemePreference, ToolChoice, ToolKind, UserConfig,
};

pub use crate::theme::resolve::mode_label;
use crate::theme::resolve::{modes, UnknownTheme};
use crate::theme::{ClientTheme, Environment};

use super::tailscale::{Group, Tailscale};

/// Where the last save of a page's settings stands.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum SaveStatus {
    /// Nothing saved since the page loaded.
    #[default]
    Idle,
    /// A write is in flight.
    Saving,
    /// The last write landed.
    Saved,
    /// The last write (or the read the page needs) failed: why.
    Failed(String),
}

impl SaveStatus {
    /// The line a page shows for it, if any.
    pub fn message(&self) -> Option<String> {
        match self {
            SaveStatus::Idle => None,
            SaveStatus::Saving => Some("Saving…".into()),
            SaveStatus::Saved => Some("Saved to ~/.shelbi/config.yaml".into()),
            SaveStatus::Failed(e) => Some(e.clone()),
        }
    }

    /// Whether the last write landed: the desktop's save indicator says
    /// "Saved" for a moment after it does.
    pub fn is_saved(&self) -> bool {
        matches!(self, SaveStatus::Saved)
    }

    /// Whether a write is in flight: the save indicator says "Saving…".
    pub fn is_saving(&self) -> bool {
        matches!(self, SaveStatus::Saving)
    }
}

/// What `config.yaml` says about the General page's settings.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Preferences {
    /// The TUI's theme (`tui:`; this form is the TUI's General page).
    pub theme: ClientTheme,
    /// The `tui:` theme keys that name nothing Shelbi ships (or a theme of
    /// the other mode): the page says what shows instead.
    pub unknown_themes: Vec<UnknownTheme>,
    /// The app icon (`desktop.app_icon`; unset is Command Grille).
    pub app_icon: AppIcon,
    /// The `editor:` setting, as written (a command may carry arguments).
    pub editor: Option<ToolChoice>,
    /// The `diff_tool:` setting.
    pub diff_tool: Option<ToolChoice>,
    /// The `shell:` setting (Windows' Default shell), as written.
    pub shell: Option<String>,
    /// The `tailscale:` block.
    pub tailscale: TailscaleConfig,
}

impl Preferences {
    pub fn from_config(cfg: &UserConfig) -> Preferences {
        let tui = ClientTheme::from_config(cfg, ThemeClient::Tui);
        Preferences {
            theme: tui.0,
            unknown_themes: tui.1,
            app_icon: AppIcon::from_config(&cfg.desktop),
            editor: cfg.editor.clone(),
            diff_tool: cfg.diff_tool.clone(),
            shell: cfg.shell.clone(),
            tailscale: cfg.tailscale.clone(),
        }
    }
}

/// One of the tool settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ToolSetting {
    /// `editor:`, what "Edit in <name>" opens.
    Editor,
    /// `diff_tool:`, what View Diff runs.
    DiffTool,
}

impl ToolSetting {
    /// The setting's label on the page.
    pub fn label(self) -> &'static str {
        match self {
            ToolSetting::Editor => "Editor",
            ToolSetting::DiffTool => "Diff tool",
        }
    }

    /// The picker's default entry: no setting, so the fallback applies.
    pub fn default_label(self) -> &'static str {
        match self {
            ToolSetting::Editor => DEFAULT_EDITOR_LABEL,
            ToolSetting::DiffTool => BUILTIN_DIFF_LABEL,
        }
    }
}

/// The editor picker's default entry (`editor:` unset).
pub const DEFAULT_EDITOR_LABEL: &str = "Default ($EDITOR or vim)";
/// The diff tool picker's default entry (`diff_tool:` unset or `builtin`).
pub const BUILTIN_DIFF_LABEL: &str = "Shelbi's diff view";
/// The diff tool picker's entry for `diff_tool: git`.
pub const GIT_DIFFTOOL_LABEL: &str = "Git difftool";
/// The picker entry that picks an app or a program from disk.
pub const BROWSE_LABEL: &str = "Browse…";
/// The picker entry that takes a typed command line.
pub const OTHER_COMMAND_LABEL: &str = "Other command…";

/// One setting to save: applied to the config as it is on disk, touching
/// nothing else.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Change {
    /// The TUI's theme (`tui.appearance`, `tui.light_theme`,
    /// `tui.dark_theme`; the legacy `tui.theme` removed), the desktop's keys
    /// untouched: a mode, and a theme for each mode.
    Theme(ClientTheme),
    /// The app icon (`desktop.app_icon`), written even when it is the
    /// default, as the desktop's picker writes it.
    AppIcon(AppIcon),
    /// The editor; `None` clears it, so the fallback applies.
    Editor(Option<ToolChoice>),
    /// The diff tool; `None` clears it, so Shelbi's own diff view applies.
    DiffTool(Option<ToolChoice>),
    /// The Default shell (`shell:`, Windows only): a [`ShellKind::id`];
    /// `None` clears it, so the default applies.
    Shell(Option<String>),
    /// "Use Tailscale for machine status" (`tailscale.enabled`).
    TailscaleEnabled(bool),
    /// "Connect with Tailscale SSH" (`tailscale.ssh`).
    TailscaleSsh(bool),
    /// The Shelbi tag (`tailscale.tag`).
    TailscaleTag(String),
}

impl Change {
    /// The change that sets `setting` to `choice`.
    pub fn tool(setting: ToolSetting, choice: Option<ToolChoice>) -> Change {
        match setting {
            ToolSetting::Editor => Change::Editor(choice),
            ToolSetting::DiffTool => Change::DiffTool(choice),
        }
    }

    /// Apply this change, and only it, to `cfg`.
    pub fn apply(&self, cfg: &mut UserConfig) {
        match self {
            Change::Theme(theme) => cfg.set_theme_keys(ThemeClient::Tui, theme.to_setting()),
            Change::AppIcon(icon) => cfg.desktop.app_icon = Some(*icon),
            Change::Editor(editor) => cfg.editor = editor.clone(),
            Change::DiffTool(diff_tool) => cfg.diff_tool = diff_tool.clone(),
            Change::Shell(shell) => cfg.shell = shell.clone(),
            Change::TailscaleEnabled(_) | Change::TailscaleSsh(_) | Change::TailscaleTag(_) => {
                self.apply_tailscale(&mut cfg.tailscale)
            }
        }
    }

    /// Whether it's a Tailscale switch, which changes how Shelbi connects:
    /// once it's saved, look for Tailscale again, and have
    /// [`SshActions::settle`](super::tailscale_ssh::SshActions::settle) follow it.
    pub fn is_tailscale_switch(&self) -> bool {
        matches!(self, Change::TailscaleEnabled(_) | Change::TailscaleSsh(_))
    }

    /// Apply this change to the `tailscale:` block, if it's one of its keys.
    fn apply_tailscale(&self, tailscale: &mut TailscaleConfig) {
        match self {
            Change::TailscaleEnabled(on) => tailscale.set_enabled(*on),
            Change::TailscaleSsh(on) => tailscale.set_ssh(*on),
            Change::TailscaleTag(tag) => tailscale.set_tag(tag),
            Change::Theme(_) | Change::AppIcon(_) | Change::Editor(_) | Change::DiffTool(_) | Change::Shell(_) => {}
        }
    }

    /// Write this change to `config.yaml` (blocking): a fresh read, this one
    /// key patched in. Returns the config as written.
    pub fn write(&self) -> Result<UserConfig, String> {
        shelbi_state::update_user_config(|cfg| self.apply(cfg))
            .map_err(|e| format!("Couldn't save config.yaml: {e}"))
    }
}

/// The editor override as typed: trimmed, and blank means none.
pub fn normalize_editor(text: &str) -> Option<String> {
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_string())
}

/// One entry of a [`ToolPicker`], in the order [`ToolPicker::entries`]
/// lists them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PickerEntry {
    /// No setting: the fallback ([`ToolSetting::default_label`]).
    Default,
    /// An installed tool, or the current setting when it is none of them.
    Tool(ToolOption),
    /// Pick an `.app` or an executable from disk ([`GeneralForm::browse`]).
    Browse,
    /// Type a command line ([`GeneralForm::begin_edit_tool`]).
    OtherCommand,
}

impl PickerEntry {
    /// The entry's label, for `setting`'s picker.
    pub fn label(&self, setting: ToolSetting) -> String {
        match self {
            PickerEntry::Default => setting.default_label().to_string(),
            PickerEntry::Tool(t) => t.name.clone(),
            PickerEntry::Browse => BROWSE_LABEL.to_string(),
            PickerEntry::OtherCommand => OTHER_COMMAND_LABEL.to_string(),
        }
    }
}

/// A tool setting's choices: the default, the installed tools grouped CLI
/// and Apps, the current setting when it is none of those, Browse and Other
/// command, with which one is current.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolPicker {
    pub setting: ToolSetting,
    /// What the default runs now, in words (`nvim, from $EDITOR`, `vimdiff,
    /// from git`), when known.
    pub default_detail: Option<String>,
    /// Installed CLI tools (opened in a pane).
    pub cli: Vec<ToolOption>,
    /// Installed apps (opened in the app).
    pub apps: Vec<ToolOption>,
    /// The current setting when no installed entry is it: a typed command
    /// (`code --wait`) or a browsed app.
    pub custom: Option<ToolOption>,
    /// The current setting; `None` is the default.
    pub current: Option<ToolChoice>,
}

impl ToolPicker {
    /// Every entry, top to bottom: Default, the CLI tools, the apps, the
    /// custom setting, Browse, Other command.
    pub fn entries(&self) -> Vec<PickerEntry> {
        let mut entries = vec![PickerEntry::Default];
        entries.extend(self.cli.iter().chain(&self.apps).chain(&self.custom).cloned().map(PickerEntry::Tool));
        entries.push(PickerEntry::Browse);
        entries.push(PickerEntry::OtherCommand);
        entries
    }

    /// The index in [`Self::entries`] of the current setting.
    pub fn selected(&self) -> usize {
        let Some(current) = &self.current else {
            return 0;
        };
        self.entries()
            .iter()
            .position(|e| matches!(e, PickerEntry::Tool(t) if &t.choice == current))
            .unwrap_or(0)
    }

    /// The label of the current setting (the closed picker's text).
    pub fn current_label(&self) -> String {
        self.entries()[self.selected()].label(self.setting)
    }
}

/// One entry of the Default shell's [`ShellPicker`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ShellEntry {
    /// No setting, when the default is none of the installed shells listed
    /// (`$SHELBI_SHELL` names another): its program's name.
    Default(String),
    /// An installed shell.
    Shell(ShellKind),
    /// The saved setting, which names no installed shell (uninstalled since,
    /// or an id this build doesn't know): its name.
    Missing(String),
}

impl ShellEntry {
    /// The entry's label in the picker.
    pub fn label(&self) -> String {
        match self {
            ShellEntry::Default(program) => format!("Default ({program})"),
            ShellEntry::Shell(kind) => kind.label().to_string(),
            ShellEntry::Missing(name) => format!("{name} (not installed)"),
        }
    }
}

/// The Default shell setting's choices (Windows only): the shells installed,
/// with which one is current. Unset, the current one is the shell the
/// default runs (PowerShell 7 where it's installed), so the list is only the
/// shells; a default that is none of them leads the list as its own entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShellPicker {
    /// The installed shells, in [`ShellKind::ALL`]'s order.
    pub installed: Vec<InstalledShell>,
    /// What an unset setting runs (`$SHELBI_SHELL`, else `pwsh.exe`, else
    /// `powershell.exe`); `None` before detection.
    pub default: Option<PathBuf>,
    /// The `shell:` setting as shown; `None` is unset.
    pub current: Option<String>,
}

impl ShellPicker {
    /// The installed shell the default is, if it is one of them.
    fn default_kind(&self) -> Option<ShellKind> {
        let default = self.default.as_ref()?;
        let same = |p: &Path| p.as_os_str().eq_ignore_ascii_case(default.as_os_str());
        if let Some(found) = self.installed.iter().find(|s| same(&s.path)) {
            return Some(found.kind);
        }
        // A bare name (`powershell.exe`) is the installed one.
        let bare = shells::program_name(default).as_str() == default.as_os_str();
        shells::kind_of_program(default).filter(|kind| bare && self.installed.iter().any(|s| s.kind == *kind))
    }

    /// Every entry, top to bottom: the default when it is no listed shell,
    /// the installed shells, then the saved setting when it is missing.
    pub fn entries(&self) -> Vec<ShellEntry> {
        let mut entries = Vec::new();
        if self.default_kind().is_none() {
            let name = self
                .default
                .as_deref()
                .map(shells::program_name)
                .unwrap_or_else(|| FALLBACK_SHELL_NAME.to_string());
            entries.push(ShellEntry::Default(name));
        }
        entries.extend(self.installed.iter().map(|s| ShellEntry::Shell(s.kind)));
        if let Chosen::Missing(name) = shells::chosen(self.current.as_deref(), &self.installed) {
            entries.push(ShellEntry::Missing(name));
        }
        entries
    }

    /// The index in [`Self::entries`] of the current setting.
    pub fn selected(&self) -> usize {
        let entries = self.entries();
        let want = match shells::chosen(self.current.as_deref(), &self.installed) {
            Chosen::Shell(s) => ShellEntry::Shell(s.kind),
            Chosen::Missing(name) => ShellEntry::Missing(name),
            Chosen::Default => match self.default_kind() {
                Some(kind) => ShellEntry::Shell(kind),
                None => return 0,
            },
        };
        entries.iter().position(|e| *e == want).unwrap_or(0)
    }

    /// The current setting's label (the closed picker's text).
    pub fn current_label(&self) -> String {
        self.entries().get(self.selected()).map(ShellEntry::label).unwrap_or_default()
    }

    /// Why the saved shell isn't what new terminals run, when it isn't
    /// installed: the notice under the setting. `None` before detection, when
    /// an installed shell can't be told from a missing one.
    pub fn notice(&self) -> Option<String> {
        let default = self.default.as_deref()?;
        match shells::chosen(self.current.as_deref(), &self.installed) {
            Chosen::Missing(name) => Some(shells::missing_notice(&name, default)),
            _ => None,
        }
    }
}

/// What the Windows default ends with when nothing else is found.
const FALLBACK_SHELL_NAME: &str = "powershell.exe";

/// `~` or `~/…` typed at the start of a path, expanded to the home folder
/// (as a shell would); anything else as typed.
pub fn expand_home(text: &str) -> std::path::PathBuf {
    // Windows has no `$HOME` by default: its profile folder.
    let home = || {
        if cfg!(windows) {
            shelbi_core::home_dir()
        } else {
            std::env::var_os("HOME").map(std::path::PathBuf::from)
        }
    };
    match text.strip_prefix('~') {
        Some("") => home().unwrap_or_else(|| text.into()),
        Some(rest) if rest.starts_with('/') => match home() {
            Some(home) => home.join(rest.trim_start_matches('/')),
            None => text.into(),
        },
        _ => text.into(),
    }
}

/// One entry of the folder a typed path is in that the path's last part
/// starts (case-insensitively, as macOS names match).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PathMatch {
    /// The entry's name.
    pub name: String,
    /// The field's text with this entry taken: a folder ends in `/` (to go
    /// on into it), an `.app` doesn't (it is what is picked).
    pub text: String,
    /// It is a folder to go into (an `.app` bundle isn't).
    pub folder: bool,
}

/// What Tab does to a typed path ([`complete_path`]).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PathCompletion {
    /// The text completed as far as the matches agree: the one match's text
    /// when there is one, else their common start.
    pub text: String,
    /// The entries that match, sorted by name.
    pub matches: Vec<PathMatch>,
}

/// Complete `text`, a path being typed for Browse (an app or a program),
/// against the disk the way a shell's Tab does: its folder's entries that
/// its last part starts. Hidden entries only when that part starts with
/// `.`; a text without a `/` has no folder to look in. Reads the folder.
pub fn complete_path(text: &str) -> PathCompletion {
    let Some(slash) = text.rfind('/') else {
        return PathCompletion { text: text.to_string(), matches: Vec::new() };
    };
    let (dir, prefix) = text.split_at(slash + 1);
    let lower = prefix.to_lowercase();
    let mut matches: Vec<PathMatch> = std::fs::read_dir(expand_home(dir))
        .map(|entries| {
            entries
                .flatten()
                .filter_map(|e| {
                    let name = e.file_name().to_string_lossy().into_owned();
                    if !name.to_lowercase().starts_with(&lower) || (name.starts_with('.') && !prefix.starts_with('.')) {
                        return None;
                    }
                    let app = name.to_lowercase().ends_with(".app");
                    let folder = !app && std::fs::metadata(e.path()).is_ok_and(|m| m.is_dir());
                    let text = format!("{dir}{name}{}", if folder { "/" } else { "" });
                    Some(PathMatch { name, text, folder })
                })
                .collect()
        })
        .unwrap_or_default();
    matches.sort_by_key(|m| m.name.to_lowercase());
    let text = match matches.as_slice() {
        [] => text.to_string(),
        [one] => one.text.clone(),
        [first, rest @ ..] => {
            // The names' common start (case-insensitively), as the first
            // one spells it; never shorter than what was typed.
            let common = first
                .name
                .chars()
                .enumerate()
                .take_while(|(i, c)| {
                    rest.iter().all(|m| m.name.chars().nth(*i).is_some_and(|d| d.to_lowercase().eq(c.to_lowercase())))
                })
                .count();
            if common > prefix.chars().count() {
                format!("{dir}{}", first.name.chars().take(common).collect::<String>())
            } else {
                text.to_string()
            }
        }
    };
    PathCompletion { text, matches }
}

/// What a source of the resolved editor is called on the page.
pub fn source_label(source: EditorSource) -> &'static str {
    match source {
        EditorSource::Config => "your setting",
        EditorSource::Env => "$EDITOR",
        EditorSource::Default => "the default",
    }
}

/// A one-line text field: the editor command while it is being typed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LineInput {
    chars: Vec<char>,
    caret: usize,
}

impl LineInput {
    /// A field holding `text`, the caret at its end.
    pub fn new(text: &str) -> LineInput {
        let chars: Vec<char> = text.chars().collect();
        LineInput { caret: chars.len(), chars }
    }

    pub fn text(&self) -> String {
        self.chars.iter().collect()
    }

    /// The caret, in characters from the start.
    pub fn caret(&self) -> usize {
        self.caret
    }

    pub fn insert(&mut self, c: char) {
        if !c.is_control() {
            self.chars.insert(self.caret, c);
            self.caret += 1;
        }
    }

    /// Insert pasted text (line breaks become spaces: it is one line).
    pub fn paste(&mut self, text: &str) {
        for c in text.chars() {
            self.insert(if c == '\n' || c == '\r' || c == '\t' { ' ' } else { c });
        }
    }

    pub fn backspace(&mut self) {
        if self.caret > 0 {
            self.caret -= 1;
            self.chars.remove(self.caret);
        }
    }

    pub fn delete(&mut self) {
        if self.caret < self.chars.len() {
            self.chars.remove(self.caret);
        }
    }

    pub fn left(&mut self) {
        self.caret = self.caret.saturating_sub(1);
    }

    pub fn right(&mut self) {
        self.caret = (self.caret + 1).min(self.chars.len());
    }

    pub fn home(&mut self) {
        self.caret = 0;
    }

    pub fn end(&mut self) {
        self.caret = self.chars.len();
    }

    /// Empty the field.
    pub fn clear(&mut self) {
        self.chars.clear();
        self.caret = 0;
    }
}

/// What a text being typed on the page is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Typing {
    /// A tool's "Other command…".
    Tool(ToolSetting),
    /// The Shelbi tag.
    TailscaleTag,
}

/// The General page's form: what the file holds, what is being typed, and
/// the save in flight.
#[derive(Debug, Clone, Default)]
pub struct GeneralForm {
    /// What `config.yaml` holds; `None` until it is read, or while it
    /// doesn't read (then nothing can be saved over it).
    saved: Option<Preferences>,
    /// Why `config.yaml` doesn't read.
    unreadable: Option<String>,
    /// `$EDITOR`, for the fallback.
    env_editor: Option<String>,
    /// The installed tools the pickers offer.
    detected: DetectedTools,
    /// The change being written.
    pending: Option<Change>,
    status: SaveStatus,
    /// A command line ("Other command…") or the Shelbi tag, while it is
    /// being typed.
    draft: Option<LineInput>,
    /// What the draft is for.
    draft_for: Option<Typing>,
    /// Why the typed tag wasn't taken.
    draft_error: Option<String>,
    /// What the last look for Tailscale found (`None`: not looked yet).
    tailscale: Option<Tailscale>,
}

impl GeneralForm {
    /// The file was read: `Ok` with what it holds, or why it doesn't read.
    /// Ignored while a save is in flight (its result is newer). A draft
    /// being typed is kept.
    pub fn load(&mut self, read: Result<Preferences, String>, env_editor: Option<String>) {
        self.env_editor = env_editor;
        if self.pending.is_some() {
            return;
        }
        match read {
            Ok(prefs) => {
                self.saved = Some(prefs);
                self.unreadable = None;
            }
            Err(e) => {
                self.saved = None;
                self.unreadable = Some(e);
            }
        }
    }

    /// What `config.yaml` holds, once read.
    pub fn saved(&self) -> Option<&Preferences> {
        self.saved.as_ref()
    }

    /// Why `config.yaml` doesn't read, if it doesn't.
    pub fn unreadable(&self) -> Option<&str> {
        self.unreadable.as_deref()
    }

    pub fn status(&self) -> &SaveStatus {
        &self.status
    }

    /// The change being saved, if one is.
    pub fn pending(&self) -> Option<&Change> {
        self.pending.as_ref()
    }

    /// Whether a save is in flight.
    pub fn saving(&self) -> bool {
        self.pending.is_some()
    }

    /// Whether the controls take a change: the file read, and no save in
    /// flight.
    pub fn editable(&self) -> bool {
        self.saved.is_some() && self.pending.is_none()
    }

    /// The mode the theme control shows (Auto / Light / Dark, or Omarchy):
    /// the one being saved, else the file's, else the default on a machine
    /// like `env`.
    pub fn mode(&self, env: &Environment) -> ThemePreference {
        self.client_theme().mode_or_default(env.omarchy.is_some())
    }

    /// The TUI's theme setting the page shows: the one being saved, else
    /// the file's.
    pub fn client_theme(&self) -> ClientTheme {
        match &self.pending {
            Some(Change::Theme(t)) => *t,
            _ => self.saved.as_ref().map(|p| p.theme).unwrap_or_default(),
        }
    }

    /// The app icon the control shows: the one being saved, else the file's.
    pub fn app_icon(&self) -> AppIcon {
        match &self.pending {
            Some(Change::AppIcon(icon)) => *icon,
            _ => self.saved.as_ref().map(|p| p.app_icon).unwrap_or_default(),
        }
    }

    /// The installed tools arrived (detected off the UI thread).
    pub fn set_detected(&mut self, detected: DetectedTools) {
        self.detected = detected;
    }

    pub fn detected(&self) -> &DetectedTools {
        &self.detected
    }

    /// A tool setting as shown: the one being saved, else the file's.
    pub fn tool(&self, setting: ToolSetting) -> Option<&ToolChoice> {
        match (&self.pending, setting) {
            (Some(Change::Editor(e)), ToolSetting::Editor) => e.as_ref(),
            (Some(Change::DiffTool(d)), ToolSetting::DiffTool) => d.as_ref(),
            _ => self.saved.as_ref().and_then(|p| match setting {
                ToolSetting::Editor => p.editor.as_ref(),
                ToolSetting::DiffTool => p.diff_tool.as_ref(),
            }),
        }
    }

    /// The editor setting as shown (a command or an app).
    pub fn editor_choice(&self) -> Option<&ToolChoice> {
        self.tool(ToolSetting::Editor)
    }

    /// The diff tool setting as shown.
    pub fn diff_tool_choice(&self) -> Option<&ToolChoice> {
        self.tool(ToolSetting::DiffTool)
    }

    /// The editor setting's command line, as an "Other command" field shows
    /// it: `None` when unset or an app.
    pub fn editor(&self) -> Option<&str> {
        self.editor_choice().and_then(ToolChoice::command)
    }

    /// What Shelbi runs (a command line, or an app's name), and which layer
    /// named it.
    pub fn effective_editor(&self) -> (String, EditorSource) {
        let (choice, source) = shelbi_state::resolve_editor_choice_from(self.editor_choice(), self.env_editor.as_deref());
        (choice.summary(), source)
    }

    /// What View Diff shows, in words: the built-in view, git's difftool and
    /// the tool git names, or the setting (a command line or an app's name).
    pub fn effective_diff_tool(&self) -> String {
        match self.diff_tool_choice() {
            None => BUILTIN_DIFF_LABEL.to_string(),
            Some(choice) if choice.is_builtin_diff() => BUILTIN_DIFF_LABEL.to_string(),
            Some(choice) if choice.is_git_diff() => self.git_difftool_detail(),
            Some(choice) => choice.summary(),
        }
    }

    fn git_difftool_detail(&self) -> String {
        match &self.detected.git_difftool {
            Some(tool) => format!("{GIT_DIFFTOOL_LABEL} ({tool})"),
            None => format!("{GIT_DIFFTOOL_LABEL} (none configured)"),
        }
    }

    /// `setting`'s picker: its entries and the current one.
    pub fn picker(&self, setting: ToolSetting) -> ToolPicker {
        let detected = match setting {
            ToolSetting::Editor => self.detected.editors.clone(),
            // Git's difftool is an entry of its own now the default is the
            // built-in view, named for what it runs.
            ToolSetting::DiffTool => {
                let git = ToolOption {
                    name: match &self.detected.git_difftool {
                        Some(tool) => format!("{GIT_DIFFTOOL_LABEL} ({tool})"),
                        None => GIT_DIFFTOOL_LABEL.to_string(),
                    },
                    kind: ToolKind::Cli,
                    choice: ToolChoice::Command(shelbi_state::tools::GIT_DIFF.to_string()),
                    app_path: None,
                };
                std::iter::once(git).chain(self.detected.diff_tools.iter().cloned()).collect()
            }
        };
        let of_kind = |kind| detected.iter().filter(|t| t.kind == kind).cloned().collect::<Vec<_>>();
        // `diff_tool: builtin` is the default entry, as if unset.
        let current = self
            .tool(setting)
            .cloned()
            .and_then(ToolChoice::normalized)
            .filter(|c| !(setting == ToolSetting::DiffTool && c.is_builtin_diff()));
        let custom = current
            .as_ref()
            .filter(|c| !detected.iter().any(|t| &t.choice == *c))
            .map(ToolOption::custom);
        let default_detail = match setting {
            ToolSetting::Editor => {
                let (command, source) = self.fallback_editor();
                Some(format!("{command}, {}", source_label(source)))
            }
            ToolSetting::DiffTool => None,
        };
        ToolPicker {
            setting,
            default_detail,
            cli: of_kind(ToolKind::Cli),
            apps: of_kind(ToolKind::App),
            custom,
            current,
        }
    }

    /// Pick `choice` for `setting` (`None`: the default): the change to
    /// write, or `None` when it is already the setting or the form can't
    /// save. A blank command is the default.
    pub fn choose_tool(&mut self, setting: ToolSetting, choice: Option<ToolChoice>) -> Option<Change> {
        let choice = choice.and_then(ToolChoice::normalized);
        if !self.editable() || self.tool(setting) == choice.as_ref() {
            return None;
        }
        self.cancel_edit();
        self.begin(Change::tool(setting, choice))
    }

    /// Pick a picker entry: Default and a tool save at once; Browse and
    /// Other command need more from the user, so they change nothing here
    /// (the client opens its file dialog, or [`Self::begin_edit_tool`]).
    pub fn choose_entry(&mut self, setting: ToolSetting, entry: &PickerEntry) -> Option<Change> {
        match entry {
            PickerEntry::Default => self.choose_tool(setting, None),
            PickerEntry::Tool(t) => self.choose_tool(setting, Some(t.choice.clone())),
            PickerEntry::Browse | PickerEntry::OtherCommand => None,
        }
    }

    /// Browse picked `path` for `setting`: an `.app` bundle becomes an app,
    /// an executable a command. `Err` says why the path can't be a tool (it
    /// doesn't exist, isn't executable, isn't a real bundle); `Ok(None)`
    /// when it is already the setting or the form can't save. Reads the
    /// file's metadata.
    pub fn browse(&mut self, setting: ToolSetting, path: &Path) -> Result<Option<Change>, String> {
        let choice = shelbi_state::tools::choice_from_path(path)?;
        Ok(self.choose_tool(setting, Some(choice)))
    }

    /// The `shell:` setting as shown: the one being saved, else the file's.
    pub fn shell_setting(&self) -> Option<&str> {
        match &self.pending {
            Some(Change::Shell(shell)) => shell.as_deref(),
            _ => self.saved.as_ref().and_then(|p| p.shell.as_deref()),
        }
    }

    /// The Default shell's choices (Windows only: [`shells::offers_setting`]).
    pub fn shell_picker(&self) -> ShellPicker {
        ShellPicker {
            installed: self.detected.shells.clone(),
            default: self.detected.default_shell.clone(),
            current: self.shell_setting().map(str::to_string),
        }
    }

    /// Pick a Default shell entry: the change to write, or `None` when it is
    /// already what's shown, it is the missing setting itself, or the form
    /// can't save. Picking the shell the default runs while unset saves
    /// nothing either.
    pub fn choose_shell(&mut self, entry: &ShellEntry) -> Option<Change> {
        if !self.editable() {
            return None;
        }
        let picker = self.shell_picker();
        if picker.entries().get(picker.selected()) == Some(entry) {
            return None;
        }
        let change = match entry {
            ShellEntry::Default(_) => Change::Shell(None),
            ShellEntry::Shell(kind) => Change::Shell(Some(kind.id().to_string())),
            ShellEntry::Missing(_) => return None,
        };
        self.cancel_edit();
        self.begin(change)
    }

    /// Step the Default shell `steps` entries along the installed shells,
    /// wrapping (the TUI's ⏎ and ←/→). From a missing shell, → goes to the
    /// first and ← to the last.
    pub fn step_shell(&mut self, steps: isize) -> Option<Change> {
        let picker = self.shell_picker();
        let entries = picker.entries();
        let current = entries.get(picker.selected()).cloned();
        let choices: Vec<ShellEntry> =
            entries.into_iter().filter(|e| !matches!(e, ShellEntry::Missing(_))).collect();
        let n = choices.len() as isize;
        if n == 0 {
            return None;
        }
        let next = match current.and_then(|c| choices.iter().position(|e| *e == c)) {
            Some(i) => (i as isize + steps).rem_euclid(n),
            None if steps < 0 => n - 1,
            None => 0,
        };
        let entry = choices[next as usize].clone();
        self.choose_shell(&entry)
    }

    /// What Shelbi runs without the override.
    pub fn fallback_editor(&self) -> (String, EditorSource) {
        shelbi_state::resolve_editor_source(None, self.env_editor.as_deref())
    }

    /// Pick a mode, each mode's theme kept: the change to write, or `None`
    /// when it is already the one shown or the form can't save.
    pub fn choose_mode(&mut self, mode: ThemePreference, env: &Environment) -> Option<Change> {
        if !self.editable() || self.mode(env) == mode {
            return None;
        }
        self.begin(Change::Theme(self.client_theme().with_mode(mode)))
    }

    /// Keep a theme setting from the list (a mode, and a theme per mode):
    /// the change to write, or `None` when the file already says it or the
    /// form can't save.
    pub fn choose_client_theme(&mut self, theme: ClientTheme) -> Option<Change> {
        let saved = self.saved.as_ref()?.theme;
        if !self.editable() || saved == theme {
            return None;
        }
        self.begin(Change::Theme(theme))
    }

    /// The mode `steps` places from the shown one, wrapping (a segmented
    /// control's ←/→), Omarchy among them where it runs.
    pub fn step_mode(&mut self, steps: isize, env: &Environment) -> Option<Change> {
        let modes = modes(env.omarchy.is_some());
        let at = modes.iter().position(|t| *t == self.mode(env)).unwrap_or(0) as isize;
        let next = modes[(at + steps).rem_euclid(modes.len() as isize) as usize];
        self.choose_mode(next, env)
    }

    /// Pick an app icon: the change to write, or `None` when it is already
    /// the file's or the form can't save.
    pub fn choose_app_icon(&mut self, icon: AppIcon) -> Option<Change> {
        if !self.editable() || self.app_icon() == icon {
            return None;
        }
        self.begin(Change::AppIcon(icon))
    }

    /// The app icon `steps` places from the shown one, wrapping (a
    /// segmented control's ←/→), in [`AppIcon::ALL`]'s order.
    pub fn step_app_icon(&mut self, steps: isize) -> Option<Change> {
        let all = AppIcon::ALL;
        let at = all.iter().position(|i| *i == self.app_icon()).unwrap_or(0) as isize;
        self.choose_app_icon(all[(at + steps).rem_euclid(all.len() as isize) as usize])
    }

    /// Start typing the editor command, from the shown override.
    pub fn begin_edit(&mut self) -> bool {
        self.begin_edit_tool(ToolSetting::Editor)
    }

    /// Start typing a command line for `setting` ("Other command…"), from
    /// its command (empty for an app or the default).
    pub fn begin_edit_tool(&mut self, setting: ToolSetting) -> bool {
        if !self.editable() {
            return false;
        }
        let text = self.tool(setting).and_then(ToolChoice::command).unwrap_or("");
        self.draft = Some(LineInput::new(text));
        self.draft_for = Some(Typing::Tool(setting));
        self.draft_error = None;
        true
    }

    /// What the field being typed is for.
    pub fn typing(&self) -> Option<Typing> {
        self.draft.as_ref().and(self.draft_for)
    }

    /// The tool the command being typed is for.
    pub fn draft_setting(&self) -> Option<ToolSetting> {
        match self.typing()? {
            Typing::Tool(setting) => Some(setting),
            Typing::TailscaleTag => None,
        }
    }

    /// Why the typed tag wasn't taken; typing goes on until it is, or is
    /// put back.
    pub fn draft_error(&self) -> Option<&str> {
        self.draft_error.as_deref()
    }

    /// The field being typed, if it is.
    pub fn draft(&self) -> Option<&LineInput> {
        self.draft.as_ref()
    }

    pub fn draft_mut(&mut self) -> Option<&mut LineInput> {
        self.draft.as_mut()
    }

    /// What committing the typed text would save (a tag as typed, whether
    /// or not Tailscale could have it).
    fn typed(&self) -> Option<Change> {
        let text = self.draft.as_ref()?.text();
        Some(match self.draft_for.unwrap_or(Typing::Tool(ToolSetting::Editor)) {
            Typing::Tool(setting) => Change::tool(setting, normalize_editor(&text).map(ToolChoice::Command)),
            Typing::TailscaleTag => {
                Change::TailscaleTag(shelbi_state::parse_tailscale_tag(&text).unwrap_or(text))
            }
        })
    }

    /// Whether `change` is what the page shows already.
    fn shows(&self, change: &Change) -> bool {
        match change {
            Change::Editor(choice) => choice.as_ref() == self.tool(ToolSetting::Editor),
            Change::DiffTool(choice) => choice.as_ref() == self.tool(ToolSetting::DiffTool),
            Change::Shell(shell) => shell.as_deref() == self.shell_setting(),
            Change::TailscaleEnabled(on) => *on == self.tailscale().enabled(),
            Change::TailscaleSsh(on) => *on == self.tailscale().ssh(),
            Change::TailscaleTag(tag) => tag == self.tailscale().tag(),
            Change::Theme(theme) => *theme == self.client_theme(),
            Change::AppIcon(icon) => *icon == self.app_icon(),
        }
    }

    /// Whether the typed text differs from the saved setting (unsaved).
    pub fn dirty(&self) -> bool {
        self.typed().is_some_and(|change| !self.shows(&change))
    }

    /// Stop typing and keep the saved setting.
    pub fn cancel_edit(&mut self) {
        self.draft = None;
        self.draft_for = None;
        self.draft_error = None;
    }

    /// Commit what was typed: the change to write, or `None` when it equals
    /// the saved setting. Typing stops either way, except on a tag Tailscale
    /// couldn't have, which stays with why ([`Self::draft_error`]). Blank
    /// clears the setting.
    pub fn commit_edit(&mut self) -> Option<Change> {
        if self.typing() == Some(Typing::TailscaleTag) {
            let text = self.draft.as_ref()?.text();
            if let Err(e) = shelbi_state::parse_tailscale_tag(&text) {
                self.draft_error = Some(e);
                return None;
            }
        }
        let change = self.typed()?;
        self.cancel_edit();
        if !self.editable() || self.shows(&change) {
            return None;
        }
        self.begin(change)
    }

    // --- Tailscale ---------------------------------------------------------

    /// The `tailscale:` block as shown: with the change being saved, else the
    /// file's.
    pub fn tailscale(&self) -> TailscaleConfig {
        let mut tailscale = self.saved.as_ref().map(|p| p.tailscale.clone()).unwrap_or_default();
        if let Some(change) = &self.pending {
            change.apply_tailscale(&mut tailscale);
        }
        tailscale
    }

    /// A look for Tailscale landed ([`super::tailscale::read`]).
    pub fn set_found(&mut self, found: Tailscale) {
        // With the setting off nothing was asked, so what Tailscale last said
        // stands: turning it back on shows that until the next look.
        let known = matches!(self.tailscale, Some(Tailscale::NotRunning | Tailscale::Running));
        if found == Tailscale::Installed && known && !self.tailscale().enabled() {
            return;
        }
        self.tailscale = Some(found);
    }

    /// Whether this computer uses Tailscale: the setting is on and it's
    /// running. Settings ▸ Workspaces points at its settings only then.
    pub fn tailscale_in_use(&self) -> bool {
        self.tailscale == Some(Tailscale::Running) && self.tailscale().enabled()
    }

    /// How the Tailscale group shows; `None` (nothing) until the config and
    /// the first look for Tailscale are in.
    pub fn tailscale_group(&self) -> Option<Group> {
        self.saved.as_ref()?;
        Some(Group::of(self.tailscale().enabled(), self.tailscale?))
    }

    /// "Use Tailscale for machine status" was flipped: the change to write,
    /// or `None` when there's no Tailscale to use or the form can't save.
    pub fn toggle_tailscale(&mut self) -> Option<Change> {
        self.set_tailscale_enabled(!self.tailscale().enabled())
    }

    /// Turn it on or off: the change to write, as [`Self::toggle_tailscale`].
    pub fn set_tailscale_enabled(&mut self, on: bool) -> Option<Change> {
        let change = Change::TailscaleEnabled(on);
        let usable = self.tailscale_group().is_some_and(|g| g != Group::NotFound);
        if !usable || !self.editable() || self.shows(&change) {
            return None;
        }
        self.cancel_edit();
        self.begin(change)
    }

    /// "Connect with Tailscale SSH" was flipped: the change to write, or
    /// `None` while the switch isn't shown or the form can't save.
    pub fn toggle_tailscale_ssh(&mut self) -> Option<Change> {
        self.set_tailscale_ssh(!self.tailscale().ssh())
    }

    /// Turn it on or off: the change to write, as
    /// [`Self::toggle_tailscale_ssh`].
    pub fn set_tailscale_ssh(&mut self, on: bool) -> Option<Change> {
        let change = Change::TailscaleSsh(on);
        if self.tailscale_group() != Some(Group::On) || !self.editable() || self.shows(&change) {
            return None;
        }
        self.cancel_edit();
        self.begin(change)
    }

    /// Start typing the Shelbi tag, from the one shown.
    pub fn begin_edit_tag(&mut self) -> bool {
        if !self.editable() || self.tailscale_group() != Some(Group::On) {
            return false;
        }
        self.draft = Some(LineInput::new(self.tailscale().tag()));
        self.draft_for = Some(Typing::TailscaleTag);
        self.draft_error = None;
        true
    }

    /// Clear the editor setting, so the fallback applies.
    pub fn clear_editor(&mut self) -> Option<Change> {
        self.clear_tool(ToolSetting::Editor)
    }

    /// Clear `setting`, so its fallback applies.
    pub fn clear_tool(&mut self, setting: ToolSetting) -> Option<Change> {
        self.cancel_edit();
        if !self.editable() || self.tool(setting).is_none() {
            return None;
        }
        self.begin(Change::tool(setting, None))
    }

    /// Write `change` again, after a write of it failed (Retry): the change,
    /// or `None` when the page shows it already or can't save.
    pub fn retry(&mut self, change: Change) -> Option<Change> {
        if !self.editable() || self.shows(&change) {
            return None;
        }
        self.cancel_edit();
        self.begin(change)
    }

    fn begin(&mut self, change: Change) -> Option<Change> {
        self.pending = Some(change.clone());
        self.status = SaveStatus::Saving;
        Some(change)
    }

    /// The write landed. On success the form holds what was written and
    /// returns the TUI's theme now in effect (for the client to apply); on
    /// failure the controls go back to what the file holds and the status
    /// says why.
    pub fn saved_result(&mut self, result: Result<UserConfig, String>) -> Option<ClientTheme> {
        self.pending.take()?;
        match result {
            Ok(cfg) => {
                let prefs = Preferences::from_config(&cfg);
                let theme = prefs.theme;
                self.saved = Some(prefs);
                self.status = SaveStatus::Saved;
                Some(theme)
            }
            Err(e) => {
                self.status = SaveStatus::Failed(e);
                None
            }
        }
    }

    /// Forget the save status (a new visit to the page).
    pub fn clear_status(&mut self) {
        if self.pending.is_none() {
            self.status = SaveStatus::Idle;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A machine without Omarchy, so the default theme is Roadster.
    const OFF_OMARCHY: Environment = Environment { omarchy: None, system_is_dark: None };

    fn loaded(theme: ThemePreference, editor: Option<&str>, env: Option<&str>) -> GeneralForm {
        let mut f = GeneralForm::default();
        f.load(
            Ok(Preferences {
                theme: ClientTheme::roadster(theme),
                editor: editor.map(ToolChoice::from),
                ..Preferences::default()
            }),
            env.map(str::to_string),
        );
        f
    }

    fn written(theme: ThemePreference, editor: Option<&str>) -> UserConfig {
        let mut cfg = UserConfig {
            editor: editor.map(ToolChoice::from),
            ..UserConfig::default()
        };
        Change::Theme(ClientTheme::roadster(theme)).apply(&mut cfg);
        cfg
    }

    #[test]
    fn a_mode_shows_pending_then_saved_and_a_failure_goes_back() {
        let mut f = loaded(ThemePreference::Auto, None, None);
        assert_eq!(f.choose_mode(ThemePreference::Auto, &OFF_OMARCHY), None, "already the file's");
        assert_eq!(f.choose_mode(ThemePreference::Light, &OFF_OMARCHY), Some(Change::Theme(ClientTheme::roadster(ThemePreference::Light))));
        assert_eq!((f.mode(&OFF_OMARCHY), f.status()), (ThemePreference::Light, &SaveStatus::Saving));
        assert_eq!(f.step_mode(1, &OFF_OMARCHY), None, "one save at a time");
        assert_eq!(
            f.saved_result(Ok(written(ThemePreference::Light, None))),
            Some(ClientTheme::roadster(ThemePreference::Light))
        );
        assert_eq!((f.mode(&OFF_OMARCHY), f.status()), (ThemePreference::Light, &SaveStatus::Saved));

        assert!(f.step_mode(1, &OFF_OMARCHY).is_some(), "Light steps to Dark");
        assert_eq!(f.mode(&OFF_OMARCHY), ThemePreference::Dark);
        assert_eq!(f.saved_result(Err("disk full".into())), None);
        assert_eq!(f.mode(&OFF_OMARCHY), ThemePreference::Light, "a failed save doesn't look saved");
        assert_eq!(f.status(), &SaveStatus::Failed("disk full".into()));
        f.choose_mode(ThemePreference::Dark, &OFF_OMARCHY);
        f.saved_result(Ok(written(ThemePreference::Dark, None)));
        assert_eq!(f.step_mode(1, &OFF_OMARCHY), Some(Change::Theme(ClientTheme::roadster(ThemePreference::Auto))), "Dark wraps to Auto off Omarchy");
    }

    /// The default mode and the modes stepped through come from the
    /// environment passed in, never from the machine the test runs on.
    #[test]
    fn the_default_mode_and_the_steps_follow_the_environment() {
        let on_omarchy = Environment {
            omarchy: crate::theme::catalog::palette("nord").map(|p| p.colors()),
            system_is_dark: None,
        };
        let mut f = GeneralForm::default();
        f.load(Ok(Preferences::default()), None);
        assert_eq!(f.mode(&OFF_OMARCHY), ThemePreference::Auto);
        assert_eq!(f.mode(&on_omarchy), ThemePreference::Omarchy);
        assert_eq!(f.choose_mode(ThemePreference::Omarchy, &on_omarchy), None, "already the default there");
        // Dark steps to Omarchy where it runs, and wraps to Auto elsewhere.
        f.choose_mode(ThemePreference::Dark, &OFF_OMARCHY);
        f.saved_result(Ok(written(ThemePreference::Dark, None)));
        assert_eq!(f.clone().step_mode(1, &OFF_OMARCHY), Some(Change::Theme(ClientTheme::roadster(ThemePreference::Auto))));
        assert_eq!(f.mode(&on_omarchy), ThemePreference::Dark);
        let next = f.step_mode(1, &on_omarchy).expect("a change");
        assert_eq!(f.mode(&on_omarchy), ThemePreference::Omarchy, "{next:?}");
    }

    /// Switching the mode keeps each mode's theme: only the mode moves.
    #[test]
    fn a_mode_keeps_each_modes_theme() {
        let mut f = GeneralForm::default();
        let pal = |id| crate::theme::ThemeChoice::parse(id).unwrap();
        let themes = ClientTheme::roadster(ThemePreference::Light)
            .with_slot(crate::theme::Appearance::Light, pal("white"))
            .with_slot(crate::theme::Appearance::Dark, pal("nord"));
        f.load(Ok(Preferences { theme: themes, ..Preferences::default() }), None);
        assert_eq!(f.choose_mode(ThemePreference::Dark, &OFF_OMARCHY), Some(Change::Theme(themes.with_mode(ThemePreference::Dark))));
        let mut cfg = UserConfig::default();
        Change::Theme(themes.with_mode(ThemePreference::Dark)).apply(&mut cfg);
        assert_eq!(
            (cfg.tui.appearance, cfg.tui.light_theme.as_deref(), cfg.tui.dark_theme.as_deref(), cfg.tui.theme.as_deref()),
            (Some(ThemePreference::Dark), Some("white"), Some("nord"), None)
        );
    }

    #[test]
    fn the_editor_commits_on_purpose_and_clearing_restores_the_fallback() {
        let mut f = loaded(ThemePreference::Dark, None, Some("nvim"));
        assert_eq!(f.effective_editor(), ("nvim".to_string(), EditorSource::Env));
        assert!(f.begin_edit());
        for c in "  code --wait ".chars() {
            f.draft_mut().unwrap().insert(c);
        }
        assert!(f.dirty(), "typed, not saved");
        assert_eq!(f.editor(), None, "typing doesn't save");
        assert_eq!(f.commit_edit(), Some(Change::Editor(Some("code --wait".into()))));
        assert!(!f.dirty());
        f.saved_result(Ok(written(ThemePreference::Dark, Some("code --wait"))));
        assert_eq!(f.effective_editor(), ("code --wait".to_string(), EditorSource::Config));
        assert_eq!(f.fallback_editor(), ("nvim".to_string(), EditorSource::Env));

        // The same text again saves nothing; blank clears.
        f.begin_edit();
        assert_eq!(f.commit_edit(), None);
        f.begin_edit();
        f.draft_mut().unwrap().clear();
        assert_eq!(f.commit_edit(), Some(Change::Editor(None)));
        f.saved_result(Ok(written(ThemePreference::Dark, None)));
        assert_eq!(f.clear_editor(), None, "nothing to clear");

        let mut f = loaded(ThemePreference::Dark, Some("hx"), None);
        assert_eq!(f.clear_editor(), Some(Change::Editor(None)));
        assert_eq!(f.effective_editor(), ("vim".to_string(), EditorSource::Default), "pending shows the fallback");
        f.saved_result(Err("read-only".into()));
        assert_eq!(f.editor(), Some("hx"), "the failed clear didn't happen");
    }

    #[test]
    fn an_unreadable_file_takes_no_edits_and_a_load_waits_for_the_save() {
        let mut f = GeneralForm::default();
        assert!(!f.editable(), "not read yet");
        f.load(Err("bad indent".into()), None);
        assert_eq!(f.unreadable(), Some("bad indent"));
        assert_eq!(f.choose_mode(ThemePreference::Light, &OFF_OMARCHY), None);
        assert!(!f.begin_edit());

        let mut f = loaded(ThemePreference::Auto, None, None);
        f.choose_mode(ThemePreference::Dark, &OFF_OMARCHY);
        // A read that started before the write lands after it: ignored.
        f.load(Ok(Preferences::default()), None);
        assert_eq!(f.mode(&OFF_OMARCHY), ThemePreference::Dark);
        f.saved_result(Ok(written(ThemePreference::Dark, None)));
        // An external edit read later is taken.
        f.load(
            Ok(Preferences {
                theme: ClientTheme::roadster(ThemePreference::Light),
                editor: Some("zed".into()),
                ..Preferences::default()
            }),
            None,
        );
        assert_eq!((f.mode(&OFF_OMARCHY), f.editor()), (ThemePreference::Light, Some("zed")));
    }

    /// A theme kept from the list saves it in its mode's slot and keeps
    /// the mode; keeping the file's own theme writes nothing.
    #[test]
    fn a_listed_theme_saves_its_slot_and_keeps_the_mode() {
        let mut f = loaded(ThemePreference::Light, None, None);
        let tokyo = ClientTheme::roadster(ThemePreference::Light)
            .with_slot(crate::theme::Appearance::Dark, crate::theme::ThemeChoice::parse("tokyo-night").unwrap());
        assert_eq!(f.choose_client_theme(ClientTheme::roadster(ThemePreference::Light)), None, "the file's");
        assert_eq!(f.choose_client_theme(tokyo), Some(Change::Theme(tokyo)));
        assert_eq!(f.client_theme(), tokyo, "shown pending");
        assert_eq!(f.choose_client_theme(ClientTheme::roadster(ThemePreference::Dark)), None, "one save at a time");
        let mut cfg = UserConfig::default();
        Change::Theme(tokyo).apply(&mut cfg);
        assert_eq!(cfg.tui.dark_theme.as_deref(), Some("tokyo-night"));
        assert_eq!(cfg.tui.light_theme.as_deref(), Some("roadster"));
        assert_eq!(cfg.tui.appearance, Some(ThemePreference::Light));
        assert_eq!(f.saved_result(Ok(cfg)), Some(tokyo));
        assert_eq!(f.client_theme(), tokyo);
    }

    #[test]
    fn a_change_touches_only_its_key() {
        let mut cfg = UserConfig {
            editor: Some("hx".into()),
            ..UserConfig::default()
        };
        cfg.desktop.terminal_font_size = Some(15);
        cfg.desktop.theme = Some("nord".into());
        Change::Theme(ClientTheme::roadster(ThemePreference::Light)).apply(&mut cfg);
        let tui = |cfg: &UserConfig| ClientTheme::from_config(cfg, ThemeClient::Tui).0;
        let light = ClientTheme::roadster(ThemePreference::Light);
        assert_eq!((tui(&cfg), cfg.editor.as_ref()), (light, Some(&"hx".into())));
        assert_eq!(cfg.desktop.theme.as_deref(), Some("nord"), "the desktop's theme is its own");
        Change::Editor(None).apply(&mut cfg);
        assert_eq!((tui(&cfg), cfg.editor.as_ref()), (light, None));
        Change::DiffTool(Some("difft".into())).apply(&mut cfg);
        assert_eq!((cfg.editor.as_ref(), cfg.diff_tool.as_ref()), (None, Some(&"difft".into())));
        assert_eq!(cfg.desktop.terminal_font_size, Some(15));
        Change::AppIcon(AppIcon::RacingS).apply(&mut cfg);
        assert_eq!(cfg.desktop.app_icon, Some(AppIcon::RacingS));
        assert_eq!((cfg.diff_tool.as_ref(), cfg.desktop.terminal_font_size), (Some(&"difft".into()), Some(15)));
    }

    #[test]
    fn an_app_icon_shows_pending_then_saved_and_steps_wrap() {
        let mut f = loaded(ThemePreference::Auto, None, None);
        assert_eq!(f.app_icon(), AppIcon::CommandGrille, "unset is Command Grille");
        assert_eq!(f.choose_app_icon(AppIcon::CommandGrille), None, "already the file's");
        assert_eq!(f.step_app_icon(-1), Some(Change::AppIcon(AppIcon::RetroRacingS)), "← wraps to the last");
        assert_eq!((f.app_icon(), f.status()), (AppIcon::RetroRacingS, &SaveStatus::Saving));
        assert_eq!(f.choose_app_icon(AppIcon::Retro), None, "one save at a time");
        let mut cfg = UserConfig::default();
        cfg.desktop.app_icon = Some(AppIcon::RetroRacingS);
        f.saved_result(Ok(cfg));
        assert_eq!((f.app_icon(), f.status()), (AppIcon::RetroRacingS, &SaveStatus::Saved));
        assert_eq!(f.step_app_icon(1), Some(Change::AppIcon(AppIcon::CommandGrille)), "→ wraps to the first");
        // A failed write goes back to what the file holds.
        f.saved_result(Err("disk full".into()));
        assert_eq!(f.app_icon(), AppIcon::RetroRacingS);
    }

    fn detected() -> DetectedTools {
        let cli = |name: &str, command: &str| ToolOption {
            name: name.into(),
            kind: ToolKind::Cli,
            choice: command.into(),
            app_path: None,
        };
        let app = |name: &str, path: &str| ToolOption {
            name: name.into(),
            kind: ToolKind::App,
            choice: ToolChoice::app(path),
            app_path: Some(path.into()),
        };
        DetectedTools {
            editors: vec![cli("Neovim", "nvim"), cli("Helix", "hx"), app("Zed", "/Applications/Zed.app")],
            diff_tools: vec![cli("Difftastic", "difft"), app("Kaleidoscope", "/Applications/Kaleidoscope.app")],
            git_difftool: Some("vimdiff".into()),
            ..DetectedTools::default()
        }
    }

    fn entry_labels(p: &ToolPicker) -> Vec<String> {
        p.entries().iter().map(|e| e.label(p.setting)).collect()
    }

    #[test]
    fn a_picker_groups_the_installed_tools_and_marks_the_current_one() {
        let mut f = loaded(ThemePreference::Dark, None, Some("nvim"));
        f.set_detected(detected());
        let p = f.picker(ToolSetting::Editor);
        assert_eq!(
            entry_labels(&p),
            ["Default ($EDITOR or vim)", "Neovim", "Helix", "Zed", "Browse…", "Other command…"]
        );
        assert_eq!((p.cli.len(), p.apps.len(), p.custom.as_ref()), (2, 1, None));
        assert_eq!((p.selected(), p.current_label().as_str()), (0, "Default ($EDITOR or vim)"));
        assert_eq!(p.default_detail.as_deref(), Some("nvim, $EDITOR"));

        // Picking an app saves it at once and the picker shows it.
        let zed = p.entries()[3].clone();
        assert_eq!(f.choose_entry(ToolSetting::Editor, &zed), Some(Change::Editor(Some(ToolChoice::app("/Applications/Zed.app")))));
        assert_eq!(f.picker(ToolSetting::Editor).current_label(), "Zed", "pending shows the pick");
        f.saved_result(Ok(UserConfig { editor: Some(ToolChoice::app("/Applications/Zed.app")), ..UserConfig::default() }));
        assert_eq!(f.effective_editor(), ("Zed".to_string(), EditorSource::Config));
        assert_eq!(f.editor(), None, "an app has no command to type");
        assert_eq!(f.choose_entry(ToolSetting::Editor, &zed), None, "already the setting");
        assert_eq!(f.choose_entry(ToolSetting::Editor, &PickerEntry::Browse), None, "Browse asks for a path first");

        // A command the detection doesn't list is the custom entry.
        f.load(Ok(Preferences { editor: Some("code --wait".into()), ..Preferences::default() }), None);
        let p = f.picker(ToolSetting::Editor);
        assert_eq!(p.custom.as_ref().map(|c| c.name.as_str()), Some("Visual Studio Code"));
        assert_eq!(p.selected(), 4);
        assert_eq!(f.choose_entry(ToolSetting::Editor, &PickerEntry::Default), Some(Change::Editor(None)));
    }

    #[test]
    fn the_diff_tool_saves_like_the_editor_and_defaults_to_the_built_in_view() {
        let mut f = loaded(ThemePreference::Dark, Some("hx"), None);
        f.set_detected(detected());
        assert_eq!(f.effective_diff_tool(), "Shelbi's diff view");
        let p = f.picker(ToolSetting::DiffTool);
        assert_eq!(
            entry_labels(&p),
            ["Shelbi's diff view", "Git difftool (vimdiff)", "Difftastic", "Kaleidoscope", "Browse…", "Other command…"]
        );
        assert_eq!(p.selected(), 0);
        assert_eq!(p.default_detail, None);

        assert_eq!(f.choose_tool(ToolSetting::DiffTool, Some("difft".into())), Some(Change::DiffTool(Some("difft".into()))));
        assert_eq!(f.editor(), Some("hx"), "the editor is untouched");
        assert_eq!(f.choose_tool(ToolSetting::DiffTool, None), None, "one save at a time");
        f.saved_result(Err("read-only".into()));
        assert_eq!(f.diff_tool_choice(), None, "the failed save didn't happen");

        // Other command…: typed with flags, committed on purpose.
        assert!(f.begin_edit_tool(ToolSetting::DiffTool));
        assert_eq!(f.draft_setting(), Some(ToolSetting::DiffTool));
        f.draft_mut().unwrap().paste("nvim -d -R");
        assert!(f.dirty());
        assert_eq!(f.commit_edit(), Some(Change::DiffTool(Some("nvim -d -R".into()))));
        assert_eq!(f.draft_setting(), None);
        f.saved_result(Ok(UserConfig { diff_tool: Some("nvim -d -R".into()), ..UserConfig::default() }));
        assert_eq!(f.effective_diff_tool(), "nvim -d -R");
        assert_eq!(f.clear_tool(ToolSetting::DiffTool), Some(Change::DiffTool(None)));
    }

    #[test]
    fn builtin_and_git_read_as_their_entries_not_as_commands() {
        let saved = |value: &str| {
            let mut f = loaded(ThemePreference::Dark, None, None);
            f.set_detected(detected());
            assert!(f.choose_tool(ToolSetting::DiffTool, Some(value.into())).is_some());
            f.saved_result(Ok(UserConfig { diff_tool: Some(value.into()), ..UserConfig::default() }));
            f
        };
        let builtin = saved("builtin");
        assert_eq!(builtin.diff_tool_choice(), Some(&"builtin".into()));
        assert_eq!(builtin.effective_diff_tool(), "Shelbi's diff view");
        let p = builtin.picker(ToolSetting::DiffTool);
        assert_eq!((p.selected(), p.custom.clone()), (0, None), "the default entry, not a custom command");

        let git = saved("git");
        assert_eq!(git.effective_diff_tool(), "Git difftool (vimdiff)");
        let p = git.picker(ToolSetting::DiffTool);
        assert_eq!((p.selected(), p.custom.clone()), (1, None));
        assert_eq!(p.current, Some("git".into()));
    }

    #[test]
    fn browse_picks_an_app_or_a_program_and_says_why_not() {
        let dir = std::env::temp_dir().join(format!("shelbi-general-browse-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let app = dir.join("Fancy.app");
        std::fs::create_dir_all(app.join("Contents")).unwrap();
        std::fs::write(app.join("Contents/Info.plist"), "").unwrap();
        let exe = dir.join("mydiff");
        shelbi_state::test_support::write_executable(&exe, "#!/bin/sh\n");
        // Windows runs a file by its extension, not a mode bit.
        #[cfg(windows)]
        let exe = {
            let runnable = exe.with_extension("cmd");
            std::fs::rename(&exe, &runnable).unwrap();
            runnable
        };

        let mut f = loaded(ThemePreference::Dark, None, None);
        assert_eq!(
            f.browse(ToolSetting::Editor, &app),
            Ok(Some(Change::Editor(Some(ToolChoice::app(&app)))))
        );
        f.saved_result(Ok(UserConfig { editor: Some(ToolChoice::app(&app)), ..UserConfig::default() }));
        assert_eq!(f.picker(ToolSetting::Editor).current_label(), "Fancy");
        // A command runs through sh, so a Windows path's `\` comes quoted.
        let exe_choice = if cfg!(windows) {
            ToolChoice::Command(shelbi_core::shell_escape(&exe.to_string_lossy()))
        } else {
            ToolChoice::Command(exe.to_string_lossy().into_owned())
        };
        assert_eq!(f.browse(ToolSetting::DiffTool, &exe), Ok(Some(Change::DiffTool(Some(exe_choice)))));
        f.saved_result(Err("nope".into()));
        assert!(f.browse(ToolSetting::DiffTool, &dir.join("missing")).unwrap_err().contains("doesn't exist"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_typed_path_completes_like_a_shell() {
        let dir = std::env::temp_dir().join(format!("shelbi-general-complete-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        for app in ["Zed.app/Contents", "Zulu.app", "Xcode.app", "Utilities", ".hidden"] {
            std::fs::create_dir_all(dir.join(app)).unwrap();
        }
        std::fs::write(dir.join("zsh-tool"), "").unwrap();
        let at = |s: &str| format!("{}/{s}", dir.display());

        // One match: taken whole; a folder goes on into it, an app doesn't.
        let c = complete_path(&at("ut"));
        assert_eq!(c.text, at("Utilities/"));
        assert_eq!(complete_path(&at("Xc")).text, at("Xcode.app"));
        // Several: their common start (case-insensitive), every match listed.
        let c = complete_path(&at("z"));
        assert_eq!(c.matches.iter().map(|m| m.name.as_str()).collect::<Vec<_>>(), ["Zed.app", "zsh-tool", "Zulu.app"]);
        assert_eq!(c.text, at("z"), "no longer than what was typed");
        assert!(c.matches.iter().all(|m| !m.folder));
        assert_eq!(complete_path(&at("zE")).text, at("Zed.app"), "spelled as the entry is");
        // Hidden entries only on a leading dot; no folder, no matches.
        assert_eq!(complete_path(&at("")).matches.len(), 5);
        assert_eq!(complete_path(&at(".h")).text, at(".hidden/"));
        assert_eq!(complete_path("nvim"), PathCompletion { text: "nvim".into(), matches: Vec::new() });
        assert!(complete_path(&at("nothing/x")).matches.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn home_expands_only_at_the_start() {
        let home = if cfg!(windows) {
            shelbi_core::home_dir().unwrap()
        } else {
            std::path::PathBuf::from(std::env::var_os("HOME").unwrap())
        };
        assert_eq!(expand_home("~"), home);
        assert_eq!(expand_home("~/Applications/Zed.app"), home.join("Applications/Zed.app"));
        assert_eq!(expand_home("/a/~/b"), std::path::PathBuf::from("/a/~/b"));
        assert_eq!(expand_home("~other/x"), std::path::PathBuf::from("~other/x"));
    }

    #[test]
    fn the_line_input_edits_at_its_caret() {
        let mut l = LineInput::new("vim");
        l.home();
        l.insert('n');
        l.end();
        l.paste(" -p\nx");
        assert_eq!(l.text(), "nvim -p x");
        l.left();
        l.backspace();
        l.delete();
        assert_eq!((l.text().as_str(), l.caret()), ("nvim -p", 7));
        l.insert('\u{7}');
        assert_eq!(l.text(), "nvim -p", "control characters aren't typed");
    }

    #[test]
    fn labels() {
        assert_eq!(modes(false).iter().map(|m| mode_label(*m)).collect::<Vec<_>>(), ["Auto", "Light", "Dark"]);
        assert_eq!(SaveStatus::Saving.message().as_deref(), Some("Saving…"));
        assert_eq!(SaveStatus::Idle.message(), None);
        assert_eq!(source_label(EditorSource::Env), "$EDITOR");
        assert_eq!(normalize_editor("   "), None);
    }

    #[test]
    fn only_a_landed_write_is_saved_and_only_one_in_flight_is_saving() {
        let failed = SaveStatus::Failed("Permission denied".into());
        assert!(SaveStatus::Saved.is_saved());
        assert!(!SaveStatus::Saved.is_saving());
        assert!(SaveStatus::Saving.is_saving());
        assert!(!SaveStatus::Saving.is_saved());
        for quiet in [SaveStatus::Idle, failed] {
            assert!(!quiet.is_saved(), "{quiet:?} never reads as Saved");
            assert!(!quiet.is_saving(), "{quiet:?} isn't in flight");
        }
        // The TUI's line is unchanged.
        assert_eq!(SaveStatus::Saved.message().as_deref(), Some("Saved to ~/.shelbi/config.yaml"));
    }
    fn with_shells(shell: Option<&str>, default: &str) -> GeneralForm {
        let mut f = GeneralForm::default();
        f.load(Ok(Preferences { shell: shell.map(str::to_string), ..Preferences::default() }), None);
        let installed = |kind, path: &str| InstalledShell { kind, path: PathBuf::from(path) };
        f.set_detected(DetectedTools {
            shells: vec![
                installed(ShellKind::Pwsh, r"C:\Program Files\PowerShell\7\pwsh.exe"),
                installed(ShellKind::WindowsPowerShell, r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe"),
                installed(ShellKind::GitBash, r"C:\Program Files\Git\bin\bash.exe"),
            ],
            default_shell: Some(default.into()),
            ..DetectedTools::default()
        });
        f
    }

    fn shell_labels(p: &ShellPicker) -> Vec<String> {
        p.entries().iter().map(ShellEntry::label).collect()
    }

    #[test]
    fn the_default_shell_lists_the_installed_shells_and_the_default_is_one_of_them() {
        let mut f = with_shells(None, r"C:\Program Files\PowerShell\7\pwsh.exe");
        let p = f.shell_picker();
        assert_eq!(shell_labels(&p), ["PowerShell 7 (pwsh)", "Windows PowerShell 5.1", "Git Bash"]);
        assert_eq!(p.current_label(), "PowerShell 7 (pwsh)", "unset shows what the default runs");
        assert_eq!(p.notice(), None);
        assert_eq!(f.choose_shell(&ShellEntry::Shell(ShellKind::Pwsh)), None, "already what runs");

        let change = f.choose_shell(&ShellEntry::Shell(ShellKind::GitBash));
        assert_eq!(change, Some(Change::Shell(Some("git-bash".into()))));
        assert_eq!(f.shell_picker().current_label(), "Git Bash", "pending shows the pick");
        f.saved_result(Ok(UserConfig { shell: Some("git-bash".into()), ..UserConfig::default() }));
        assert_eq!(f.shell_setting(), Some("git-bash"));

        // A failed save goes back to the file's.
        assert!(f.choose_shell(&ShellEntry::Shell(ShellKind::WindowsPowerShell)).is_some());
        f.saved_result(Err("Couldn't save config.yaml: denied".into()));
        assert_eq!(f.shell_picker().current_label(), "Git Bash");

        // The bare `powershell.exe` default is the installed one.
        let f = with_shells(None, "powershell.exe");
        assert_eq!(f.shell_picker().current_label(), "Windows PowerShell 5.1");
    }

    #[test]
    fn a_default_that_is_no_listed_shell_leads_the_list() {
        let mut f = with_shells(Some("git-bash"), r"C:\tools\nu.exe");
        let p = f.shell_picker();
        assert_eq!(shell_labels(&p)[0], "Default (nu.exe)");
        assert_eq!(p.current_label(), "Git Bash");
        assert_eq!(f.choose_shell(&ShellEntry::Default("nu.exe".into())), Some(Change::Shell(None)));
    }

    #[test]
    fn an_uninstalled_shell_shows_as_missing_with_a_notice() {
        let mut f = with_shells(Some("wsl"), r"C:\Program Files\PowerShell\7\pwsh.exe");
        let p = f.shell_picker();
        assert_eq!(shell_labels(&p).last().map(String::as_str), Some("WSL (not installed)"));
        assert_eq!(p.current_label(), "WSL (not installed)");
        assert_eq!(
            p.notice().as_deref(),
            Some("WSL isn't installed, so Shelbi is using PowerShell 7 (pwsh) instead. Choose another in Shelbi's Tools settings.")
        );
        assert_eq!(f.choose_shell(&ShellEntry::Missing("WSL".into())), None);
        assert!(f.choose_shell(&ShellEntry::Shell(ShellKind::Pwsh)).is_some(), "picking the default's shell saves it");

        // Stepping from a missing shell lands on an installed one.
        let mut f = with_shells(Some("wsl"), r"C:\Program Files\PowerShell\7\pwsh.exe");
        assert_eq!(f.step_shell(-1), Some(Change::Shell(Some("git-bash".into()))));
    }

    #[test]
    fn a_saved_shell_is_not_called_missing_before_detection() {
        let mut f = GeneralForm::default();
        f.load(Ok(Preferences { shell: Some("git-bash".into()), ..Preferences::default() }), None);
        assert_eq!(f.shell_picker().notice(), None, "nothing detected yet");
        // Detection that found no shells at all does say so.
        f.set_detected(DetectedTools { default_shell: Some("powershell.exe".into()), ..DetectedTools::default() });
        assert!(f.shell_picker().notice().is_some_and(|n| n.starts_with("Git Bash isn't installed")));
    }

    #[test]
    fn a_full_path_default_that_is_not_the_installed_one_is_its_own_entry() {
        let p = with_shells(None, r"D:\portable\pwsh.exe").shell_picker();
        assert_eq!(p.current_label(), "Default (pwsh.exe)");
    }

    #[test]
    fn stepping_the_default_shell_wraps_around_the_installed_shells() {
        let mut f = with_shells(None, r"C:\Program Files\PowerShell\7\pwsh.exe");
        assert_eq!(f.step_shell(1), Some(Change::Shell(Some("powershell".into()))));
        f.saved_result(Ok(UserConfig { shell: Some("powershell".into()), ..UserConfig::default() }));
        assert_eq!(f.step_shell(-2), Some(Change::Shell(Some("git-bash".into()))), "wraps");
        let mut none = GeneralForm::default();
        none.load(Ok(Preferences::default()), None);
        assert_eq!(none.step_shell(1), None, "nothing detected, nothing to step");
    }

    #[test]
    fn a_shell_change_touches_only_its_key() {
        let mut cfg = UserConfig { editor: Some("hx".into()), ..UserConfig::default() };
        Change::Shell(Some("cmd".into())).apply(&mut cfg);
        assert_eq!((cfg.shell.as_deref(), cfg.editor.as_ref()), (Some("cmd"), Some(&"hx".into())));
        Change::Shell(None).apply(&mut cfg);
        assert_eq!(cfg.shell, None);
    }
}
