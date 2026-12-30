//! `~/.shelbi/config.yaml` — per-user UI preferences. Distinct from
//! `~/.shelbi/shelbi.yaml` (the hub config's project index) so a future
//! `shelbi config reset` can wipe UI tweaks without nuking onboarding.
//!
//! Holds the Zen Mode toggle chord chosen by the first-run probe, the review
//! editor, the color theme, and the desktop app's own settings (`desktop:`).
//! Missing file → a new install's settings ([`UserConfig::new_install`]: the
//! `shelbi init` scaffold, theme dark, contrast 50 and a translucent desktop
//! window), and the first write of the file starts from that scaffold. In an
//! existing file a missing key keeps its built-in default (`zen_toggle =
//! AltZ`, `theme = auto`, contrast 0, an opaque window), so older partial
//! files keep loading and keep their look.

use std::fs;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use shelbi_core::Result;

use crate::keymap::KeyChord;
use crate::tools::{command_display_name, ToolChoice};
use crate::{atomic_write, ensure_dir, shelbi_home};

/// Path to `~/.shelbi/config.yaml` (or `$SHELBI_HOME/config.yaml`).
pub fn user_config_path() -> Result<PathBuf> {
    Ok(shelbi_home()?.join("config.yaml"))
}

/// Per-user UI preferences. Each block is optional so partial files don't
/// fail to load.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserConfig {
    #[serde(default)]
    pub keymap: Keymap,

    /// The editor the Workspace and Review views' "Edit in <editor>" opens
    /// on the worktree. Hub-wide (not per-project) so the choice follows the
    /// user across every project. A command line (`hx`, `code --wait`) runs
    /// in a pane; an app (`{ app: /Applications/Zed.app }`) opens the
    /// worktree in the app ([`ToolChoice`]). Unset falls back to `$EDITOR`,
    /// then `vim` ([`resolve_editor_choice`]). The label is the tool's name
    /// ([`ToolChoice::display_name`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub editor: Option<ToolChoice>,

    /// What View Diff shows over a branch's changes: `builtin` (Shelbi's own
    /// diff view, and what unset means), `git` (git's configured difftool,
    /// `diff.tool` / `diff.guitool`), a command line in a pane (`difft`, `nvim
    /// -d`) or an app (`{ app: /Applications/Kaleidoscope.app }`). A project's
    /// `review.diff_command` takes precedence. See
    /// [`crate::tools::diff_launch`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diff_tool: Option<ToolChoice>,

    /// Windows only: the Default shell new terminals run, by id (`pwsh`,
    /// `powershell`, `git-bash`, `cmd`, `wsl`; [`crate::shells::ShellKind`]).
    /// Unset is `$SHELBI_SHELL`, else PowerShell 7, else Windows PowerShell.
    /// Kept as written, so an id this build doesn't know still loads (and
    /// falls back with a notice). Ignored on macOS and Linux.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shell: Option<String>,

    /// The color theme as both clients shared it before each had its own
    /// (`theme: auto | dark | light`, top level). Only read now: a client
    /// whose own keys (`tui:` / `desktop:`, [`ThemeSetting`]) are both unset
    /// takes it, and the config upgrade moves it into both clients' keys and
    /// removes it (`shelbi_app::theme::resolve::migrate_legacy`). Nothing
    /// writes it.
    #[serde(rename = "theme", default, skip_serializing_if = "Option::is_none")]
    pub legacy_theme: Option<ThemePreference>,

    /// The TUI's settings (`tui:` block): its theme.
    #[serde(default, skip_serializing_if = "TuiConfig::is_empty")]
    pub tui: TuiConfig,

    /// Desktop app settings (`desktop:` block). Ignored by the CLI, and by
    /// the TUI but for `app_icon`, which its About draws, and `contrast`,
    /// which both clients share.
    #[serde(default, skip_serializing_if = "DesktopConfig::is_empty")]
    pub desktop: DesktopConfig,

    /// Where the command-line tools Shelbi depends on live when they aren't
    /// on the login shell's `PATH` (`tools:` block), set by the startup
    /// requirements check's Locate. Hub-wide: both clients and the daemon
    /// read it. See [`ToolPaths`].
    #[serde(default, skip_serializing_if = "ToolPaths::is_empty")]
    pub tools: ToolPaths,

    /// How Shelbi uses Tailscale (`tailscale:` block), on this machine for
    /// every project. See [`TailscaleConfig`].
    #[serde(default, skip_serializing_if = "TailscaleConfig::is_empty")]
    pub tailscale: TailscaleConfig,

    /// Simulators on this machine (`simulators:` block). See
    /// [`SimulatorsConfig`].
    #[serde(default, skip_serializing_if = "SimulatorsConfig::is_empty")]
    pub simulators: SimulatorsConfig,
}

/// The `simulators:` block: what running simulators on this machine needs,
/// for every project.
///
/// ```yaml
/// simulators:
///   limit: 2                                  # chosen when simulators are set up
///   idb_companion: /opt/idb/bin/idb_companion # for live iOS video and touch
/// ```
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SimulatorsConfig {
    /// How many may run at once, iOS and Android together. Unset means
    /// simulators aren't set up, and none starts: each takes gigabytes of
    /// memory, so the number is the user's to choose.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
    /// The `idb_companion` binary, with its `Resources` folder beside it.
    /// `$SHELBI_IDB_COMPANION` wins over it. Without one, iOS simulators show
    /// as screenshots.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idb_companion: Option<PathBuf>,
}

impl SimulatorsConfig {
    /// Whether nothing is set (so the block isn't written).
    pub fn is_empty(&self) -> bool {
        *self == SimulatorsConfig::default()
    }
}

/// The tag [`TailscaleConfig::tag`] means when none is set.
pub const DEFAULT_TAILSCALE_TAG: &str = "tag:shelbi";

/// The `tailscale:` block. Each key is written only when it differs from its
/// default, so a machine without Tailscale never has the block:
///
/// ```yaml
/// tailscale:
///   enabled: false       # only written when turned off
///   ssh: true            # only written when turned on
///   tag: tag:my-devices  # only written when changed
/// ```
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TailscaleConfig {
    /// "Use Tailscale for machine status". Unset is on (when Tailscale is
    /// found). Off means Shelbi never runs `tailscale`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    /// "Connect with Tailscale SSH". Unset is off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ssh: Option<bool>,
    /// The tag whose machines the picker lists first. Unset is
    /// [`DEFAULT_TAILSCALE_TAG`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tag: Option<String>,
}

impl TailscaleConfig {
    /// Whether nothing is set (so the block isn't written).
    pub fn is_empty(&self) -> bool {
        *self == TailscaleConfig::default()
    }

    /// Whether Shelbi may run `tailscale`.
    pub fn enabled(&self) -> bool {
        self.enabled.unwrap_or(true)
    }

    pub fn set_enabled(&mut self, on: bool) {
        self.enabled = (!on).then_some(false);
    }

    /// Whether to connect with Tailscale SSH where a machine offers it.
    /// Turning Tailscale off turns this off with it.
    pub fn ssh(&self) -> bool {
        self.enabled() && self.ssh.unwrap_or(false)
    }

    pub fn set_ssh(&mut self, on: bool) {
        self.ssh = on.then_some(true);
    }

    /// The Shelbi tag. A blank one is the default.
    pub fn tag(&self) -> &str {
        match self.tag.as_deref().map(str::trim) {
            Some(tag) if !tag.is_empty() => tag,
            _ => DEFAULT_TAILSCALE_TAG,
        }
    }

    pub fn set_tag(&mut self, tag: &str) {
        let tag = tag.trim();
        self.tag = (!tag.is_empty() && tag != DEFAULT_TAILSCALE_TAG).then(|| tag.to_string());
    }
}

/// A Shelbi tag as typed, in the form Tailscale writes it: `my-devices` is
/// `tag:my-devices`, and blank is [`DEFAULT_TAILSCALE_TAG`]. `Err` says why
/// Tailscale couldn't have such a tag.
pub fn parse_tailscale_tag(text: &str) -> std::result::Result<String, String> {
    let text = text.trim();
    if text.is_empty() {
        return Ok(DEFAULT_TAILSCALE_TAG.to_string());
    }
    let name = text.strip_prefix("tag:").unwrap_or(text);
    if !name.starts_with(|c: char| c.is_ascii_alphabetic()) {
        return Err(format!("A tag's name starts with a letter, like {DEFAULT_TAILSCALE_TAG}."));
    }
    if !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
        return Err(format!("A tag's name has only letters, numbers and dashes, like {DEFAULT_TAILSCALE_TAG}."));
    }
    Ok(format!("tag:{name}"))
}

/// The `tools:` block: a binary the user pointed Shelbi at, per tool, for a
/// tool installed outside the login shell's `PATH`:
///
/// ```yaml
/// tools:
///   gh: /Users/me/.local/opt/gh/bin/gh
/// ```
///
/// A set path counts as the tool for the startup requirements check, and its
/// directory joins the `PATH` Shelbi runs commands and agents under
/// ([`crate::tool_paths`]). `tailscale` is the exception: Shelbi runs it by
/// its path ([`crate::tailnet`]), and its directory stays off the `PATH`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolPaths {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gh: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claude: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub codex: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub brew: Option<PathBuf>,
    /// The `tailscale` CLI, or the macOS app's own binary. Set by hand only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tailscale: Option<PathBuf>,
}

impl ToolPaths {
    /// Whether no tool is set (so the block isn't written).
    pub fn is_empty(&self) -> bool {
        *self == ToolPaths::default()
    }

    /// The path set for the binary named `name` (`git`, `gh`, `claude`,
    /// `codex`, `brew`, `tailscale`).
    pub fn get(&self, name: &str) -> Option<&PathBuf> {
        match name {
            "git" => self.git.as_ref(),
            "gh" => self.gh.as_ref(),
            "claude" => self.claude.as_ref(),
            "codex" => self.codex.as_ref(),
            "brew" => self.brew.as_ref(),
            "tailscale" => self.tailscale.as_ref(),
            _ => None,
        }
    }

    /// Set (or, with `None`, clear) the path for the binary named `name`.
    /// An unknown name changes nothing.
    pub fn set(&mut self, name: &str, path: Option<PathBuf>) {
        let slot = match name {
            "git" => &mut self.git,
            "gh" => &mut self.gh,
            "claude" => &mut self.claude,
            "codex" => &mut self.codex,
            "brew" => &mut self.brew,
            "tailscale" => &mut self.tailscale,
            _ => return,
        };
        *slot = path;
    }

    /// Every set path whose directory belongs on the `PATH`. Not
    /// `tailscale`'s: it can be the macOS app's own binary, and an agent that
    /// ran `tailscale` from there would start the app.
    pub fn paths(&self) -> impl Iterator<Item = &PathBuf> {
        [&self.git, &self.gh, &self.claude, &self.codex, &self.brew].into_iter().flatten()
    }
}

/// A client's mode: its `appearance:` setting (and the legacy top-level
/// `theme:`, [`UserConfig::legacy_theme`]). `Light` and `Dark` paint that
/// mode's theme (`light_theme:` / `dark_theme:`); `Auto` follows the system
/// appearance where a client can read it (the desktop app) and is dark where
/// it can't (the TUI: terminals don't report their appearance); `Omarchy`
/// follows Omarchy's active theme, its palette and its mode.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ThemePreference {
    #[default]
    Auto,
    Dark,
    Light,
    Omarchy,
}

impl ThemePreference {
    /// True for [`ThemePreference::Auto`], the default.
    pub fn is_auto(&self) -> bool {
        matches!(self, ThemePreference::Auto)
    }
}

/// Which client a theme setting belongs to: each has its own (`tui:` and
/// `desktop:` in `config.yaml`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ThemeClient {
    Tui,
    Desktop,
}

impl ThemeClient {
    pub const ALL: [ThemeClient; 2] = [ThemeClient::Tui, ThemeClient::Desktop];

    /// Its block in `config.yaml` (`tui`, `desktop`).
    pub fn key(self) -> &'static str {
        match self {
            ThemeClient::Tui => "tui",
            ThemeClient::Desktop => "desktop",
        }
    }
}

/// One client's theme keys as written: `appearance` (the mode: `auto`,
/// `light`, `dark` or `omarchy`), `light_theme` and `dark_theme` (the theme
/// each mode paints: `roadster` or a theme's id, kept as written;
/// `shelbi_app::theme` reads them), and the legacy `theme` (the single
/// theme a client had before it had one per mode, only read now). Unset
/// keys take the defaults `shelbi_app::theme` gives them at read time,
/// never written into the file.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub struct ThemeSetting {
    pub theme: Option<String>,
    pub appearance: Option<ThemePreference>,
    pub light_theme: Option<String>,
    pub dark_theme: Option<String>,
}

impl ThemeSetting {
    /// Whether no key is set.
    pub fn is_empty(&self) -> bool {
        self.theme.is_none() && self.appearance.is_none() && self.light_theme.is_none() && self.dark_theme.is_none()
    }
}

/// The TUI's settings in `config.yaml` (`tui:`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TuiConfig {
    /// The TUI's single theme from before it had one per mode: `roadster`,
    /// `omarchy` or a theme's id. Only read now (`shelbi_app::theme` folds
    /// it into the mode and the slots); Settings writes `light_theme` /
    /// `dark_theme` and removes it.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "lenient_theme_id"
    )]
    pub theme: Option<String>,

    /// The TUI's mode: `auto` (its terminal's background, light or dark),
    /// `dark`, `light` or `omarchy` (Omarchy's active theme).
    /// Unset is the default (`omarchy` where Omarchy runs, else `auto`); a
    /// value it doesn't know is unset.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "lenient_appearance"
    )]
    pub appearance: Option<ThemePreference>,

    /// The theme light mode paints: `roadster` (unset) or a light theme's
    /// id. Kept as written: an id Shelbi doesn't know, or a dark theme's,
    /// falls back to Roadster at read time.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "lenient_theme_id"
    )]
    pub light_theme: Option<String>,

    /// The theme dark mode paints: `roadster` (unset) or a dark theme's id,
    /// as [`TuiConfig::light_theme`] is light mode's.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "lenient_theme_id"
    )]
    pub dark_theme: Option<String>,
}

impl TuiConfig {
    /// Whether no TUI setting is present (so the block isn't written).
    pub fn is_empty(&self) -> bool {
        self.theme.is_none() && self.appearance.is_none() && self.light_theme.is_none() && self.dark_theme.is_none()
    }
}

impl UserConfig {
    /// `client`'s own theme keys, as written (the legacy top-level `theme:`
    /// not consulted; `shelbi_app::theme` does that).
    pub fn theme_keys(&self, client: ThemeClient) -> ThemeSetting {
        match client {
            ThemeClient::Tui => ThemeSetting {
                theme: self.tui.theme.clone(),
                appearance: self.tui.appearance,
                light_theme: self.tui.light_theme.clone(),
                dark_theme: self.tui.dark_theme.clone(),
            },
            ThemeClient::Desktop => ThemeSetting {
                theme: self.desktop.theme.clone(),
                appearance: self.desktop.appearance,
                light_theme: self.desktop.light_theme.clone(),
                dark_theme: self.desktop.dark_theme.clone(),
            },
        }
    }

    /// Write `client`'s theme keys (`None` removes a key), touching no
    /// other client's.
    pub fn set_theme_keys(&mut self, client: ThemeClient, setting: ThemeSetting) {
        let ThemeSetting {
            theme,
            appearance,
            light_theme,
            dark_theme,
        } = setting;
        match client {
            ThemeClient::Tui => {
                self.tui.theme = theme;
                self.tui.appearance = appearance;
                self.tui.light_theme = light_theme;
                self.tui.dark_theme = dark_theme;
            }
            ThemeClient::Desktop => {
                self.desktop.theme = theme;
                self.desktop.appearance = appearance;
                self.desktop.light_theme = light_theme;
                self.desktop.dark_theme = dark_theme;
            }
        }
    }
}

/// A `theme:` id: any scalar, as text (`theme: 7` is the id `7`, which no
/// theme has, rather than a file that won't load); anything else is
/// ignored.
fn lenient_theme_id<'de, D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Option<String>, D::Error> {
    let value = yaml_serde::Value::deserialize(d)?;
    Ok(match value {
        yaml_serde::Value::String(s) => Some(s),
        yaml_serde::Value::Number(n) => Some(n.to_string()),
        yaml_serde::Value::Bool(b) => Some(b.to_string()),
        _ => None,
    })
}

/// `appearance`: `auto`, `dark`, `light` or `omarchy` (any case); anything
/// else is ignored rather than failing the whole file.
fn lenient_appearance<'de, D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Option<ThemePreference>, D::Error> {
    let value = yaml_serde::Value::deserialize(d)?;
    let Some(text) = value.as_str() else {
        return Ok(None);
    };
    Ok(match text.trim().to_ascii_lowercase().as_str() {
        "auto" => Some(ThemePreference::Auto),
        "dark" => Some(ThemePreference::Dark),
        "light" => Some(ThemePreference::Light),
        "omarchy" => Some(ThemePreference::Omarchy),
        _ => None,
    })
}

/// The desktop app's settings in `config.yaml`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DesktopConfig {
    /// The desktop app's single theme from before it had one per mode, as
    /// [`TuiConfig::theme`] is the TUI's. Only read now.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "lenient_theme_id"
    )]
    pub theme: Option<String>,

    /// The desktop app's mode: `auto` (the system appearance), `dark`,
    /// `light` or `omarchy`. Unset is the default (`omarchy` where Omarchy
    /// runs, else `auto`).
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "lenient_appearance"
    )]
    pub appearance: Option<ThemePreference>,

    /// The theme the desktop app's light mode paints, as
    /// [`TuiConfig::light_theme`] is the TUI's.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "lenient_theme_id"
    )]
    pub light_theme: Option<String>,

    /// The theme the desktop app's dark mode paints.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "lenient_theme_id"
    )]
    pub dark_theme: Option<String>,

    /// The `shelbi` CLI the desktop app runs, overriding its discovery (the
    /// login-shell `PATH`, then the Homebrew prefixes and `~/.cargo/bin`).
    /// A leading `~/` is expanded by the app. Unset means discover.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cli_path: Option<PathBuf>,

    /// Font family for the desktop app's terminals. Unset means the app's
    /// default (Geist Mono).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub terminal_font_family: Option<String>,

    /// Font size, in points, for the desktop app's terminals. Unset means the
    /// app's default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub terminal_font_size: Option<u16>,

    /// Whether Option acts as Meta in the desktop app's terminals (Option+B
    /// sends `ESC b`, for shell word motion and Claude Code's Option chords)
    /// instead of typing the keyboard layout's Option characters and dead
    /// keys (Option+E, E types `é`): `false` (the macOS default), `true`,
    /// `left`, or `right` (only that Option key is Meta), as in Ghostty.
    /// Unset means `false`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub option_as_meta: Option<OptionAsMeta>,

    /// When the desktop app's terminals show their scrollbar: `auto`
    /// (follow macOS's "Show scroll bars"), `scrolling` (only while
    /// scrolling or with the pointer at the edge), or `always` (whenever
    /// there is scrollback). Unset, or a value it doesn't know, means
    /// `auto`.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "lenient_scrollbar"
    )]
    pub terminal_scrollbar: Option<TerminalScrollbar>,

    /// Which system notifications the desktop app posts (`notifications:`).
    /// Every kind is on unless switched off.
    #[serde(default, skip_serializing_if = "DesktopNotifications::is_empty")]
    pub notifications: DesktopNotifications,

    /// The desktop app's terminal ANSI colors (`terminal_colors:`): a
    /// `#rrggbb` per color the user changed, regular and bold. Unset colors
    /// take the app's palette for the appearance, so only what was changed
    /// is written and the defaults can move.
    #[serde(default, skip_serializing_if = "TerminalColors::is_empty")]
    pub terminal_colors: TerminalColors,

    /// How opaque the desktop app's windows are, in percent: 100 is opaque
    /// and the app clamps lower values to its floor (30), so text stays
    /// readable. Below 100 the window's background surfaces (not its text)
    /// let the desktop show through. A fraction (`0.85`, Ghostty's
    /// `background-opacity` shape) reads as that percentage. Unset means
    /// 100.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "lenient_percent"
    )]
    pub window_opacity: Option<u8>,

    /// How much a translucent window blurs what shows through it: a blur
    /// radius in points, 0 (clear) to 50. Unset means 0.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "lenient_amount"
    )]
    pub window_blur: Option<u8>,

    /// How far apart the desktop app's surfaces and their text sit, in
    /// percent: 0 is the palette as designed and 100 the strongest step the
    /// app makes. Raising it darkens the backgrounds and brightens the text,
    /// icons and borders in the dark theme, and lightens the backgrounds and
    /// darkens the text in the light one. Out of range saturates (the app
    /// clamps to 100), and a fraction (`0.5`) reads as that percentage, as
    /// `window_opacity` does. Unset means 0, which isn't written.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "lenient_percent"
    )]
    pub contrast: Option<u8>,

    /// Which icon the desktop app wears in the Dock and its About, and the
    /// TUI's About draws: `command-grille`, `retro`, `racing-s` or
    /// `retro-racing-s`. Unset, or a value it doesn't know, means Command
    /// Grille (the app bundle's own icon).
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "lenient_app_icon"
    )]
    pub app_icon: Option<AppIcon>,

    /// Whether the desktop app brings back the previous session when it
    /// launches (`restore-session`): every window that was open, its
    /// project tabs and its shell tabs. Off, a launch opens one window
    /// (the launch window with no daemon running, else one on the launch
    /// project) and neither restores nor saves the window session, so what
    /// was saved stays as it was. Unset means on; only `false` is
    /// written.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restore_session: Option<bool>,
}

/// Which Option keys act as Meta in the desktop app's terminals
/// (`desktop.option_as_meta`). Written as a YAML bool or `left` / `right`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum OptionAsMeta {
    /// Neither: Option types characters and dead keys (`false`).
    #[default]
    Off,
    /// Both Option keys are Meta (`true`).
    Both,
    /// Only the left Option key is Meta; the right one types characters.
    Left,
    /// Only the right Option key is Meta; the left one types characters.
    Right,
}

impl Serialize for OptionAsMeta {
    fn serialize<S: serde::Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        match self {
            OptionAsMeta::Off => s.serialize_bool(false),
            OptionAsMeta::Both => s.serialize_bool(true),
            OptionAsMeta::Left => s.serialize_str("left"),
            OptionAsMeta::Right => s.serialize_str("right"),
        }
    }
}

impl<'de> Deserialize<'de> for OptionAsMeta {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        struct Visitor;
        impl serde::de::Visitor<'_> for Visitor {
            type Value = OptionAsMeta;

            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("true, false, left, or right")
            }

            fn visit_bool<E: serde::de::Error>(self, v: bool) -> std::result::Result<OptionAsMeta, E> {
                Ok(if v { OptionAsMeta::Both } else { OptionAsMeta::Off })
            }

            fn visit_str<E: serde::de::Error>(self, v: &str) -> std::result::Result<OptionAsMeta, E> {
                match v.trim().to_ascii_lowercase().as_str() {
                    "true" | "both" => Ok(OptionAsMeta::Both),
                    "false" => Ok(OptionAsMeta::Off),
                    "left" => Ok(OptionAsMeta::Left),
                    "right" => Ok(OptionAsMeta::Right),
                    other => Err(E::invalid_value(serde::de::Unexpected::Str(other), &self)),
                }
            }
        }
        d.deserialize_any(Visitor)
    }
}

/// When the desktop app's terminals show their scrollbar
/// (`desktop.terminal_scrollbar`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TerminalScrollbar {
    /// Follow System Settings ▸ Appearance ▸ "Show scroll bars".
    #[default]
    Auto,
    /// Only while scrolling or with the pointer at the edge (macOS's
    /// overlay scrollers).
    Scrolling,
    /// Whenever there is scrollback.
    Always,
}

/// `terminal_scrollbar`: `auto`, `scrolling`, or `always` (any case, and
/// macOS's own names `automatic` and `when-scrolling`); anything else is
/// ignored rather than failing the whole file.
fn lenient_scrollbar<'de, D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Option<TerminalScrollbar>, D::Error> {
    let value = yaml_serde::Value::deserialize(d)?;
    let Some(text) = value.as_str() else {
        return Ok(None);
    };
    Ok(match text.trim().to_ascii_lowercase().replace('_', "-").as_str() {
        "auto" | "automatic" => Some(TerminalScrollbar::Auto),
        "scrolling" | "when-scrolling" => Some(TerminalScrollbar::Scrolling),
        "always" => Some(TerminalScrollbar::Always),
        _ => None,
    })
}

/// The app's icon (`desktop.app_icon`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AppIcon {
    /// The layered blue tile with its racing stripes, glass grille and `>_`
    /// prompt: the app bundle's icon.
    #[default]
    CommandGrille,
    /// The earlier raster icon: cobalt and chrome, the grille behind an oval
    /// bezel.
    Retro,
    /// The layered cobalt tile with a bold italic racing S drawn as two
    /// offset white stripes.
    RacingS,
    /// The earlier raster Racing S: twin white enamel stripes forming an S
    /// on a glossy cobalt tile.
    RetroRacingS,
}

impl AppIcon {
    /// Every icon, in the order the settings show them.
    pub const ALL: [AppIcon; 4] = [AppIcon::CommandGrille, AppIcon::Retro, AppIcon::RacingS, AppIcon::RetroRacingS];

    /// The icon `cfg` names (unset is Command Grille).
    pub fn from_config(cfg: &DesktopConfig) -> AppIcon {
        cfg.app_icon.unwrap_or_default()
    }

    /// The icon's name, as the settings label its tile.
    pub fn label(self) -> &'static str {
        match self {
            AppIcon::CommandGrille => "Command Grille",
            AppIcon::Retro => "Retro",
            AppIcon::RacingS => "Racing S",
            AppIcon::RetroRacingS => "Retro Racing S",
        }
    }
}

/// `app_icon`: `command-grille`, `retro`, `racing-s` or `retro-racing-s` (any
/// case, `_` for `-`);
/// anything else is ignored rather than failing the whole file.
fn lenient_app_icon<'de, D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Option<AppIcon>, D::Error> {
    let value = yaml_serde::Value::deserialize(d)?;
    let Some(text) = value.as_str() else {
        return Ok(None);
    };
    Ok(match text.trim().to_ascii_lowercase().replace('_', "-").as_str() {
        "command-grille" => Some(AppIcon::CommandGrille),
        "retro" => Some(AppIcon::Retro),
        "racing-s" => Some(AppIcon::RacingS),
        "retro-racing-s" => Some(AppIcon::RetroRacingS),
        _ => None,
    })
}

/// `window_opacity` and `contrast`: a whole percentage, or a fraction up
/// to 1 read as one (`0.85` is 85). Out of range saturates; anything that isn't a number is
/// ignored rather than failing the whole file.
fn lenient_percent<'de, D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Option<u8>, D::Error> {
    let value = yaml_serde::Value::deserialize(d)?;
    Ok(value.as_f64().map(|v| {
        let v = if v > 0.0 && v <= 1.0 && value.is_f64() { v * 100.0 } else { v };
        v.round().clamp(0.0, u8::MAX as f64) as u8
    }))
}

/// `window_blur`: a number of points; out of range saturates, and anything
/// that isn't a number is ignored.
fn lenient_amount<'de, D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Option<u8>, D::Error> {
    let value = yaml_serde::Value::deserialize(d)?;
    Ok(value.as_f64().map(|v| v.round().clamp(0.0, u8::MAX as f64) as u8))
}

impl DesktopConfig {
    /// Whether no desktop setting is present (so the block isn't written).
    pub fn is_empty(&self) -> bool {
        self.theme.is_none()
            && self.appearance.is_none()
            && self.light_theme.is_none()
            && self.dark_theme.is_none()
            && self.cli_path.is_none()
            && self.terminal_font_family.is_none()
            && self.terminal_font_size.is_none()
            && self.option_as_meta.is_none()
            && self.terminal_scrollbar.is_none()
            && self.notifications.is_empty()
            && self.terminal_colors.is_empty()
            && self.window_opacity.is_none()
            && self.window_blur.is_none()
            && self.contrast.is_none()
            && self.app_icon.is_none()
            && self.restore_session.is_none()
    }

    /// Whether the desktop app restores the previous session at launch
    /// ([`Self::restore_session`]; unset is on).
    pub fn restores_session(&self) -> bool {
        self.restore_session.unwrap_or(true)
    }
}

/// The ANSI colors the user changed in the desktop app's terminals
/// (`desktop.terminal_colors:`), keyed by color name, each with its
/// `regular` (ANSI 0 to 7) and `bold` (the bright eight, 8 to 15) value:
///
/// ```yaml
/// terminal_colors:
///   red:
///     regular: "#e04f52"
///     bold: "#e69589"
/// ```
///
/// The values are kept as written; the app parses them and ignores one that
/// isn't a `#rrggbb` color.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalColors {
    #[serde(default, skip_serializing_if = "AnsiPair::is_empty")]
    pub black: AnsiPair,
    #[serde(default, skip_serializing_if = "AnsiPair::is_empty")]
    pub red: AnsiPair,
    #[serde(default, skip_serializing_if = "AnsiPair::is_empty")]
    pub green: AnsiPair,
    #[serde(default, skip_serializing_if = "AnsiPair::is_empty")]
    pub yellow: AnsiPair,
    #[serde(default, skip_serializing_if = "AnsiPair::is_empty")]
    pub blue: AnsiPair,
    #[serde(default, skip_serializing_if = "AnsiPair::is_empty")]
    pub magenta: AnsiPair,
    #[serde(default, skip_serializing_if = "AnsiPair::is_empty")]
    pub cyan: AnsiPair,
    #[serde(default, skip_serializing_if = "AnsiPair::is_empty")]
    pub white: AnsiPair,
}

/// One color's two values in [`TerminalColors`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AnsiPair {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub regular: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bold: Option<String>,
}

impl AnsiPair {
    /// Whether neither value is set (so the color isn't written).
    pub fn is_empty(&self) -> bool {
        self.regular.is_none() && self.bold.is_none()
    }
}

impl TerminalColors {
    /// The colors' names, in ANSI order (black is 0, white 7).
    pub const NAMES: [&'static str; 8] = [
        "black", "red", "green", "yellow", "blue", "magenta", "cyan", "white",
    ];

    fn pairs(&self) -> [&AnsiPair; 8] {
        [
            &self.black,
            &self.red,
            &self.green,
            &self.yellow,
            &self.blue,
            &self.magenta,
            &self.cyan,
            &self.white,
        ]
    }

    fn pair_mut(&mut self, color: usize) -> &mut AnsiPair {
        match color {
            0 => &mut self.black,
            1 => &mut self.red,
            2 => &mut self.green,
            3 => &mut self.yellow,
            4 => &mut self.blue,
            5 => &mut self.magenta,
            6 => &mut self.cyan,
            _ => &mut self.white,
        }
    }

    /// The value written for ANSI color `slot` (0 to 15: 0 to 7 a color's
    /// regular value, 8 to 15 its bold one), if any.
    pub fn get(&self, slot: usize) -> Option<&str> {
        if slot >= 16 {
            return None;
        }
        let pair = self.pairs()[slot % 8];
        if slot < 8 {
            pair.regular.as_deref()
        } else {
            pair.bold.as_deref()
        }
    }

    /// Set (or, with `None`, clear) ANSI color `slot`'s value. A slot past
    /// 15 is ignored.
    pub fn set(&mut self, slot: usize, value: Option<String>) {
        if slot >= 16 {
            return;
        }
        let pair = self.pair_mut(slot % 8);
        if slot < 8 {
            pair.regular = value;
        } else {
            pair.bold = value;
        }
    }

    /// Whether no color is set (so the block isn't written).
    pub fn is_empty(&self) -> bool {
        self.pairs().iter().all(|p| p.is_empty())
    }
}

/// The desktop app's notification switches (`desktop.notifications:`). A
/// missing key means on, and only a switched-off kind is written, so the
/// block stays absent until the user turns something off.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DesktopNotifications {
    /// A workspace's agent stops for the user: it finished a turn and waits
    /// for input, or a permission dialog is up.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_blocked: Option<bool>,

    /// A task reaches the review column.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_ready: Option<bool>,

    /// The orchestrator finishes a turn and waits for an answer, or a
    /// permission dialog is up in its session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub orchestrator_waiting: Option<bool>,
}

impl DesktopNotifications {
    pub fn workspace_blocked(&self) -> bool {
        self.workspace_blocked.unwrap_or(true)
    }

    pub fn review_ready(&self) -> bool {
        self.review_ready.unwrap_or(true)
    }

    pub fn orchestrator_waiting(&self) -> bool {
        self.orchestrator_waiting.unwrap_or(true)
    }

    /// Set each switch, writing only the ones that are off.
    pub fn set(&mut self, workspace_blocked: bool, review_ready: bool, orchestrator_waiting: bool) {
        let off = |on: bool| (!on).then_some(false);
        self.workspace_blocked = off(workspace_blocked);
        self.review_ready = off(review_ready);
        self.orchestrator_waiting = off(orchestrator_waiting);
    }

    /// Whether every switch is at its default (so the block isn't written).
    pub fn is_empty(&self) -> bool {
        self.workspace_blocked.is_none()
            && self.review_ready.is_none()
            && self.orchestrator_waiting.is_none()
    }
}

/// Keymap overrides. Today just the Zen Mode toggle chord — extended as new
/// rebindable keys land.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Keymap {
    /// Chord that toggles `state.json::zen_mode` between On and Off.
    /// Default [`ZenToggleChord::AltZ`]; the first-run probe writes a
    /// fallback here when the terminal swallows Alt+Z.
    #[serde(default)]
    pub zen_toggle: ZenToggleChord,
}

/// The fixed set of chords offered by the first-run probe's fallback
/// popup. Skip means "no key bound" — the user can still toggle via
/// `shelbi zen on/off` from the command line.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ZenToggleChord {
    #[default]
    AltZ,
    CtrlBackslash,
    CtrlG,
    CtrlShiftZ,
    /// Hotkey disabled — no chord toggles Zen Mode.
    None,
}

impl ZenToggleChord {
    /// Human-readable label for the popup chooser and status messages.
    pub fn label(self) -> &'static str {
        match self {
            ZenToggleChord::AltZ => "Alt+Z",
            ZenToggleChord::CtrlBackslash => "Ctrl+\\",
            ZenToggleChord::CtrlG => "Ctrl+G",
            ZenToggleChord::CtrlShiftZ => "Ctrl+Shift+Z",
            ZenToggleChord::None => "(none)",
        }
    }

    /// Compact unicode glyph form for tight shortcut columns (palette
    /// hint, future menu hints). Empty string when the hotkey is
    /// disabled — callers showing a shortcut column should skip the row
    /// entirely in that case.
    pub fn hint(self) -> &'static str {
        match self {
            ZenToggleChord::AltZ => "⌥Z",
            ZenToggleChord::CtrlBackslash => "⌃\\",
            ZenToggleChord::CtrlG => "⌃G",
            ZenToggleChord::CtrlShiftZ => "⇧⌃Z",
            ZenToggleChord::None => "",
        }
    }

    /// Terminal-glyph form for inline keybind hints — `⌥` for Alt,
    /// `^` for Ctrl, `⇧` for Shift, matching how `^P` is rendered in
    /// the sidebar footer. `None` when no chord is bound, so callers
    /// can suppress the hint instead of showing an empty hotkey.
    pub fn glyph(self) -> Option<&'static str> {
        match self {
            ZenToggleChord::AltZ => Some("⌥Z"),
            ZenToggleChord::CtrlBackslash => Some("^\\"),
            ZenToggleChord::CtrlG => Some("^G"),
            ZenToggleChord::CtrlShiftZ => Some("^⇧Z"),
            ZenToggleChord::None => None,
        }
    }

    /// Map a resolved [`KeyChord`] back to the four-value preset enum
    /// used by the sidebar glyph and palette hint. Returns `None` for
    /// arbitrary chords the enum can't represent (e.g. `f6`,
    /// `ctrl-alt-shift-x`) so callers can fall back to a sane default.
    pub fn from_chord(chord: &KeyChord) -> Option<ZenToggleChord> {
        match chord.canonical().as_str() {
            "alt-z" => Some(ZenToggleChord::AltZ),
            "ctrl-\\" => Some(ZenToggleChord::CtrlBackslash),
            "ctrl-g" => Some(ZenToggleChord::CtrlG),
            "ctrl-shift-z" => Some(ZenToggleChord::CtrlShiftZ),
            _ => None,
        }
    }
}

impl UserConfig {
    /// The settings a new install starts with: the `shelbi init` scaffold
    /// ([`shelbi_core::scaffold::CONFIG_YAML`]) as read, which seeds theme
    /// dark, contrast 50 and an 85% opaque, blur-30 desktop window over the
    /// defaults.
    /// [`UserConfig::default`] stays what an existing file's missing keys
    /// mean.
    pub fn new_install() -> UserConfig {
        yaml_serde::from_str(shelbi_core::scaffold::CONFIG_YAML).expect("the config.yaml scaffold reads")
    }
}

/// Load the user config. Missing file → [`UserConfig::new_install`]: not an
/// error, and what the file will hold once a client writes it (every path
/// that creates it starts from the scaffold).
pub fn load_user_config() -> Result<UserConfig> {
    let path = user_config_path()?;
    if !path.exists() {
        return Ok(UserConfig::new_install());
    }
    let text = fs::read_to_string(&path)?;
    Ok(yaml_serde::from_str(&text)?)
}

/// Fallback editor when neither the config nor `$EDITOR` names one.
pub const DEFAULT_EDITOR: &str = "vim";

/// Resolve the editor command a **pane** runs (the review and workspace
/// editor sessions, a foreground edit), in precedence order:
///
/// 1. `~/.shelbi/config.yaml::editor` when it is a command (hub-wide),
/// 2. the `$EDITOR` environment variable,
/// 3. `vim` ([`DEFAULT_EDITOR`]).
///
/// An `editor:` app can't run in a pane, so a pane falls back past it to
/// `$EDITOR`, then vim; [`resolve_editor_choice`] is the setting as the
/// user chose it. A blank value at either layer is skipped rather than
/// launching an empty command. The returned string is the full command (it
/// may carry flags, e.g. `code --wait`); split it before exec.
pub fn resolve_editor() -> String {
    let from_config = load_user_config().ok().and_then(|c| c.editor);
    let from_env = std::env::var("EDITOR").ok();
    resolve_editor_from(from_config.as_ref().and_then(ToolChoice::command).map(str::to_string), from_env)
}

/// The editor as chosen: `editor:` (a command or an app), else the
/// `$EDITOR` / vim command, with the layer that named it.
pub fn resolve_editor_choice() -> (ToolChoice, EditorSource) {
    let from_config = load_user_config().ok().and_then(|c| c.editor);
    let from_env = std::env::var("EDITOR").ok();
    resolve_editor_choice_from(from_config.as_ref(), from_env.as_deref())
}

/// [`resolve_editor_choice`]'s precedence over given values: a non-blank
/// `config` choice, then `env`, then vim.
pub fn resolve_editor_choice_from(config: Option<&ToolChoice>, env: Option<&str>) -> (ToolChoice, EditorSource) {
    match config.cloned().and_then(ToolChoice::normalized) {
        Some(choice) => (choice, EditorSource::Config),
        None => {
            let (command, source) = resolve_editor_source(None, env);
            (ToolChoice::Command(command), source)
        }
    }
}

/// The display name of the editor "Edit in <name>" opens (`Vim`, `Neovim`,
/// `Zed`), from the user config and `$EDITOR`.
pub fn resolved_editor_name() -> String {
    resolve_editor_choice().0.display_name()
}

/// The `diff_tool:` setting, when one is set.
pub fn resolve_diff_tool() -> Option<ToolChoice> {
    load_user_config()
        .ok()
        .and_then(|c| c.diff_tool)
        .and_then(ToolChoice::normalized)
}

/// Pure precedence core of [`resolve_editor`]: config editor, then `$EDITOR`,
/// then `vim`, skipping blank/whitespace values at each layer. Split out so
/// the precedence is unit-testable without touching the filesystem or env.
pub(crate) fn resolve_editor_from(config: Option<String>, env: Option<String>) -> String {
    resolve_editor_source(config.as_deref(), env.as_deref()).0
}

/// Which layer of [`resolve_editor`] named the editor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EditorSource {
    /// `config.yaml`'s `editor:`.
    Config,
    /// The `$EDITOR` environment variable.
    Env,
    /// Neither: [`DEFAULT_EDITOR`].
    Default,
}

/// [`resolve_editor`]'s precedence over given values, with the layer that
/// won: `config`, then `env`, then `vim`, skipping blank values. A setting
/// shows what Shelbi runs, and what it falls back to without the override
/// (`config` `None`).
pub fn resolve_editor_source(config: Option<&str>, env: Option<&str>) -> (String, EditorSource) {
    for (candidate, source) in [(config, EditorSource::Config), (env, EditorSource::Env)] {
        if let Some(c) = candidate.filter(|c| !c.trim().is_empty()) {
            return (c.to_string(), source);
        }
    }
    (DEFAULT_EDITOR.to_string(), EditorSource::Default)
}

/// Human-facing name of an editor command for the "Edit in <name>"
/// sidebar label: a known tool's name (`nvim` → `Neovim`, `hx` → `Helix`),
/// else the program's basename, first letter upper-cased (`vim` → `Vim`,
/// `/opt/bin/foo -x` → `Foo`). Flags and directory components are dropped.
/// Empty input yields an empty string so callers can guard.
pub fn editor_display_name(command: &str) -> String {
    command_display_name(command)
}

/// Atomically write the user config to `~/.shelbi/config.yaml`.
pub fn save_user_config(cfg: &UserConfig) -> Result<()> {
    ensure_dir(&shelbi_home()?)?;
    let path = user_config_path()?;
    atomic_write(&path, yaml_serde::to_string(cfg)?.as_bytes())
}

/// Load the user config, apply `edit`, and write back only what the edit
/// changed. The file is read fresh, so a write never carries stale values
/// for settings it didn't touch, and it is patched as text
/// ([`yaml_edit`](crate::yaml_edit)): comments, key order, keys this build
/// doesn't model (a newer client's settings, at the top level or inside
/// `desktop:`) and the spelling of untouched values all survive. Keys the
/// edited config omits on save (a cleared `editor`, an `auto` theme, an
/// empty `desktop:` block) are removed. An edit that changes nothing writes
/// nothing. With no file yet, the edit lands on the `shelbi init` scaffold
/// ([`UserConfig::new_install`]), so a client's first write seeds a new
/// install's settings with its own change.
///
/// A file that doesn't read (not YAML, not a mapping, or a value this build
/// can't load) is an error and is left exactly as it is, as is the file when
/// the write fails. Returns the config as written.
pub fn update_user_config(edit: impl FnOnce(&mut UserConfig)) -> Result<UserConfig> {
    use crate::yaml_edit;
    use shelbi_core::Error;

    let path = user_config_path()?;
    let text = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => shelbi_core::scaffold::CONFIG_YAML.to_string(),
        Err(e) => return Err(e.into()),
    };
    let unreadable = |e: &dyn std::fmt::Display| Error::Other(format!("{} {e}", path.display()));
    let raw = yaml_edit::parse(&text).map_err(|e| unreadable(&e))?;
    if !raw.is_mapping() {
        return Err(unreadable(&"isn't a mapping of settings"));
    }
    let before: UserConfig = yaml_serde::from_value(raw.clone())?;
    let mut after = before.clone();
    edit(&mut after);
    if after == before {
        return Ok(after);
    }
    let target = yaml_edit::merge(
        &raw,
        &yaml_serde::to_value(&before)?,
        &yaml_serde::to_value(&after)?,
        &[],
    );
    let patched = yaml_edit::patch(&text, &target).map_err(|e| unreadable(&e))?;
    ensure_dir(&shelbi_home()?)?;
    atomic_write(&path, patched.text.as_bytes())?;
    Ok(after)
}

/// Write a self-documenting `~/.shelbi/config.yaml` when one doesn't already
/// exist — the scaffold `shelbi init` drops so the hub-wide UI preferences are
/// discoverable inline (see [`shelbi_core::scaffold::CONFIG_YAML`]). Idempotent:
/// an existing file (a real config, or one the first-run Zen probe already
/// wrote) is left untouched. Returns `true` when a file was written.
pub fn scaffold_user_config_if_missing() -> Result<bool> {
    let path = user_config_path()?;
    if path.exists() {
        return Ok(false);
    }
    ensure_dir(&shelbi_home()?)?;
    atomic_write(&path, shelbi_core::scaffold::CONFIG_YAML.as_bytes())?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_lock::LOCK;

    fn fresh_home() -> std::path::PathBuf {
        let p = std::env::temp_dir().join(format!(
            "shelbi-user-cfg-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    #[test]
    fn desktop_settings_and_theme_round_trip() {
        let cfg: UserConfig = yaml_serde::from_str(
            "theme: light\ntui:\n  theme: nord\ndesktop:\n  theme: roadster\n  appearance: dark\n  \
             cli_path: /opt/shelbi/bin/shelbi\n  \
             terminal_font_family: Geist Mono\n  terminal_font_size: 14\n  \
             option_as_meta: left\n",
        )
        .unwrap();
        assert_eq!(cfg.legacy_theme, Some(ThemePreference::Light));
        assert_eq!(
            cfg.theme_keys(ThemeClient::Tui),
            ThemeSetting { theme: Some("nord".into()), appearance: None, ..ThemeSetting::default() }
        );
        assert_eq!(
            cfg.theme_keys(ThemeClient::Desktop),
            ThemeSetting { theme: Some("roadster".into()), appearance: Some(ThemePreference::Dark), ..ThemeSetting::default() }
        );
        assert_eq!(
            cfg.desktop.cli_path.as_deref(),
            Some(std::path::Path::new("/opt/shelbi/bin/shelbi"))
        );
        assert_eq!(cfg.desktop.terminal_font_family.as_deref(), Some("Geist Mono"));
        assert_eq!(cfg.desktop.terminal_font_size, Some(14));
        assert_eq!(cfg.desktop.option_as_meta, Some(OptionAsMeta::Left));
        let back: UserConfig = yaml_serde::from_str(&yaml_serde::to_string(&cfg).unwrap()).unwrap();
        assert_eq!(back, cfg);
        // Defaults write none of the keys, so the CLI's own saves don't add them.
        let text = yaml_serde::to_string(&UserConfig::default()).unwrap();
        assert!(!text.contains("desktop") && !text.contains("theme") && !text.contains("tui"), "{text}");
    }

    #[test]
    fn desktop_notification_switches_default_on_and_write_only_when_off() {
        let cfg: UserConfig =
            yaml_serde::from_str("desktop:\n  notifications:\n    review_ready: false\n").unwrap();
        let n = &cfg.desktop.notifications;
        assert!(n.workspace_blocked() && n.orchestrator_waiting());
        assert!(!n.review_ready());

        let mut n = DesktopNotifications::default();
        n.set(true, true, true);
        assert!(n.is_empty(), "all on writes nothing");
        n.set(false, true, true);
        let cfg = UserConfig {
            desktop: DesktopConfig {
                notifications: n,
                ..Default::default()
            },
            ..Default::default()
        };
        let text = yaml_serde::to_string(&cfg).unwrap();
        assert!(text.contains("workspace_blocked: false"), "{text}");
        assert!(!text.contains("review_ready"), "{text}");
        let back: UserConfig = yaml_serde::from_str(&text).unwrap();
        assert_eq!(back, cfg);
    }

    #[test]
    fn the_tailscale_block_is_written_only_where_it_differs() {
        let _g = LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        let path = home.join("config.yaml");
        let before = "# mine\neditor: hx\n";
        std::fs::write(&path, before).unwrap();

        let unset = load_user_config().unwrap().tailscale;
        assert!(unset.enabled() && !unset.ssh() && unset.tag() == "tag:shelbi");
        // Every default, said out loud, writes nothing.
        update_user_config(|c| {
            c.tailscale.set_enabled(true);
            c.tailscale.set_ssh(false);
            c.tailscale.set_tag(" tag:shelbi ");
        })
        .unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), before);

        update_user_config(|c| {
            c.tailscale.set_ssh(true);
            c.tailscale.set_tag("tag:my-devices");
            c.tools.set("tailscale", Some("/opt/ts/tailscale".into()));
        })
        .unwrap();
        let cfg = load_user_config().unwrap();
        assert!(cfg.tailscale.enabled() && cfg.tailscale.ssh() && cfg.tailscale.tag() == "tag:my-devices");
        assert_eq!(cfg.tools.get("tailscale").unwrap(), std::path::Path::new("/opt/ts/tailscale"));
        assert_eq!(cfg.tools.paths().count(), 0, "its directory stays off the PATH");
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.starts_with(before) && !text.contains("enabled"), "{text}");

        update_user_config(|c| c.tailscale.set_enabled(false)).unwrap();
        let off = load_user_config().unwrap().tailscale;
        assert!(!off.enabled() && !off.ssh(), "off turns the rest off with it");
        assert_eq!(off.ssh, Some(true), "and remembers it");

        update_user_config(|c| {
            c.tailscale = TailscaleConfig::default();
            c.tools.set("tailscale", None);
        })
        .unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), before);
        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn a_typed_tag_becomes_one_tailscale_could_have() {
        for (typed, tag) in [
            ("tag:my-devices", "tag:my-devices"),
            (" my-devices ", "tag:my-devices"),
            ("Lab2", "tag:Lab2"),
            ("", DEFAULT_TAILSCALE_TAG),
            ("  ", DEFAULT_TAILSCALE_TAG),
        ] {
            assert_eq!(parse_tailscale_tag(typed).as_deref(), Ok(tag), "{typed:?}");
        }
        for bad in ["tag:", "tag:2nd", "-x", "my devices", "a_b", "tag:tag:x", "caf\u{e9}"] {
            assert!(parse_tailscale_tag(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn update_user_config_keeps_unknown_and_shared_keys() {
        let _g = LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        std::fs::write(
            home.join("config.yaml"),
            "keymap:\n  zen_toggle: ctrl-g\neditor: hx\nfuture_key:\n  nested: 1\n",
        )
        .unwrap();

        let written = update_user_config(|c| {
            c.tui.appearance = Some(ThemePreference::Dark);
            c.desktop.terminal_font_size = Some(13);
        })
        .unwrap();
        assert_eq!(written.tui.appearance, Some(ThemePreference::Dark));

        // What another client (the TUI) reads on its next start.
        let back = load_user_config().unwrap();
        assert_eq!(back.keymap.zen_toggle, ZenToggleChord::CtrlG);
        assert_eq!(back.editor.as_ref().and_then(crate::ToolChoice::command), Some("hx"));
        assert_eq!(back.tui.appearance, Some(ThemePreference::Dark));
        assert_eq!(back.desktop.terminal_font_size, Some(13));
        let text = std::fs::read_to_string(home.join("config.yaml")).unwrap();
        assert!(text.contains("future_key"), "an unknown key survives: {text}");

        // Clearing a setting removes its key instead of leaving a stale one.
        update_user_config(|c| {
            c.tui = TuiConfig::default();
            c.desktop = DesktopConfig::default();
        })
        .unwrap();
        let text = std::fs::read_to_string(home.join("config.yaml")).unwrap();
        assert!(!text.contains("tui") && !text.contains("desktop"), "{text}");
        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn update_user_config_patches_only_what_changed() {
        let _g = LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        let path = home.join("config.yaml");
        // The scaffold's comments, a desktop block with a key this build
        // doesn't know and a value spelled its own way, and an unknown
        // top-level key.
        let original = format!(
            "{}future_key:\n  nested: 1\n",
            shelbi_core::scaffold::CONFIG_YAML.replace(
                "window_opacity: 85\n",
                "window_opacity: 0.85 # Ghostty's shape\n  future_desktop_key: [a, b]\n",
            )
        );
        std::fs::write(&path, &original).unwrap();

        let written = update_user_config(|c| c.editor = Some("code --wait".into())).unwrap();
        assert_eq!(written.editor.as_ref().and_then(crate::ToolChoice::command), Some("code --wait"));
        let text = std::fs::read_to_string(&path).unwrap();
        for kept in [
            "## Color theme, set for the TUI (tui:) and the desktop app (desktop:) apart.",
            "tui:\n  # theme: roadster\n  appearance: dark",
            "zen_toggle: alt-z",
            "window_opacity: 0.85 # Ghostty's shape",
            "future_desktop_key: [a, b]",
            "future_key:\n  nested: 1",
        ] {
            assert!(text.contains(kept), "{kept:?} survives:\n{text}");
        }
        let back = load_user_config().unwrap();
        assert_eq!(back.editor.as_ref().and_then(crate::ToolChoice::command), Some("code --wait"), "arguments kept");
        assert_eq!(back.desktop.window_opacity, Some(85));

        update_user_config(|c| c.tui.appearance = Some(ThemePreference::Light)).unwrap();
        update_user_config(|c| c.editor = None).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("tui:\n  # theme: roadster\n  appearance: light"), "{text}");
        assert!(!text.contains("editor: code"), "a cleared editor is removed:\n{text}");
        assert!(text.contains("future_desktop_key") && text.contains("# editor: vim"), "{text}");

        // Back to dark; what's left is the original file.
        update_user_config(|c| c.tui.appearance = Some(ThemePreference::Dark)).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), original);

        // An edit that changes nothing doesn't write.
        std::fs::write(&path, "tui:\n  appearance:   dark   # mine\n").unwrap();
        update_user_config(|c| c.tui.appearance = Some(ThemePreference::Dark)).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "tui:\n  appearance:   dark   # mine\n");
        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn update_user_config_leaves_an_unreadable_file_alone() {
        let _g = LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        let path = home.join("config.yaml");
        for bad in ["theme: [dark\n", "just a string\n", "- a\n- b\n", "theme: purple\n"] {
            std::fs::write(&path, bad).unwrap();
            let result = update_user_config(|c| c.editor = Some("hx".into()));
            assert!(result.is_err(), "{bad:?} refuses the edit");
            assert_eq!(std::fs::read_to_string(&path).unwrap(), bad, "{bad:?} untouched");
        }
        std::env::remove_var("SHELBI_HOME");
    }

    #[cfg(unix)]
    #[test]
    fn update_user_config_reports_a_failed_write_and_keeps_the_file() {
        use std::os::unix::fs::PermissionsExt;
        let _g = LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        let path = home.join("config.yaml");
        std::fs::write(&path, "editor: hx\n").unwrap();
        // A read-only folder: the atomic write's temp file can't be made.
        std::fs::set_permissions(&home, std::fs::Permissions::from_mode(0o555)).unwrap();
        let result = update_user_config(|c| c.tui.appearance = Some(ThemePreference::Light));
        std::fs::set_permissions(&home, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(result.is_err(), "the failed write is reported");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "editor: hx\n");
        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn the_editor_source_names_the_layer_that_won() {
        assert_eq!(
            resolve_editor_source(Some("code --wait"), Some("nvim")),
            ("code --wait".to_string(), EditorSource::Config)
        );
        assert_eq!(resolve_editor_source(Some(" "), Some("nvim")), ("nvim".to_string(), EditorSource::Env));
        assert_eq!(resolve_editor_source(None, Some("")), ("vim".to_string(), EditorSource::Default));
    }

    #[test]
    fn missing_file_yields_defaults() {
        let _g = LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        let cfg = load_user_config().unwrap();
        assert_eq!(cfg.keymap.zen_toggle, ZenToggleChord::AltZ);
        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn round_trip_preserves_zen_toggle() {
        let _g = LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        let mut cfg = UserConfig::default();
        cfg.keymap.zen_toggle = ZenToggleChord::CtrlBackslash;
        save_user_config(&cfg).unwrap();
        let back = load_user_config().unwrap();
        assert_eq!(back.keymap.zen_toggle, ZenToggleChord::CtrlBackslash);
        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn partial_file_falls_back_to_defaults() {
        // A user could write `{}` to disable the wizard's defaults; that
        // should resolve back to AltZ rather than fail to parse.
        let _g = LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        std::fs::write(home.join("config.yaml"), "{}\n").unwrap();
        let cfg = load_user_config().unwrap();
        assert_eq!(cfg.keymap.zen_toggle, ZenToggleChord::AltZ);
        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn hint_renders_compact_glyph_per_chord_and_empty_for_none() {
        assert_eq!(ZenToggleChord::AltZ.hint(), "⌥Z");
        assert_eq!(ZenToggleChord::CtrlBackslash.hint(), "⌃\\");
        assert_eq!(ZenToggleChord::CtrlG.hint(), "⌃G");
        assert_eq!(ZenToggleChord::CtrlShiftZ.hint(), "⇧⌃Z");
        assert_eq!(ZenToggleChord::None.hint(), "");
    }

    #[test]
    fn scaffolded_config_writes_once_parses_and_never_clobbers() {
        let _g = LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        // First call writes the self-documenting scaffold and it loads as a
        // real UserConfig at its default chord (comments are inert).
        assert!(scaffold_user_config_if_missing().unwrap());
        let path = home.join("config.yaml");
        assert!(path.is_file());
        let body = std::fs::read_to_string(&path).unwrap();
        assert!(body.contains("https://shelbi.dev/docs/configuration/global"));
        let cfg = load_user_config().unwrap();
        assert_eq!(cfg.keymap.zen_toggle, ZenToggleChord::AltZ);
        assert_new_install_look(&cfg);
        assert_eq!(cfg, UserConfig::new_install());

        // Second call is a no-op that preserves whatever is on disk (e.g. a
        // value the first-run probe wrote).
        std::fs::write(&path, "keymap:\n  zen_toggle: ctrl-g\n").unwrap();
        assert!(!scaffold_user_config_if_missing().unwrap());
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "keymap:\n  zen_toggle: ctrl-g\n"
        );
        std::env::remove_var("SHELBI_HOME");
    }

    /// Roadster dark in both clients (where it's Roadster: the theme takes
    /// its default), contrast 50 and an 85% opaque, blur-30 desktop window.
    fn assert_new_install_look(cfg: &UserConfig) {
        assert_eq!(cfg.legacy_theme, None);
        for client in ThemeClient::ALL {
            let want = ThemeSetting { theme: None, appearance: Some(ThemePreference::Dark), ..ThemeSetting::default() };
            assert_eq!(cfg.theme_keys(client), want, "{client:?}");
        }
        assert_eq!(cfg.desktop.contrast, Some(50));
        assert_eq!((cfg.desktop.window_opacity, cfg.desktop.window_blur), (Some(85), Some(30)));
    }

    #[test]
    fn a_new_install_reads_and_first_writes_the_seeded_look() {
        let _g = LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        let path = home.join("config.yaml");

        // No file: a client reads what a new install starts with.
        assert_new_install_look(&load_user_config().unwrap());
        assert!(UserConfig::default().theme_keys(ThemeClient::Tui).is_empty(), "a missing key is still unset");

        // The first write (the desktop's or the TUI's settings) lands on the
        // scaffold, so the file carries the seeded look with the change.
        update_user_config(|c| c.desktop.terminal_font_size = Some(15)).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("https://shelbi.dev/docs/configuration/global"), "{text}");
        let cfg = load_user_config().unwrap();
        assert_new_install_look(&cfg);
        assert_eq!(cfg.desktop.terminal_font_size, Some(15));

        // The seeded values change as any other: auto and opaque drop their keys.
        update_user_config(|c| {
            c.desktop.appearance = None;
            c.desktop.window_opacity = None;
        })
        .unwrap();
        let cfg = load_user_config().unwrap();
        assert_eq!(cfg.desktop.appearance, None);
        assert_eq!((cfg.desktop.window_opacity, cfg.desktop.window_blur), (None, Some(30)));

        // A load-modify-save from no file (the legacy zen_toggle migration's
        // shape) writes the seeded look too.
        std::fs::remove_file(&path).unwrap();
        let mut cfg = load_user_config().unwrap();
        cfg.keymap.zen_toggle = ZenToggleChord::CtrlG;
        save_user_config(&cfg).unwrap();
        assert_new_install_look(&load_user_config().unwrap());
        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn an_existing_config_without_the_keys_keeps_its_look_untouched() {
        let _g = LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        let path = home.join("config.yaml");
        let before = "keymap:\n  zen_toggle: ctrl-g\neditor: hx\n";
        std::fs::write(&path, before).unwrap();

        // Reading and scaffolding leave it byte-for-byte as it was, and it
        // still reads as auto, opaque and clear.
        let cfg = load_user_config().unwrap();
        assert!(!scaffold_user_config_if_missing().unwrap());
        assert!(cfg.legacy_theme.is_none() && cfg.theme_keys(ThemeClient::Desktop).is_empty());
        assert_eq!((cfg.desktop.window_opacity, cfg.desktop.window_blur), (None, None));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), before);

        // An unrelated save adds no seeded key.
        update_user_config(|c| c.editor = Some("vim".into())).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(!text.contains("appearance") && !text.contains("window_"), "{text}");
        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn yaml_uses_kebab_case_chord_names() {
        // The on-disk representation should match what a human-edited
        // config.yaml looks like — kebab-case, not Rust-style PascalCase.
        let mut cfg = UserConfig::default();
        cfg.keymap.zen_toggle = ZenToggleChord::CtrlShiftZ;
        let yaml = yaml_serde::to_string(&cfg).unwrap();
        assert!(yaml.contains("ctrl-shift-z"), "got: {yaml}");
    }

    #[test]
    fn editor_precedence_is_config_then_env_then_vim() {
        // Config wins over $EDITOR.
        assert_eq!(
            resolve_editor_from(Some("hx".into()), Some("nano".into())),
            "hx"
        );
        // Blank config falls through to $EDITOR.
        assert_eq!(
            resolve_editor_from(Some("  ".into()), Some("nano".into())),
            "nano"
        );
        // No config, no env → vim.
        assert_eq!(resolve_editor_from(None, None), "vim");
        // Blank env with no config → vim.
        assert_eq!(resolve_editor_from(None, Some(String::new())), "vim");
        // A command with flags is preserved verbatim.
        assert_eq!(
            resolve_editor_from(Some("code --wait".into()), None),
            "code --wait"
        );
    }

    #[test]
    fn editor_display_name_names_known_tools_and_titlecases_the_rest() {
        assert_eq!(editor_display_name("vim"), "Vim");
        assert_eq!(editor_display_name("hx"), "Helix");
        assert_eq!(editor_display_name("/usr/local/bin/nvim"), "Neovim");
        // Flags are dropped; only the program name drives the label.
        assert_eq!(editor_display_name("code --wait"), "Visual Studio Code");
        assert_eq!(editor_display_name("ed -p"), "Ed");
        assert_eq!(editor_display_name(""), "");
    }

    #[test]
    fn an_app_editor_is_the_choice_but_a_pane_falls_back_past_it() {
        let zed = ToolChoice::app("/Applications/Zed.app");
        assert_eq!(
            resolve_editor_choice_from(Some(&zed), Some("nvim")),
            (zed.clone(), EditorSource::Config)
        );
        assert_eq!(
            resolve_editor_choice_from(Some(&"  ".into()), Some("nvim")),
            (ToolChoice::from("nvim"), EditorSource::Env)
        );
        assert_eq!(resolve_editor_choice_from(None, None), (ToolChoice::from("vim"), EditorSource::Default));
        // A pane can't run an app: it takes $EDITOR, then vim.
        assert_eq!(resolve_editor_from(zed.command().map(str::to_string), Some("nano".into())), "nano");
    }

    #[test]
    fn old_and_new_tool_settings_load_and_round_trip() {
        // The old string form loads unchanged; the app form is a mapping.
        let cfg: UserConfig = yaml_serde::from_str(
            "editor: code --wait\ndiff_tool:\n  app: /Applications/Kaleidoscope.app\n",
        )
        .unwrap();
        assert_eq!(cfg.editor, Some(ToolChoice::from("code --wait")));
        assert_eq!(cfg.diff_tool, Some(ToolChoice::app("/Applications/Kaleidoscope.app")));
        let back: UserConfig = yaml_serde::from_str(&yaml_serde::to_string(&cfg).unwrap()).unwrap();
        assert_eq!(back, cfg);

        let cfg: UserConfig = yaml_serde::from_str("editor: { app: /Applications/Zed.app }\ndiff_tool: difft\n").unwrap();
        assert_eq!(cfg.editor, Some(ToolChoice::app("/Applications/Zed.app")));
        assert_eq!(cfg.diff_tool, Some(ToolChoice::from("difft")));

        // Unset is omitted on save.
        let yaml = yaml_serde::to_string(&UserConfig::default()).unwrap();
        assert!(!yaml.contains("diff_tool") && !yaml.contains("editor"), "{yaml}");
    }

    #[test]
    fn an_app_setting_patches_over_a_command_and_back() {
        let _g = LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        let path = home.join("config.yaml");
        std::fs::write(&path, "# mine\neditor: hx\ntheme: light\n").unwrap();

        update_user_config(|c| {
            c.editor = Some(ToolChoice::app("/Applications/Zed.app"));
            c.diff_tool = Some("difft".into());
        })
        .unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.starts_with("# mine\n") && text.contains("theme: light"), "{text}");
        let back = load_user_config().unwrap();
        assert_eq!(back.editor, Some(ToolChoice::app("/Applications/Zed.app")), "{text}");
        assert_eq!(back.diff_tool, Some(ToolChoice::from("difft")), "{text}");

        update_user_config(|c| {
            c.editor = Some("nvim".into());
            c.diff_tool = None;
        })
        .unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        let back = load_user_config().unwrap();
        assert_eq!((back.editor, back.diff_tool), (Some(ToolChoice::from("nvim")), None), "{text}");
        assert!(!text.contains("app:") && !text.contains("diff_tool"), "{text}");
        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn the_legacy_theme_reads_and_the_client_keys_round_trip() {
        let _g = LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        // No key: nothing set (a missing file is a new install: dark).
        assert_eq!(load_user_config().unwrap().tui.appearance, Some(ThemePreference::Dark));
        std::fs::write(home.join("config.yaml"), "editor: hx\n").unwrap();
        let cfg = load_user_config().unwrap();
        assert!(cfg.legacy_theme.is_none() && cfg.tui.is_empty());

        // The legacy shared key still reads, from its lowercase spelling.
        for (text, want) in [
            ("auto", ThemePreference::Auto),
            ("dark", ThemePreference::Dark),
            ("light", ThemePreference::Light),
        ] {
            std::fs::write(home.join("config.yaml"), format!("theme: {text}\n")).unwrap();
            assert_eq!(load_user_config().unwrap().legacy_theme, Some(want), "theme: {text}");
        }
        // An unknown legacy value is still a parse error, as it always was.
        assert!(yaml_serde::from_str::<UserConfig>("theme: purple\n").is_err());

        // Each client's keys survive a save, and only what's set is written.
        let mut cfg = UserConfig::default();
        cfg.set_theme_keys(
            ThemeClient::Tui,
            ThemeSetting { theme: Some("tokyo-night".into()), appearance: None, ..ThemeSetting::default() },
        );
        cfg.set_theme_keys(
            ThemeClient::Desktop,
            ThemeSetting { theme: Some("roadster".into()), appearance: Some(ThemePreference::Light), ..ThemeSetting::default() },
        );
        save_user_config(&cfg).unwrap();
        assert_eq!(load_user_config().unwrap(), cfg);
        let yaml = yaml_serde::to_string(&cfg).unwrap();
        assert!(yaml.contains("tui:\n  theme: tokyo-night\n"), "got: {yaml}");
        assert!(yaml.contains("desktop:\n  theme: roadster\n  appearance: light\n"), "got: {yaml}");
        assert!(!yaml.starts_with("theme"), "no legacy key: {yaml}");

        // An appearance it doesn't know, or an id that isn't text, loads
        // rather than failing the file: the id is kept to fall back on.
        let cfg: UserConfig = yaml_serde::from_str("tui:\n  theme: 12\n  appearance: purple\n").unwrap();
        assert_eq!(cfg.theme_keys(ThemeClient::Tui), ThemeSetting { theme: Some("12".into()), appearance: None, ..ThemeSetting::default() });
        let cfg: UserConfig = yaml_serde::from_str("desktop:\n  appearance: Light\n").unwrap();
        assert_eq!(cfg.desktop.appearance, Some(ThemePreference::Light));

        // One theme per mode, and `omarchy` as a mode: each client's own.
        let text = "tui:\n  appearance: omarchy\n  light_theme: white\n  dark_theme: nord\n\
                    desktop:\n  appearance: light\n  light_theme: catppuccin-latte\n";
        let cfg: UserConfig = yaml_serde::from_str(text).unwrap();
        let tui = cfg.theme_keys(ThemeClient::Tui);
        assert_eq!(tui.appearance, Some(ThemePreference::Omarchy));
        assert_eq!((tui.light_theme.as_deref(), tui.dark_theme.as_deref()), (Some("white"), Some("nord")));
        let desktop = cfg.theme_keys(ThemeClient::Desktop);
        assert_eq!((desktop.light_theme.as_deref(), desktop.dark_theme.as_deref()), (Some("catppuccin-latte"), None));
        let yaml = yaml_serde::to_string(&cfg).unwrap();
        assert!(yaml.ends_with(text), "the keys write back as read: {yaml}");
        let mut moved = cfg.clone();
        moved.set_theme_keys(ThemeClient::Tui, ThemeSetting::default());
        assert!(moved.tui.is_empty());
        assert_eq!(moved.theme_keys(ThemeClient::Desktop), desktop, "the other client's keys stay");
        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn editor_round_trips_through_yaml_and_is_omitted_when_unset() {
        let _g = LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        let cfg = UserConfig {
            editor: Some("hx".into()),
            ..UserConfig::default()
        };
        save_user_config(&cfg).unwrap();
        let back = load_user_config().unwrap();
        assert_eq!(back.editor.as_ref().and_then(crate::ToolChoice::command), Some("hx"));

        // A default config omits the key entirely (lean on-disk form).
        let yaml = yaml_serde::to_string(&UserConfig::default()).unwrap();
        assert!(!yaml.contains("editor"), "unset editor omitted: {yaml}");
        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn terminal_colors_write_only_what_is_set() {
        let mut colors = TerminalColors::default();
        assert!(colors.is_empty());
        colors.set(1, Some("#e04f52".into()));
        colors.set(15, Some("#ffffff".into()));
        colors.set(16, Some("#000000".into()));
        assert_eq!((colors.get(1), colors.get(9), colors.get(15)), (Some("#e04f52"), None, Some("#ffffff")));
        assert_eq!(colors.get(16), None, "past the sixteen");
        let cfg = UserConfig {
            desktop: DesktopConfig {
                terminal_colors: colors.clone(),
                ..DesktopConfig::default()
            },
            ..UserConfig::default()
        };
        let text = yaml_serde::to_string(&cfg).unwrap();
        assert!(text.contains("red:\n      regular: '#e04f52'"), "{text}");
        assert!(!text.contains("black") && !text.contains("bold: null"), "{text}");
        let back: UserConfig = yaml_serde::from_str(&text).unwrap();
        assert_eq!(back.desktop.terminal_colors, colors);

        colors.set(1, None);
        colors.set(15, None);
        assert!(colors.is_empty());
        assert!(DesktopConfig { terminal_colors: colors, ..DesktopConfig::default() }.is_empty());
    }

    #[test]
    fn window_opacity_and_blur_round_trip_and_read_leniently() {
        let cfg = UserConfig {
            desktop: DesktopConfig {
                window_opacity: Some(85),
                window_blur: Some(20),
                ..DesktopConfig::default()
            },
            ..UserConfig::default()
        };
        let text = yaml_serde::to_string(&cfg).unwrap();
        assert!(text.contains("window_opacity: 85") && text.contains("window_blur: 20"), "{text}");
        let back: UserConfig = yaml_serde::from_str(&text).unwrap();
        assert_eq!(back, cfg);
        assert!(!DesktopConfig { window_blur: Some(0), ..DesktopConfig::default() }.is_empty());

        let read = |yaml: &str| {
            let cfg: UserConfig = yaml_serde::from_str(&format!("desktop:\n{yaml}\n")).unwrap();
            (cfg.desktop.window_opacity, cfg.desktop.window_blur)
        };
        assert_eq!(read("  window_opacity: 0.85"), (Some(85), None), "Ghostty's fraction");
        assert_eq!(read("  window_opacity: 1.0"), (Some(100), None));
        assert_eq!(read("  window_opacity: 1"), (Some(1), None), "a whole number is a percentage");
        assert_eq!(read("  window_opacity: 300\n  window_blur: -4"), (Some(255), Some(0)));
        assert_eq!(read("  window_opacity: lots\n  window_blur: 12.4"), (None, Some(12)));
        assert_eq!(read("  window_opacity: ~"), (None, None));
    }

    #[test]
    fn contrast_round_trips_and_reads_leniently() {
        let cfg = UserConfig {
            desktop: DesktopConfig {
                contrast: Some(60),
                ..DesktopConfig::default()
            },
            ..UserConfig::default()
        };
        let text = yaml_serde::to_string(&cfg).unwrap();
        assert!(text.contains("contrast: 60"), "{text}");
        assert_eq!(yaml_serde::from_str::<UserConfig>(&text).unwrap(), cfg);
        assert!(!cfg.desktop.is_empty());
        assert!(!yaml_serde::to_string(&UserConfig::default()).unwrap().contains("contrast"));

        let read = |v: &str| {
            let cfg: UserConfig = yaml_serde::from_str(&format!("desktop:\n  contrast: {v}\n")).unwrap();
            cfg.desktop.contrast
        };
        assert_eq!(read("40"), Some(40));
        assert_eq!(read("0.5"), Some(50), "a fraction");
        assert_eq!(read("400"), Some(255), "saturates; the app clamps");
        assert_eq!(read("-3"), Some(0));
        assert_eq!(read("high"), None, "ignored, not an error that loses the file");
        assert_eq!(read("~"), None);
    }

    #[test]
    fn option_as_meta_reads_bools_and_sides() {
        let read = |v: &str| -> OptionAsMeta {
            let cfg: UserConfig = yaml_serde::from_str(&format!("desktop:\n  option_as_meta: {v}\n")).unwrap();
            cfg.desktop.option_as_meta.unwrap()
        };
        assert_eq!(read("false"), OptionAsMeta::Off);
        assert_eq!(read("true"), OptionAsMeta::Both);
        assert_eq!(read("left"), OptionAsMeta::Left);
        assert_eq!(read("Right"), OptionAsMeta::Right);
        assert!(yaml_serde::from_str::<UserConfig>("desktop:\n  option_as_meta: sideways\n").is_err());
        for v in [OptionAsMeta::Off, OptionAsMeta::Both, OptionAsMeta::Left, OptionAsMeta::Right] {
            let text = yaml_serde::to_string(&v).unwrap();
            assert_eq!(yaml_serde::from_str::<OptionAsMeta>(&text).unwrap(), v, "{text}");
        }
        assert_eq!(yaml_serde::to_string(&OptionAsMeta::Both).unwrap().trim(), "true");
    }

    #[test]
    fn terminal_scrollbar_round_trips_and_reads_leniently() {
        for v in [TerminalScrollbar::Auto, TerminalScrollbar::Scrolling, TerminalScrollbar::Always] {
            let cfg = UserConfig {
                desktop: DesktopConfig {
                    terminal_scrollbar: Some(v),
                    ..DesktopConfig::default()
                },
                ..UserConfig::default()
            };
            let text = yaml_serde::to_string(&cfg).unwrap();
            let back: UserConfig = yaml_serde::from_str(&text).unwrap();
            assert_eq!(back, cfg, "{text}");
        }
        let text = yaml_serde::to_string(&DesktopConfig {
            terminal_scrollbar: Some(TerminalScrollbar::Scrolling),
            ..DesktopConfig::default()
        })
        .unwrap();
        assert!(text.contains("terminal_scrollbar: scrolling"), "{text}");

        let read = |v: &str| {
            let cfg: UserConfig = yaml_serde::from_str(&format!("desktop:\n  terminal_scrollbar: {v}\n")).unwrap();
            cfg.desktop.terminal_scrollbar
        };
        assert_eq!(read("auto"), Some(TerminalScrollbar::Auto));
        assert_eq!(read("Automatic"), Some(TerminalScrollbar::Auto));
        assert_eq!(read("when_scrolling"), Some(TerminalScrollbar::Scrolling));
        assert_eq!(read("ALWAYS"), Some(TerminalScrollbar::Always));
        // Unknown values are ignored, not an error that loses the file.
        assert_eq!(read("sometimes"), None);
        assert_eq!(read("3"), None);
        assert_eq!(read("~"), None);
        assert!(DesktopConfig::default().terminal_scrollbar.is_none());
    }

    #[test]
    fn restore_session_defaults_on_and_writes_only_off() {
        assert!(DesktopConfig::default().restores_session(), "unset is on");
        assert!(DesktopConfig::default().is_empty());
        let off = DesktopConfig {
            restore_session: Some(false),
            ..DesktopConfig::default()
        };
        assert!(!off.restores_session() && !off.is_empty());
        let text = yaml_serde::to_string(&UserConfig {
            desktop: off.clone(),
            ..UserConfig::default()
        })
        .unwrap();
        assert!(text.contains("restore_session: false"), "{text}");
        let back: UserConfig = yaml_serde::from_str(&text).unwrap();
        assert_eq!(back.desktop, off);
        // A file from before the setting: on.
        let old: UserConfig = yaml_serde::from_str("desktop:\n  app_icon: retro\n").unwrap();
        assert!(old.desktop.restores_session());
    }

    #[test]
    fn app_icon_round_trips_reads_leniently_and_defaults_to_command_grille() {
        for v in AppIcon::ALL {
            let cfg = UserConfig {
                desktop: DesktopConfig {
                    app_icon: Some(v),
                    ..DesktopConfig::default()
                },
                ..UserConfig::default()
            };
            let text = yaml_serde::to_string(&cfg).unwrap();
            let back: UserConfig = yaml_serde::from_str(&text).unwrap();
            assert_eq!(back, cfg, "{text}");
        }
        let text = yaml_serde::to_string(&DesktopConfig {
            app_icon: Some(AppIcon::CommandGrille),
            ..DesktopConfig::default()
        })
        .unwrap();
        assert!(text.contains("app_icon: command-grille"), "{text}");
        let text = yaml_serde::to_string(&DesktopConfig {
            app_icon: Some(AppIcon::RacingS),
            ..DesktopConfig::default()
        })
        .unwrap();
        assert!(text.contains("app_icon: racing-s"), "{text}");
        assert_eq!(AppIcon::RacingS.label(), "Racing S");
        let text = yaml_serde::to_string(&DesktopConfig {
            app_icon: Some(AppIcon::RetroRacingS),
            ..DesktopConfig::default()
        })
        .unwrap();
        assert!(text.contains("app_icon: retro-racing-s"), "{text}");
        assert_eq!(AppIcon::RetroRacingS.label(), "Retro Racing S");
        assert_eq!(AppIcon::ALL.last(), Some(&AppIcon::RetroRacingS));

        let read = |v: &str| {
            let cfg: UserConfig = yaml_serde::from_str(&format!("desktop:\n  app_icon: {v}\n")).unwrap();
            cfg.desktop.app_icon
        };
        assert_eq!(read("retro"), Some(AppIcon::Retro));
        assert_eq!(read("Command_Grille"), Some(AppIcon::CommandGrille));
        assert_eq!(read("racing-s"), Some(AppIcon::RacingS));
        assert_eq!(read("racing_s"), Some(AppIcon::RacingS));
        assert_eq!(read("Racing-S"), Some(AppIcon::RacingS));
        assert_eq!(read("retro-racing-s"), Some(AppIcon::RetroRacingS));
        assert_eq!(read("retro_racing_s"), Some(AppIcon::RetroRacingS));
        assert_eq!(read("Retro-Racing-S"), Some(AppIcon::RetroRacingS));
        // Unknown values are ignored, not an error that loses the file.
        assert_eq!(read("roadster"), None);
        assert_eq!(read("racing"), None);
        assert_eq!(read("retro-racing"), None);
        assert_eq!(read("~"), None);
        // Unset is Command Grille, and isn't written.
        assert_eq!(AppIcon::from_config(&DesktopConfig::default()), AppIcon::CommandGrille);
        assert!(DesktopConfig::default().is_empty());
        assert!(!DesktopConfig { app_icon: Some(AppIcon::Retro), ..DesktopConfig::default() }.is_empty());
    }
}
