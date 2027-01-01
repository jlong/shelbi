//! The menu bar as plain data: a pure function from the window's
//! [`CommandModel`] and the user's [`Keymaps`] to a [`MenuTree`].
//!
//! Every command the registry offers for the current state lands in a menu,
//! placed by its [`CommandKind`] family ([`place`], an exhaustive match with
//! no wildcard, so a new kind fails to compile here until it has a home).
//! The registry's fixed commands (Zen, the error log, add / switch project,
//! detach, the quit pair) keep a slot even when the registry leaves them out,
//! drawn disabled. Families whose items come and go (workspaces, reviews,
//! projects, edit targets) list what exists, with a disabled placeholder when
//! there's nothing.
//!
//! Shortcuts come from `keys.yaml` (the global mode's palette, focus and Zen
//! chords) or are the macOS standards (⌘, ⌘W ⌘Q ⌘C ...). A `keys.yaml` chord
//! becomes a key equivalent only when it is one a menu can carry (it holds
//! Ctrl, Option or Cmd, or is a function key, so a bare letter never steals
//! typing) and macOS doesn't already own it ([`reserved_by`]); those that
//! macOS owns are reported in the settings view ([`reserved_conflicts`]).
//!
//! On Linux the same tree is built with the platform's chords
//! ([`crate::keys::platform_chord`]: Ctrl+Shift where macOS has ⌘), without
//! the macOS-only window-manager items (Services, Hide, Hide Others, Show
//! All, Minimize: Hyprland owns those), and the reserved chords are the
//! app's own and the compositor's. There is no global menu bar there, so the
//! window lists the tree's client actions in the command palette
//! ([`client_entries`]) beside the registry's commands, which it lists
//! already: every menu item runs from the palette.
//!
//! gpui never appears here; `super::install` converts the tree.

use std::collections::HashSet;

use shelbi_app::command::{Command, CommandModel};
use shelbi_app::launch::shell::ShellPlace;
use shelbi_app::{CommandKind, CommandRegistry};
use shelbi_state::keymap::{format_chord, Action, GlobalAction, Key, KeyChord, Keymaps, Mods};

use crate::keys::{app_chord, display_style, MAC};

/// The menu bar: top-level menus, left to right.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MenuTree {
    pub menus: Vec<MenuSpec>,
}

/// One top-level menu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MenuSpec {
    pub title: String,
    pub items: Vec<MenuEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MenuEntry {
    Item(MenuItemSpec),
    Submenu { title: String, items: Vec<MenuEntry> },
    Separator,
    /// The system's Services submenu.
    Services,
}

/// A clickable item.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MenuItemSpec {
    pub title: String,
    pub action: MenuAction,
    /// Disabled items are drawn grayed out and do nothing.
    pub enabled: bool,
    pub checked: bool,
    pub shortcut: Option<Shortcut>,
}

/// What an item does.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum MenuAction {
    /// Run the registry command with this id (`CommandKind::from_id`), the
    /// same path the palette takes.
    Command(String),
    /// A client action outside the registry.
    App(AppCommand),
}

/// The client actions the menus offer besides registry commands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AppCommand {
    Settings,
    Hide,
    HideOthers,
    ShowAll,
    /// Close this client: every window, nothing stops (⌘Q).
    QuitClient,
    /// File ▸ New Tab (⌘T): the window's New tab, as the tab bar's `+`
    /// opens it. The client's own: the TUI has no tabs.
    NewTab,
    CloseWindow,
    Minimize,
    Zoom,
    /// Window ▸ Previous Place (⌘`): back to the window and machine the
    /// user was on last (`crate::places`).
    PreviousPlace,
    /// Window ▸ Next Place (⇧⌘`): the walk the other way.
    NextPlace,
    /// Window ▸ Show Next Tab (⇧⌘], `keys.yaml`'s `next_tab`): the tab
    /// after the selected one, wrapping. The client's own, like New Tab.
    NextTab,
    /// Window ▸ Show Previous Tab (⇧⌘[, `previous_tab`).
    PreviousTab,
    ToggleSidebar,
    CommandPalette,
    FocusSidebar,
    FocusMain,
    Cut,
    Copy,
    Paste,
    SelectAll,
    /// View ▸ Bigger (⌘+): the terminal font, a point larger.
    FontBigger,
    /// View ▸ Smaller (⌘−): the terminal font, a point smaller.
    FontSmaller,
    /// View ▸ Actual Size (⌘0): the terminal font back to the default.
    FontActualSize,
    Documentation,
    ReportIssue,
}

/// A key equivalent: the gpui keystroke it is bound as and how it reads.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Shortcut {
    /// gpui's keystroke syntax (`ctrl-p`, `alt-z`, `cmd-,`).
    pub keystroke: String,
    /// The macOS menu form (`⌃P`, `⌥Z`, `⌘,`).
    pub display: String,
}

impl AppCommand {
    /// Every client action, in menu order.
    pub const ALL: [AppCommand; 26] = [
        AppCommand::Settings,
        AppCommand::Hide,
        AppCommand::HideOthers,
        AppCommand::ShowAll,
        AppCommand::QuitClient,
        AppCommand::NewTab,
        AppCommand::CloseWindow,
        AppCommand::Minimize,
        AppCommand::Zoom,
        AppCommand::PreviousPlace,
        AppCommand::NextPlace,
        AppCommand::NextTab,
        AppCommand::PreviousTab,
        AppCommand::ToggleSidebar,
        AppCommand::CommandPalette,
        AppCommand::FocusSidebar,
        AppCommand::FocusMain,
        AppCommand::Cut,
        AppCommand::Copy,
        AppCommand::Paste,
        AppCommand::SelectAll,
        AppCommand::FontBigger,
        AppCommand::FontSmaller,
        AppCommand::FontActualSize,
        AppCommand::Documentation,
        AppCommand::ReportIssue,
    ];

    /// The action's id as a palette entry (`menu:close-window`), for the
    /// Linux palette's client entries ([`client_entries`]).
    pub fn id(self) -> &'static str {
        match self {
            AppCommand::Settings => "menu:settings",
            AppCommand::Hide => "menu:hide",
            AppCommand::HideOthers => "menu:hide-others",
            AppCommand::ShowAll => "menu:show-all",
            AppCommand::QuitClient => "menu:quit-client",
            AppCommand::NewTab => "menu:new-tab",
            AppCommand::CloseWindow => "menu:close-window",
            AppCommand::Minimize => "menu:minimize",
            AppCommand::Zoom => "menu:zoom",
            AppCommand::PreviousPlace => "menu:previous-place",
            AppCommand::NextPlace => "menu:next-place",
            AppCommand::NextTab => "menu:next-tab",
            AppCommand::PreviousTab => "menu:previous-tab",
            AppCommand::ToggleSidebar => "menu:toggle-sidebar",
            AppCommand::CommandPalette => "menu:command-palette",
            AppCommand::FocusSidebar => "menu:focus-sidebar",
            AppCommand::FocusMain => "menu:focus-main",
            AppCommand::Cut => "menu:cut",
            AppCommand::Copy => "menu:copy",
            AppCommand::Paste => "menu:paste",
            AppCommand::SelectAll => "menu:select-all",
            AppCommand::FontBigger => "menu:font-bigger",
            AppCommand::FontSmaller => "menu:font-smaller",
            AppCommand::FontActualSize => "menu:font-actual-size",
            AppCommand::Documentation => "menu:documentation",
            AppCommand::ReportIssue => "menu:report-issue",
        }
    }

    /// The action an [`id`](Self::id) names.
    pub fn from_id(id: &str) -> Option<AppCommand> {
        AppCommand::ALL.into_iter().find(|c| c.id() == id)
    }

    /// Whether this platform offers the action. Hide, Hide Others, Show All
    /// and Minimize are macOS's window manager's: on Linux Hyprland owns them
    /// (its Super binds), so they have no item, chord or palette entry there.
    pub fn offered(self) -> bool {
        MAC || !matches!(
            self,
            AppCommand::Hide | AppCommand::HideOthers | AppCommand::ShowAll | AppCommand::Minimize
        )
    }
}

/// The macOS-standard shortcuts, as `keys.yaml` chord strings. These are the
/// app's own bindings (`super::bind_fixed_keys` binds the same table), never
/// read from `keys.yaml`. Written in their macOS form: [`fixed_chord`] spells
/// each for the platform (Ctrl+Shift on Linux).
pub const FIXED_SHORTCUTS: &[(AppCommand, &str)] = &[
    (AppCommand::Settings, "super-,"),
    (AppCommand::Hide, "super-h"),
    (AppCommand::HideOthers, "alt-super-h"),
    (AppCommand::QuitClient, "super-q"),
    (AppCommand::CloseWindow, "super-w"),
    (AppCommand::Minimize, "super-m"),
    (AppCommand::ToggleSidebar, "ctrl-super-s"),
    (AppCommand::Cut, "super-x"),
    (AppCommand::Copy, "super-c"),
    (AppCommand::Paste, "super-v"),
    (AppCommand::SelectAll, "super-a"),
];

/// A [`FIXED_SHORTCUTS`] entry's chord on this platform, `None` for one the
/// platform doesn't offer ([`AppCommand::offered`]).
pub fn fixed_chord(command: AppCommand) -> Option<KeyChord> {
    if !command.offered() {
        return None;
    }
    let (_, spec) = FIXED_SHORTCUTS.iter().find(|(c, _)| *c == command)?;
    Some(app_chord(spec))
}

/// What a fixed shortcut does, for the reserved-chord report on Linux.
fn fixed_name(command: AppCommand) -> &'static str {
    match command {
        AppCommand::Settings => "Settings",
        AppCommand::Hide => "Hide Shelbi",
        AppCommand::HideOthers => "Hide Others",
        AppCommand::QuitClient => "Quit",
        AppCommand::CloseWindow => "Close Window",
        AppCommand::Minimize => "Minimize",
        AppCommand::ToggleSidebar => "Show Sidebar",
        AppCommand::Cut => "Cut",
        AppCommand::Copy => "Copy",
        AppCommand::Paste => "Paste",
        AppCommand::SelectAll => "Select All",
        _ => "Shelbi",
    }
}

/// Who owns the reserved chords, as the conflict report names it.
const RESERVED_OWNER: &str = if MAC { "macOS" } else { "the desktop" };

/// Chords the Linux desktop (Hyprland and Omarchy's defaults) takes before
/// any app sees them, with what they do. Every Super chord is the
/// compositor's too ([`reserved_by`]).
const LINUX_RESERVED: &[(&str, &str)] = &[
    ("alt-tab", "switching windows"),
    ("alt-shift-tab", "switching windows"),
    ("ctrl-alt-tab", "switching monitors"),
    ("ctrl-alt-shift-tab", "switching monitors"),
    ("ctrl-alt-delete", "the system menu"),
    ("alt-space", "dictation"),
];

/// Chords macOS (or the standard app menus) already own, with what they do.
/// A `keys.yaml` binding on one of these never reaches Shelbi reliably.
const RESERVED: &[(&str, &str)] = &[
    ("super-q", "Quit"),
    ("super-w", "Close Window"),
    ("super-h", "Hide Shelbi"),
    ("alt-super-h", "Hide Others"),
    ("super-m", "Minimize"),
    ("super-,", "Settings"),
    ("super-x", "Cut"),
    ("super-c", "Copy"),
    ("super-v", "Paste"),
    ("super-a", "Select All"),
    ("super-z", "Undo"),
    ("shift-super-z", "Redo"),
    ("super-tab", "the app switcher"),
    ("super-space", "Spotlight"),
    ("super-`", "cycling windows"),
    ("shift-super-`", "cycling windows"),
    ("alt-super-esc", "Force Quit"),
    ("shift-super-3", "screenshots"),
    ("shift-super-4", "screenshots"),
    ("shift-super-5", "screenshots"),
    ("ctrl-super-q", "Lock Screen"),
    ("ctrl-super-f", "Full Screen"),
    ("ctrl-super-s", "Show Sidebar"),
    ("ctrl-super-space", "Emoji & Symbols"),
    ("ctrl-space", "switching input sources"),
    ("ctrl-up", "Mission Control"),
    ("ctrl-down", "App Exposé"),
    ("ctrl-left", "switching Spaces"),
    ("ctrl-right", "switching Spaces"),
];

/// What the platform uses `chord` for, when it is reserved: macOS's
/// standard chords there; on Linux the app's own fixed chords (Ctrl+Shift+Q,
/// Ctrl+Shift+C ...), every Super chord (Hyprland's) and the desktop's few
/// others ([`LINUX_RESERVED`]).
pub fn reserved_by(chord: &KeyChord) -> Option<&'static str> {
    let canonical = chord.canonical();
    let table = |table: &'static [(&'static str, &'static str)]| {
        table.iter().find_map(|(spec, what)| {
            let reserved = KeyChord::parse(spec).ok()?;
            (reserved.canonical() == canonical).then_some(*what)
        })
    };
    if MAC {
        return table(RESERVED);
    }
    if chord.mods.contains(Mods::SUPER) {
        return Some("Hyprland's Super shortcuts");
    }
    FIXED_SHORTCUTS
        .iter()
        .find_map(|(command, _)| {
            let fixed = fixed_chord(*command)?;
            (fixed.canonical() == canonical).then(|| fixed_name(*command))
        })
        .or_else(|| table(LINUX_RESERVED))
}

/// A `keys.yaml` binding macOS already owns.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShortcutConflict {
    /// The action's mode in `keys.yaml` (`global`, `kanban`, ...).
    pub mode: &'static str,
    /// The action's `keys.yaml` key (`open_palette`).
    pub action: &'static str,
    /// The chord as a menu shows it (`⌘W`).
    pub chord: String,
    /// What macOS uses it for.
    pub reserved_by: &'static str,
}

impl ShortcutConflict {
    /// The Keybindings page's callout: the consequence first, then who
    /// takes the chord (the action it's bound to is the callout's detail).
    pub fn message(&self) -> String {
        format!("{} won't reach Shelbi: {} uses it for {}.", self.chord, RESERVED_OWNER, self.reserved_by)
    }
}

/// Every binding in `keymaps` that a reserved macOS chord shadows, in
/// `keys.yaml` order (mode, then action).
pub fn reserved_conflicts(keymaps: &Keymaps) -> Vec<ShortcutConflict> {
    let mut out = Vec::new();
    for action in Action::all() {
        for chord in keymaps.chords(action) {
            if let Some(what) = reserved_by(&chord) {
                out.push(ShortcutConflict {
                    mode: action.mode(),
                    action: action.key_name(),
                    chord: format_chord(&chord, display_style()),
                    reserved_by: what,
                });
            }
        }
    }
    out
}

/// `chord` as a menu key equivalent, or `None` when a menu can't carry it
/// (no Ctrl / Option / Cmd and not a function key: a bare `q` would steal
/// typing) or macOS already owns it.
pub fn menu_shortcut(chord: &KeyChord) -> Option<Shortcut> {
    let modified = chord
        .mods
        .intersects(Mods::CONTROL | Mods::ALT | Mods::SUPER);
    if !modified && !matches!(chord.code, Key::F(_)) {
        return None;
    }
    if reserved_by(chord).is_some() {
        return None;
    }
    shortcut(chord)
}

/// The first chord bound to a global `action` that a menu can carry.
fn global_shortcut(keymaps: &Keymaps, action: GlobalAction) -> Option<Shortcut> {
    keymaps
        .global
        .chords_for(action)
        .into_iter()
        .find_map(menu_shortcut)
}

/// The terminal font zoom items' shortcuts (⌘+ ⌘− ⌘0, Ctrl+Shift+=
/// Ctrl+Shift+- Ctrl+Shift+0 on Linux). The window takes the chords itself
/// (`crate::keys::font_zoom`); here they label the items.
pub fn font_zoom_shortcut(command: AppCommand) -> Option<Shortcut> {
    use crate::elements::terminal::FontZoom;
    let step = match command {
        AppCommand::FontBigger => FontZoom::Bigger,
        AppCommand::FontSmaller => FontZoom::Smaller,
        AppCommand::FontActualSize => FontZoom::ActualSize,
        _ => return None,
    };
    shortcut(&crate::keys::font_zoom_chord(step))
}

/// Window ▸ Previous Place's and Next Place's shortcuts (⌘` and ⇧⌘`;
/// Ctrl+Shift+` and Ctrl+Shift+Alt+` on Linux). The window takes the chords
/// itself (`crate::keys::place_step`); here they label the items.
pub fn place_shortcut(command: AppCommand) -> Option<Shortcut> {
    match command {
        AppCommand::PreviousPlace => shortcut(&crate::keys::previous_place_chord()),
        AppCommand::NextPlace => shortcut(&crate::keys::next_place_chord()),
        _ => None,
    }
}

/// File ▸ New Tab's shortcut (⌘T, Ctrl+Shift+T on Linux). The window takes
/// the chord itself (`crate::keys::new_tab_chord`); here it labels the item.
pub fn new_tab_shortcut(command: AppCommand) -> Option<Shortcut> {
    (command == AppCommand::NewTab).then(|| shortcut(&crate::keys::new_tab_chord())).flatten()
}

/// A [`FIXED_SHORTCUTS`] entry's shortcut on this platform.
pub fn fixed_shortcut(command: AppCommand) -> Option<Shortcut> {
    shortcut(&fixed_chord(command)?)
}

/// Render `chord` both ways, or `None` for a key with no gpui name.
fn shortcut(chord: &KeyChord) -> Option<Shortcut> {
    Some(Shortcut {
        keystroke: keystroke(chord)?,
        display: format_chord(chord, display_style()),
    })
}

/// `chord` in gpui's keystroke syntax: `ctrl-alt-shift-cmd-<key>`, with
/// gpui's key names (`space`, `escape`, `pageup`, `f5`). On Linux a symbol
/// held with Shift and Ctrl or Alt is spelled as gpui's Linux keyboard
/// reports it, the shifted symbol without Shift (`ctrl-<` for
/// Ctrl+Shift+,), so a binding matches the key.
pub fn keystroke(chord: &KeyChord) -> Option<String> {
    keystroke_in(chord, MAC)
}

/// [`keystroke`] under macOS's conventions (`mac`) or Linux's.
pub(crate) fn keystroke_in(chord: &KeyChord, mac: bool) -> Option<String> {
    let mut mods = chord.mods;
    let key = match chord.code {
        Key::Char(' ') => "space".to_string(),
        Key::Char(c) if c.is_ascii_uppercase() => {
            mods |= Mods::SHIFT;
            c.to_ascii_lowercase().to_string()
        }
        Key::Char(c)
            if !mac
                && mods.contains(Mods::SHIFT)
                && mods.intersects(Mods::CONTROL | Mods::ALT)
                && crate::keys::shifted(c).is_some() =>
        {
            mods = mods.without(Mods::SHIFT);
            crate::keys::shifted(c).unwrap_or(c).to_string()
        }
        Key::Char(c) => c.to_string(),
        Key::Up => "up".into(),
        Key::Down => "down".into(),
        Key::Left => "left".into(),
        Key::Right => "right".into(),
        Key::Enter => "enter".into(),
        Key::Esc => "escape".into(),
        Key::Tab => "tab".into(),
        Key::BackTab => {
            mods |= Mods::SHIFT;
            "tab".into()
        }
        Key::Backspace => "backspace".into(),
        Key::Delete => "delete".into(),
        Key::Insert => "insert".into(),
        Key::Home => "home".into(),
        Key::End => "end".into(),
        Key::PageUp => "pageup".into(),
        Key::PageDown => "pagedown".into(),
        Key::F(n) => format!("f{n}"),
    };
    let mut out = String::new();
    for (bit, name) in [
        (Mods::CONTROL, "ctrl-"),
        (Mods::ALT, "alt-"),
        (Mods::SHIFT, "shift-"),
        (Mods::SUPER, "cmd-"),
    ] {
        if mods.contains(bit) {
            out.push_str(name);
        }
    }
    out.push_str(&key);
    Some(out)
}

// ---------------------------------------------------------------------------
// Placement: where each command family lives.
// ---------------------------------------------------------------------------

/// Where a registry command lives in the menu bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Placement {
    /// Go: the nav views.
    GoView,
    /// Go ▸ Workspaces.
    GoWorkspace,
    /// Go ▸ Reviews ▸ <task>: open, approve, reject.
    GoReview,
    /// View: the Zen toggle and the error log.
    View,
    /// File: add / switch project, open project, edit configuration.
    File,
    /// The app menu: detach and the quit pair.
    App,
    /// Help: Send Feedback…, Acknowledgements.
    Help,
    /// Window ▸ Panes: the split-pane commands.
    Window,
    /// Board-only mutations the registry never lists (they act on a card).
    Board,
    /// The palette's search results (an issue, a Changelog entry), which the
    /// registry never lists either.
    Search,
}

/// The menu family of `kind`. No wildcard arm: a new kind must be placed.
pub fn place(kind: &CommandKind) -> Placement {
    match kind {
        CommandKind::ShowView(_) => Placement::GoView,
        CommandKind::FocusWorkspace { .. } => Placement::GoWorkspace,
        CommandKind::LoadReview { .. } => Placement::GoReview,
        CommandKind::ApproveReview { .. } => Placement::GoReview,
        CommandKind::RejectReview { .. } => Placement::GoReview,
        CommandKind::ToggleZen => Placement::View,
        CommandKind::OpenErrorLog => Placement::View,
        // View ▸ Switch Orchestrator Provider…, beside the error log.
        CommandKind::SwitchOrchestrator => Placement::View,
        // View ▸ Switch Provider…, over the worker session shown.
        CommandKind::SwitchSession { .. } => Placement::View,
        // View ▸ Open in Terminal View, live in a native remote window.
        CommandKind::OpenTerminalView => Placement::View,
        // File ▸ Open Shell and its project and workspace variants.
        CommandKind::OpenShell { .. } => Placement::File,
        CommandKind::OpenSettings => Placement::App,
        CommandKind::SendFeedback => Placement::Help,
        CommandKind::OpenAbout => Placement::App,
        CommandKind::OpenAcknowledgements => Placement::Help,
        // View ▸ Change Theme…, beside the other looks.
        CommandKind::ChangeTheme => Placement::View,
        CommandKind::SwitchProject { .. } => Placement::File,
        CommandKind::AddProject => Placement::File,
        CommandKind::NewIssue => Placement::File,
        CommandKind::ConnectTracker => Placement::File,
        // Shelbi ▸ Connect to Remote Session…, under Settings… (Figma's
        // application menu).
        CommandKind::ConnectRemote => Placement::App,
        CommandKind::ShowLaunchScreen => Placement::File,
        CommandKind::NewWindow => Placement::File,
        // View ▸ Switch Machine…, live while the machine switcher shows.
        CommandKind::SwitchMachine => Placement::View,
        // View ▸ Simulators…, beside the machine's other things.
        CommandKind::ListSimulators => Placement::View,
        // File ▸ Print…, where every app has it.
        CommandKind::Print => Placement::File,
        // Window ▸ Panes, where iTerm's and Ghostty's split commands are.
        CommandKind::Pane(_) => Placement::Window,
        CommandKind::OpenEditor { .. } => Placement::File,
        CommandKind::Detach => Placement::App,
        CommandKind::DetachOtherClients => Placement::App,
        CommandKind::QuitProject => Placement::App,
        CommandKind::CloseOtherProjects => Placement::File,
        CommandKind::QuitShelbi => Placement::App,
        CommandKind::MoveIssue { .. }
        | CommandKind::StartIssue { .. }
        | CommandKind::AssignIssue { .. }
        | CommandKind::EditIssue { .. }
        | CommandKind::AddIssue { .. }
        | CommandKind::PrioritizeIssue { .. }
        | CommandKind::SetIssueWorkflow { .. }
        | CommandKind::DeleteIssue { .. }
        | CommandKind::MoveIssueHome { .. } => Placement::Board,
        CommandKind::OpenIssue { .. } | CommandKind::OpenChangelogEntry { .. } | CommandKind::OpenDoc { .. } => {
            Placement::Search
        }
    }
}

// ---------------------------------------------------------------------------
// The builder.
// ---------------------------------------------------------------------------

/// What the menus are built from besides the command model.
#[derive(Debug, Clone, Copy, Default)]
pub struct WindowFacts {
    /// The sidebar is hidden (the toggle reads "Show Sidebar").
    pub sidebar_collapsed: bool,
    /// The main area shows the Orchestrator view: View ▸ Switch Provider…
    /// is the orchestrator's switch there.
    pub orchestrator_shown: bool,
}

/// The menu bar for `model` with `keymaps`' shortcuts.
pub fn build(model: &CommandModel, keymaps: &Keymaps, facts: WindowFacts) -> MenuTree {
    // What this window can't run (a remote window's far writes) is drawn
    // disabled: dropped here, so its fixed slot shows gray and a family
    // (the edit targets) shows its empty placeholder.
    let commands: Vec<Command> = CommandRegistry::new()
        .commands(model)
        .into_iter()
        .filter(|c| model.unavailable(c.kind()).is_none())
        .collect();
    let available: HashSet<&str> = commands.iter().map(Command::id).collect();
    let by_place = |p: Placement| commands.iter().filter(move |c| place(c.kind()) == p);

    // A fixed slot: the registry's command when it is offered, else the same
    // item disabled.
    let slot = |id: &str, title: &str, shortcut: Option<Shortcut>| -> MenuEntry {
        let enabled = available.contains(id);
        MenuEntry::Item(MenuItemSpec {
            title: title.to_string(),
            action: MenuAction::Command(id.to_string()),
            enabled,
            checked: false,
            // A disabled item can't fire, so it shows no key equivalent.
            shortcut: if enabled { shortcut } else { None },
        })
    };

    MenuTree {
        menus: vec![
            app_menu(&slot),
            file_menu(model, keymaps, &by_place, &slot),
            edit_menu(),
            view_menu(model, keymaps, facts, &slot),
            go_menu(model, &by_place),
            window_menu(model, keymaps, &slot),
            help_menu(&slot),
        ],
    }
}

fn app_menu(slot: &impl Fn(&str, &str, Option<Shortcut>) -> MenuEntry) -> MenuSpec {
    MenuSpec {
        title: "Shelbi".into(),
        items: [
            // The registry's About, as the palette runs it.
            slot("action:about", "About Shelbi", None),
            MenuEntry::Separator,
            // The registry's Settings, with ⌘, (bound to the window's
            // OpenSettings for good; here it labels the item).
            slot("action:settings", "Settings…", fixed_shortcut(AppCommand::Settings)),
            // Under Settings… (Figma's application menu, 2544:10362).
            slot("action:connect-remote", "Connect to Remote Session…", None),
            MenuEntry::Separator,
        ]
        .into_iter()
        .chain(MAC.then_some([MenuEntry::Services, MenuEntry::Separator]).into_iter().flatten())
        .chain([
            // Detach closes this client like ⌘Q (agents keep running); the
            // registry offers it, so it is here too.
            slot("action:detach", "Detach", None),
            slot("action:detach-others", "Detach Other Clients", None),
            MenuEntry::Separator,
            // The two that stop agents: confirmed, and never on a key.
            slot("action:quit-project", "Quit Project…", None),
            slot("action:quit-shelbi", "Quit Shelbi and Stop All Agents…", None),
            MenuEntry::Separator,
        ])
        .chain(
            MAC.then(|| {
                [
                    app("Hide Shelbi", AppCommand::Hide),
                    app("Hide Others", AppCommand::HideOthers),
                    app("Show All", AppCommand::ShowAll),
                    MenuEntry::Separator,
                ]
            })
            .into_iter()
            .flatten(),
        )
        .chain([app("Quit Shelbi", AppCommand::QuitClient)])
        .collect(),
    }
}

fn file_menu<'a, I: Iterator<Item = &'a Command>>(
    model: &CommandModel,
    keymaps: &Keymaps,
    by_place: &impl Fn(Placement) -> I,
    slot: &impl Fn(&str, &str, Option<Shortcut>) -> MenuEntry,
) -> MenuSpec {
    let mut projects = Vec::new();
    let mut editors = Vec::new();
    let mut shells = Vec::new();
    for c in by_place(Placement::File) {
        match c.kind() {
            CommandKind::SwitchProject { project } if !project.is_empty() => {
                let label = model
                    .other_projects
                    .iter()
                    .find(|p| &p.slug == project)
                    .map_or(project.as_str(), |p| p.label.as_str());
                projects.push(command(c, label));
            }
            CommandKind::OpenEditor { .. } => editors.push(command(c, c.title())),
            // Each only where its folder is on this machine (the registry's
            // rule), so they come and go with the tab and the selection.
            CommandKind::OpenShell { place } => shells.push(command(c, shell_title(place))),
            // The fixed slots below.
            _ => {}
        }
    }
    // ⌘N (Ctrl+Shift+N on Linux): the window takes the chord itself
    // (`crate::keys::new_window_chord`); here it labels the item. A new
    // window opens on a New tab.
    let new_window = shortcut(&crate::keys::new_window_chord());
    // ⌘P (keys.yaml's `global.print`): the window takes the key itself
    // (`crate::keys::is_print`); here it labels the item.
    let print = global_shortcut(keymaps, GlobalAction::Print);
    let mut items = vec![
        // ⌘T: a New tab in this window, as the tab bar's `+` opens.
        app("New Tab", AppCommand::NewTab),
        slot("action:new-window", "New Window", new_window),
        // The launch window: the projects here and the recent remote
        // sessions.
        slot("action:launch-screen", "Show Launch Screen", None),
        MenuEntry::Separator,
    ];
    if !shells.is_empty() {
        items.extend(shells);
        items.push(MenuEntry::Separator);
    }
    MenuSpec {
        title: "File".into(),
        items: items
            .into_iter()
            .chain([
                slot("action:add-project", "Add Project…", None),
                slot("action:switch-project", "Switch Project…", None),
                submenu("Open Project", projects, "No Other Projects"),
                MenuEntry::Separator,
                slot("action:new-issue", "New Issue…", None),
                slot("action:connect-tracker", "Connect to Issue Tracker…", None),
                MenuEntry::Separator,
                submenu("Edit Configuration", editors, "Nothing to Edit"),
                MenuEntry::Separator,
                // The focused document, issue, result or entry; gray while
                // nothing printable has the focus (`print-documents`).
                slot(shelbi_app::command::PRINT, "Print\u{2026}", print),
                MenuEntry::Separator,
                // The shown project's tab closes as its `×` does: the registry's
                // Quit Project, confirmed (it stops the project's agents).
                slot("action:quit-project", "Close Project…", None),
                // Every other tab's project, after one confirmation.
                slot("action:close-other-projects", "Close All Other Projects…", None),
                app("Close Window", AppCommand::CloseWindow),
            ])
            .collect(),
    }
}

/// An Open shell command's File menu title, in the menu bar's title case.
fn shell_title(place: &ShellPlace) -> &'static str {
    match place {
        ShellPlace::Home => "Open Shell",
        ShellPlace::Project => "Open Shell in Current Project",
        ShellPlace::Workspace(_) => "Open Shell in Current Workspace",
    }
}

fn edit_menu() -> MenuSpec {
    MenuSpec {
        title: "Edit".into(),
        items: vec![
            app("Cut", AppCommand::Cut),
            app("Copy", AppCommand::Copy),
            app("Paste", AppCommand::Paste),
            app("Select All", AppCommand::SelectAll),
        ],
    }
}

fn view_menu(
    model: &CommandModel,
    keymaps: &Keymaps,
    facts: WindowFacts,
    slot: &impl Fn(&str, &str, Option<Shortcut>) -> MenuEntry,
) -> MenuSpec {
    let keyed = |title: &str, command: AppCommand, action: GlobalAction| {
        MenuEntry::Item(MenuItemSpec {
            shortcut: global_shortcut(keymaps, action),
            ..app_item(title, command)
        })
    };
    let zen_title = if model.zen_on {
        "Turn Zen Mode Off"
    } else {
        "Turn Zen Mode On"
    };
    MenuSpec {
        title: "View".into(),
        items: vec![
            keyed("Command Palette", AppCommand::CommandPalette, GlobalAction::OpenPalette),
            app(
                if facts.sidebar_collapsed {
                    "Show Sidebar"
                } else {
                    "Hide Sidebar"
                },
                AppCommand::ToggleSidebar,
            ),
            MenuEntry::Separator,
            // On Linux the window's own Ctrl+Shift+H, which a terminal never
            // keeps (`keys.yaml`'s Ctrl+H is the terminal's there).
            match crate::keys::focus_sidebar_chord() {
                Some(chord) => MenuEntry::Item(MenuItemSpec {
                    shortcut: shortcut(&chord),
                    ..app_item("Focus Sidebar", AppCommand::FocusSidebar)
                }),
                None => keyed("Focus Sidebar", AppCommand::FocusSidebar, GlobalAction::FocusSidebar),
            },
            keyed("Focus Main Area", AppCommand::FocusMain, GlobalAction::FocusMain),
            MenuEntry::Separator,
            // The registry's Change Theme… (Settings ▸ General's theme).
            slot("action:change-theme", "Change Theme\u{2026}", None),
            MenuEntry::Separator,
            // The terminal font, in every terminal pane (the window zoom is
            // Window ▸ Zoom).
            app("Bigger", AppCommand::FontBigger),
            app("Smaller", AppCommand::FontSmaller),
            app("Actual Size", AppCommand::FontActualSize),
            MenuEntry::Separator,
            slot(
                "action:toggle-zen",
                zen_title,
                global_shortcut(keymaps, GlobalAction::ZenToggle),
            ),
            slot("action:error-log", "Error Log", None),
            // The shown session's switch, as its chip opens it: the worker's
            // (the registry's Switch Provider · <workspace>), the
            // orchestrator's over its view, gray where no session shows.
            slot(&switch_provider_id(model, facts), "Switch Provider…", None),
            slot("action:switch-orchestrator", "Switch Orchestrator Provider…", None),
            MenuEntry::Separator,
            // A native remote window's project in the far TUI (`ssh -t`);
            // gray in a window on this machine.
            slot("action:open-terminal-view", "Open in Terminal View", None),
            // This Mac's simulators, to open in a pane or stop.
            slot(shelbi_app::command::SIMULATORS, "Simulators\u{2026}", None),
        ]
        .into_iter()
        // The machine switcher's menu (⇧⌘M): in the menu only while the
        // switcher shows (plan 6.2), so a Mac with no remote sees no change.
        .chain(model.switch_machine.then(|| {
            slot(
                shelbi_app::command::SWITCH_MACHINE,
                "Switch Machine\u{2026}",
                shortcut(&crate::keys::switch_machine_chord()),
            )
        }))
        .collect(),
    }
}

/// What View ▸ Switch Provider… runs: the shown worker session's switch, else
/// the orchestrator's over its view, else nothing (a bare id the registry
/// never offers, so the item is gray).
fn switch_provider_id(model: &CommandModel, facts: WindowFacts) -> String {
    match &model.switch_session {
        Some(session) => format!("action:switch-session:{}", session.workspace),
        None if facts.orchestrator_shown => "action:switch-orchestrator".to_string(),
        None => "action:switch-session".to_string(),
    }
}

fn go_menu<'a, I: Iterator<Item = &'a Command>>(
    model: &CommandModel,
    by_place: &impl Fn(Placement) -> I,
) -> MenuSpec {
    // The nav views, with the sidebar's chords (⌘O ⌘I ⌘L ⌘D; the window takes
    // them itself, the menu labels them). A view off the nav (Settings ▸
    // Navigation) keeps no chord.
    let mut items: Vec<MenuEntry> = by_place(Placement::GoView)
        .map(|c| match c.kind() {
            CommandKind::ShowView(view) => {
                let mut entry = command(c, c.title());
                let in_nav = model.views.iter().any(|v| v.view == *view && v.in_nav);
                if let MenuEntry::Item(item) = &mut entry {
                    item.shortcut = crate::keys::nav_view_chord(view)
                        .filter(|_| in_nav)
                        .and_then(|chord| shortcut(&chord));
                }
                entry
            }
            _ => command(c, c.title()),
        })
        .collect();
    items.push(MenuEntry::Separator);

    let workspaces = by_place(Placement::GoWorkspace)
        .map(|c| command(c, c.title()))
        .collect();
    items.push(submenu("Workspaces", workspaces, "No Workspaces"));

    // One submenu per review task: open it, approve, reject.
    let review_cmds: Vec<&Command> = by_place(Placement::GoReview).collect();
    let reviews = model
        .reviews
        .iter()
        .map(|r| {
            let of_task = |kind: &dyn Fn(&CommandKind) -> bool, title: &str| {
                review_cmds
                    .iter()
                    .find(|c| kind(c.kind()))
                    .map(|c| command(c, title))
            };
            let id = r.task_id.as_str();
            let entries = [
                of_task(
                    &|k| matches!(k, CommandKind::LoadReview { task_id } if task_id == id),
                    "Open Review",
                ),
                of_task(
                    &|k| matches!(k, CommandKind::ApproveReview { id: t } if t == id),
                    "Approve",
                ),
                of_task(
                    &|k| matches!(k, CommandKind::RejectReview { id: t, .. } if t == id),
                    "Reject…",
                ),
            ];
            MenuEntry::Submenu {
                title: r.title.clone(),
                items: entries.into_iter().flatten().collect(),
            }
        })
        .collect();
    items.push(submenu("Reviews", reviews, "No Reviews"));
    MenuSpec {
        title: "Go".into(),
        items,
    }
}

fn window_menu(
    model: &CommandModel,
    keymaps: &Keymaps,
    slot: &impl Fn(&str, &str, Option<Shortcut>) -> MenuEntry,
) -> MenuSpec {
    // The tab steps carry `keys.yaml`'s chords (⇧⌘] and ⇧⌘[ by default).
    // The window takes the keys itself (`crate::keys::tab_step`); here they
    // label the items.
    let keyed = |title: &str, command: AppCommand, action: GlobalAction| {
        MenuEntry::Item(MenuItemSpec {
            shortcut: global_shortcut(keymaps, action),
            ..app_item(title, command)
        })
    };
    // AppKit appends the open windows itself (this is the app's Windows
    // menu), each titled with the project it shows now (the title follows a
    // switch), the key one checked.
    MenuSpec {
        title: "Window".into(),
        items: [
            AppCommand::Minimize.offered().then(|| app("Minimize", AppCommand::Minimize)),
            Some(app("Zoom", AppCommand::Zoom)),
            Some(MenuEntry::Separator),
            Some(MenuEntry::Submenu { title: "Panes".into(), items: panes_menu(model, slot) }),
            Some(MenuEntry::Separator),
            // ⌘` and ⇧⌘`: the windows and, with a remote in use, the
            // machines, most recent first (with no remote, the most recent
            // window: what AppKit's ⌘` cycling became), over the window list.
            Some(app("Previous Place", AppCommand::PreviousPlace)),
            Some(app("Next Place", AppCommand::NextPlace)),
            Some(MenuEntry::Separator),
            Some(keyed("Show Next Tab", AppCommand::NextTab, GlobalAction::NextTab)),
            Some(keyed("Show Previous Tab", AppCommand::PreviousTab, GlobalAction::PreviousTab)),
            Some(MenuEntry::Separator),
        ]
        .into_iter()
        .flatten()
        .collect(),
    }
}

/// Window ▸ Panes (plan 3.3): Split Right, Split Down, Close Pane, Zoom Pane
/// and Equalize Panes, then the focus, resize and swap groups, each with its
/// pane chord ([`crate::keys::PANE_CHORDS`]). Each is a fixed slot, gray
/// where the registry doesn't list it (no split for the New tab, Close Pane
/// over the main pane, the rest in a tab of one pane). The window takes the
/// chords itself; here they label the items.
fn panes_menu(model: &CommandModel, slot: &impl Fn(&str, &str, Option<Shortcut>) -> MenuEntry) -> Vec<MenuEntry> {
    use shelbi_app::panes::PaneCommand;
    let zoomed = model.panes.is_some_and(|p| p.zoomed);
    let mut items = Vec::new();
    for command in PaneCommand::all() {
        // A group starts at the first focus, resize and swap command.
        if matches!(
            command,
            PaneCommand::Focus(shelbi_app::panes::Direction::Left)
                | PaneCommand::Resize(shelbi_app::panes::Direction::Left)
                | PaneCommand::Swap(shelbi_app::panes::Direction::Left)
        ) {
            items.push(MenuEntry::Separator);
        }
        let chord = crate::keys::pane_chord_for(command);
        items.push(slot(&command.id(), &command.title(zoomed), shortcut(&chord)));
    }
    items
}

fn help_menu(slot: &impl Fn(&str, &str, Option<Shortcut>) -> MenuEntry) -> MenuSpec {
    MenuSpec {
        title: "Help".into(),
        items: vec![
            app("Shelbi Documentation", AppCommand::Documentation),
            app("Report an Issue", AppCommand::ReportIssue),
            // The registry's Send Feedback: Contact Us, as the sidebar
            // footer's megaphone opens it.
            slot("action:send-feedback", "Send Feedback\u{2026}", None),
            MenuEntry::Separator,
            // The registry's Acknowledgements, as About's link opens it.
            slot("action:acknowledgements", "Acknowledgements", None),
        ],
    }
}

/// Where Help ▸ Report an Issue goes.
pub const ISSUES_URL: &str = "https://github.com/jlong/shelbi/issues";

fn app_item(title: &str, command: AppCommand) -> MenuItemSpec {
    MenuItemSpec {
        title: title.to_string(),
        action: MenuAction::App(command),
        enabled: true,
        checked: false,
        shortcut: fixed_shortcut(command)
            .or_else(|| font_zoom_shortcut(command))
            .or_else(|| new_tab_shortcut(command))
            .or_else(|| place_shortcut(command)),
    }
}

fn app(title: &str, command: AppCommand) -> MenuEntry {
    MenuEntry::Item(app_item(title, command))
}

/// An available registry command.
fn command(c: &Command, title: &str) -> MenuEntry {
    MenuEntry::Item(MenuItemSpec {
        title: title.to_string(),
        action: MenuAction::Command(c.id().to_string()),
        enabled: true,
        checked: false,
        shortcut: None,
    })
}

/// A submenu of `items`, or of one disabled `empty` line when there are none.
fn submenu(title: &str, items: Vec<MenuEntry>, empty: &str) -> MenuEntry {
    let items = if items.is_empty() {
        // Disabled, so its action never fires.
        vec![MenuEntry::Item(MenuItemSpec {
            enabled: false,
            ..app_item(empty, AppCommand::Documentation)
        })]
    } else {
        items
    };
    MenuEntry::Submenu {
        title: title.to_string(),
        items,
    }
}

/// Every item in `entries`, depth first.
pub fn items(entries: &[MenuEntry]) -> Vec<&MenuItemSpec> {
    let mut out = Vec::new();
    for e in entries {
        match e {
            MenuEntry::Item(item) => out.push(item),
            MenuEntry::Submenu { items: sub, .. } => out.extend(items(sub)),
            MenuEntry::Separator | MenuEntry::Services => {}
        }
    }
    out
}

/// A client action as the Linux palette lists it: its id
/// ([`AppCommand::id`]), its menu's title, and its shortcut as this platform
/// writes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientEntry {
    pub command: AppCommand,
    pub title: String,
    pub shortcut: Option<String>,
}

/// The tree's client actions (the items that aren't registry commands,
/// which the palette lists already), in menu order, for the palette on a
/// platform without a menu bar. Command Palette is left out: the palette is
/// open.
pub fn client_entries(tree: &MenuTree) -> Vec<ClientEntry> {
    let mut seen = HashSet::new();
    tree.items()
        .into_iter()
        .filter_map(|item| match item.action {
            MenuAction::App(command) if command != AppCommand::CommandPalette && item.enabled => Some(ClientEntry {
                command,
                title: item.title.clone(),
                shortcut: item.shortcut.as_ref().map(|s| s.display.clone()),
            }),
            _ => None,
        })
        .filter(|e| seen.insert(e.command))
        .collect()
}

impl MenuTree {
    /// Every item in the bar, menu by menu.
    pub fn items(&self) -> Vec<&MenuItemSpec> {
        self.menus.iter().flat_map(|m| items(&m.items)).collect()
    }

    /// The menu titled `title`.
    #[cfg(test)]
    pub fn menu(&self, title: &str) -> Option<&MenuSpec> {
        self.menus.iter().find(|m| m.title == title)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use shelbi_app::command::{
        EditItem, SWITCH_MACHINE, ProjectItem, ReviewItem, SessionSwitchItem, ViewItem, WorkspaceItem,
    };
    use shelbi_app::{EditTarget, View};

    fn defaults() -> Keymaps {
        shelbi_state::keymap::validate_keymaps_yaml("", None).0
    }

    fn keymaps(yaml: &str) -> Keymaps {
        shelbi_state::keymap::validate_keymaps_yaml(yaml, None).0
    }

    /// A project with two nav views, a workspace, a review,
    /// another project, an edit target and a second client.
    fn fixture() -> CommandModel {
        let view = |id: &str, title: &str, view: View| ViewItem {
            id: id.into(),
            title: title.into(),
            view,
            decoration: None,
            in_nav: true,
        };
        CommandModel {
            print: None,
            print_shortcut: None,
            project: Some("web".into()),
            zen_on: false,
            zen_shortcut: None,
            views: vec![
                view("view:orch", "Orchestrator", View::Session("orch".into())),
                view("view:tasks", "Issues", View::Issues),
                view("view:machines", "Machines", View::Machines),
            ],
            workspaces: vec![WorkspaceItem {
                name: "alpha".into(),
                subtitle: None,
                decoration: None,
            }],
            reviews: vec![ReviewItem {
                task_id: "T-1".into(),
                title: "Fix the thing".into(),
                subtitle: None,
                decoration: None,
            }],
            other_projects: vec![ProjectItem {
                slug: "api".into(),
                label: "API".into(),
            }],
            edit_targets: vec![EditItem {
                target: EditTarget::Project,
                title: "Edit Project Settings".into(),
            }],
            other_clients_attached: true,
            multi_window: true,
            // The desktop has the launch screen and the Connect dialog.
            launch_screen: true,
            remote_connect: true,
            remote_host: None,
            remote_agreement: None,
            // Another tab is open: File ▸ Close All Other Projects… is live.
            open_others: vec![ProjectItem {
                slug: "api".into(),
                label: "API".into(),
            }],
            // The desktop draws shell tabs (the palette's Open shell).
            shell_tabs: true,
            shell_host: None,
            shell_workspace: Some("alpha".into()),
            // Workspace alpha's Developer shows: View ▸ Switch Provider… is its.
            switch_session: Some(SessionSwitchItem {
                workspace: "alpha".into(),
                agent: "developer".into(),
            }),
            panes: None,
            // A remote is held: the machine switcher shows.
            switch_machine: true,
        }
    }

    fn find<'a>(tree: &'a MenuTree, title: &str) -> &'a MenuItemSpec {
        tree.items()
            .into_iter()
            .find(|i| i.title == title)
            .unwrap_or_else(|| panic!("no item {title:?}"))
    }

    fn titles(entries: &[MenuEntry]) -> Vec<String> {
        entries
            .iter()
            .map(|e| match e {
                MenuEntry::Item(i) => i.title.clone(),
                MenuEntry::Submenu { title, .. } => format!("{title} ▸"),
                MenuEntry::Separator => "-".into(),
                MenuEntry::Services => "Services ▸".into(),
            })
            .collect()
    }

    #[test]
    fn the_bar_has_the_mac_menus_in_order() {
        let tree = build(&fixture(), &defaults(), WindowFacts::default());
        let names: Vec<&str> = tree.menus.iter().map(|m| m.title.as_str()).collect();
        assert_eq!(names, ["Shelbi", "File", "Edit", "View", "Go", "Window", "Help"]);
    }

    #[test]
    fn every_available_command_is_in_a_menu_and_enabled() {
        let model = fixture();
        let tree = build(&model, &defaults(), WindowFacts::default());
        let in_menus: HashSet<String> = tree
            .items()
            .into_iter()
            .filter(|i| i.enabled)
            .filter_map(|i| match &i.action {
                MenuAction::Command(id) => Some(id.clone()),
                MenuAction::App(_) => None,
            })
            .collect();
        for c in CommandRegistry::new().commands(&model) {
            assert!(in_menus.contains(c.id()), "{} ({}) has no menu item", c.id(), c.title());
        }
        // And every command item names a command the registry can run.
        for item in tree.items() {
            if let MenuAction::Command(id) = &item.action {
                assert!(CommandKind::from_id(id).is_some(), "{id}");
            }
        }
    }

    #[test]
    fn unavailable_fixed_commands_are_disabled_not_dropped() {
        // No project open, no other client: quit-project and detach-others
        // leave the registry, so their items go gray.
        let model = CommandModel {
            project: None,
            other_clients_attached: false,
            ..fixture()
        };
        let tree = build(&model, &defaults(), WindowFacts::default());
        assert!(!find(&tree, "Quit Project…").enabled);
        assert!(!find(&tree, "Detach Other Clients").enabled);
        assert!(find(&tree, "Quit Shelbi and Stop All Agents…").enabled);
        assert!(find(&tree, "Detach").enabled);
    }

    // The macOS spellings; Linux's are `linux_*` below.
    #[cfg(target_os = "macos")]
    #[test]
    fn the_app_menu_keeps_agents_safe_from_a_stray_chord() {
        let tree = build(&fixture(), &defaults(), WindowFacts::default());
        let shelbi = tree.menu("Shelbi").unwrap();
        assert_eq!(
            titles(&shelbi.items),
            [
                "About Shelbi",
                "-",
                "Settings…",
                "Connect to Remote Session…",
                "-",
                "Services ▸",
                "-",
                "Detach",
                "Detach Other Clients",
                "-",
                "Quit Project…",
                "Quit Shelbi and Stop All Agents…",
                "-",
                "Hide Shelbi",
                "Hide Others",
                "Show All",
                "-",
                "Quit Shelbi",
            ]
        );
        // ⌘Q closes the client; the commands that stop agents carry no key.
        assert_eq!(
            find(&tree, "Quit Shelbi").action,
            MenuAction::App(AppCommand::QuitClient)
        );
        assert_eq!(find(&tree, "Quit Shelbi").shortcut.as_ref().unwrap().display, "⌘Q");
        assert_eq!(find(&tree, "Quit Project…").shortcut, None);
        assert_eq!(find(&tree, "Quit Shelbi and Stop All Agents…").shortcut, None);
        assert_eq!(find(&tree, "Settings…").shortcut.as_ref().unwrap().keystroke, "cmd-,");
    }

    #[test]
    fn go_lists_views_workspaces_and_reviews() {
        let tree = build(&fixture(), &defaults(), WindowFacts::default());
        let go = tree.menu("Go").unwrap();
        assert_eq!(
            titles(&go.items),
            ["Orchestrator", "Issues", "Machines", "-", "Workspaces ▸", "Reviews ▸"]
        );
        let MenuEntry::Submenu { items: reviews, .. } = &go.items[5] else {
            panic!("reviews submenu");
        };
        let MenuEntry::Submenu { title, items: task } = &reviews[0] else {
            panic!("task submenu");
        };
        assert_eq!(title, "Fix the thing");
        assert_eq!(titles(task), ["Open Review", "Approve", "Reject…"]);
        let ids: Vec<&MenuAction> = items(task).iter().map(|i| &i.action).collect();
        assert_eq!(
            ids,
            [
                &MenuAction::Command("review:T-1".into()),
                &MenuAction::Command("action:approve-review:T-1".into()),
                &MenuAction::Command("action:reject-review:T-1".into()),
            ]
        );
    }

    #[test]
    fn a_remote_windows_unavailable_commands_are_disabled() {
        let mut model = fixture();
        model.remote_host = Some("devbox".into());
        let tree = build(&model, &Keymaps::default(), WindowFacts::default());
        for title in ["Add Project\u{2026}", "Quit Shelbi and Stop All Agents\u{2026}"] {
            assert!(!find(&tree, title).enabled, "{title} is disabled in a remote window");
        }
        // New Window and New Tab open New tabs: nothing of the far project's.
        assert!(find(&tree, "New Window").enabled);
        assert!(find(&tree, "New Tab").enabled);
        assert!(find(&tree, "Quit Project\u{2026}").enabled, "the far project quits over the link");
        // View ▸ Open in Terminal View keeps the far TUI reachable.
        assert!(find(&tree, "Open in Terminal View").enabled);
        let local = build(&fixture(), &Keymaps::default(), WindowFacts::default());
        assert!(!find(&local, "Open in Terminal View").enabled, "gray in a window on this machine");
    }

    #[test]
    fn view_switch_provider_follows_the_shown_session() {
        let item = |model: &CommandModel, facts: WindowFacts| -> (String, bool) {
            let tree = build(model, &defaults(), facts);
            let i = find(&tree, "Switch Provider…");
            match &i.action {
                MenuAction::Command(id) => (id.clone(), i.enabled),
                MenuAction::App(_) => panic!("a registry command"),
            }
        };
        // A worker session shown: its own switch.
        assert_eq!(item(&fixture(), WindowFacts::default()), ("action:switch-session:alpha".into(), true));
        // The Orchestrator view: the orchestrator's.
        let mut orch = fixture();
        orch.switch_session = None;
        let shown = WindowFacts { orchestrator_shown: true, ..Default::default() };
        assert_eq!(item(&orch, shown), ("action:switch-orchestrator".into(), true));
        // No session shows (the board): gray.
        assert!(!item(&orch, WindowFacts::default()).1);
        // Switch Orchestrator Provider… stays live beside it either way.
        let tree = build(&fixture(), &defaults(), WindowFacts::default());
        assert!(find(&tree, "Switch Orchestrator Provider…").enabled);
    }

    #[test]
    fn view_switch_machine_is_there_only_while_the_switcher_shows() {
        // A remote held: View ▸ Switch Machine…, live, with ⇧⌘M, last in View,
        // and in a window on the remote too (the way home).
        let tree = build(&fixture(), &defaults(), WindowFacts::default());
        let item = find(&tree, "Switch Machine\u{2026}");
        assert!(item.enabled);
        assert_eq!(item.action, MenuAction::Command(SWITCH_MACHINE.into()));
        assert_eq!(item.shortcut, shortcut(&crate::keys::switch_machine_chord()));
        assert!(item.shortcut.is_some());
        let view = tree.menus.iter().find(|m| m.title == "View").unwrap();
        assert!(matches!(view.items.last(), Some(MenuEntry::Item(i)) if i.title == "Switch Machine\u{2026}"));
        let mut remote = fixture();
        remote.remote_host = Some("devbox".into());
        let tree = build(&remote, &defaults(), WindowFacts::default());
        assert!(find(&tree, "Switch Machine\u{2026}").enabled);
        // No remote: not in the menu at all, so the bar is as it was.
        let mut local = fixture();
        local.switch_machine = false;
        let tree = build(&local, &defaults(), WindowFacts::default());
        assert!(tree.items().iter().all(|i| i.title != "Switch Machine\u{2026}"));
        assert_eq!(place(&CommandKind::SwitchMachine), Placement::View);
    }

    #[test]
    fn file_lists_the_shells_whose_folders_are_here() {
        let shells = |model: &CommandModel| -> Vec<(String, String)> {
            let tree = build(model, &defaults(), WindowFacts::default());
            tree.menu("File")
                .unwrap()
                .items
                .iter()
                .filter_map(|e| match e {
                    MenuEntry::Item(i) if i.title.starts_with("Open Shell") => match &i.action {
                        MenuAction::Command(id) => Some((i.title.clone(), id.clone())),
                        MenuAction::App(_) => None,
                    },
                    _ => None,
                })
                .collect()
        };
        let pair = |t: &str, id: &str| (t.to_string(), id.to_string());
        assert_eq!(
            shells(&fixture()),
            [
                pair("Open Shell", "action:open-shell"),
                pair("Open Shell in Current Project", "action:open-shell-project"),
                pair("Open Shell in Current Workspace", "action:open-shell-workspace:alpha"),
            ]
        );
        // No workspace selected here, then no project: they go.
        let model = CommandModel {
            shell_workspace: None,
            switch_session: None,
            ..fixture()
        };
        assert_eq!(shells(&model).len(), 2);
        let model = CommandModel {
            project: None,
            ..fixture()
        };
        assert_eq!(shells(&model), [pair("Open Shell", "action:open-shell")]);
    }

    #[test]
    fn empty_families_show_a_disabled_placeholder() {
        let model = CommandModel {
            workspaces: vec![],
            reviews: vec![],
            other_projects: vec![],
            edit_targets: vec![],
            ..fixture()
        };
        let tree = build(&model, &defaults(), WindowFacts::default());
        for placeholder in ["No Workspaces", "No Reviews", "No Other Projects", "Nothing to Edit"] {
            assert!(!find(&tree, placeholder).enabled, "{placeholder}");
        }
    }

    // The macOS spellings; Linux's are `linux_*` below.
    #[cfg(target_os = "macos")]
    #[test]
    fn file_opens_a_new_tab_on_cmd_t_and_a_new_window_on_cmd_n() {
        let tree = build(&fixture(), &defaults(), WindowFacts::default());
        let file = tree.menu("File").unwrap();
        assert_eq!(
            titles(&file.items)[..11],
            [
                "New Tab",
                "New Window",
                "Show Launch Screen",
                "-",
                "Open Shell",
                "Open Shell in Current Project",
                "Open Shell in Current Workspace",
                "-",
                "Add Project…",
                "Switch Project…",
                "Open Project ▸",
            ]
        );
        let item = find(&tree, "New Tab");
        assert!(item.enabled);
        assert_eq!(item.action, MenuAction::App(AppCommand::NewTab));
        let shortcut = item.shortcut.as_ref().unwrap();
        assert_eq!((shortcut.keystroke.as_str(), shortcut.display.as_str()), ("cmd-t", "⌘T"));
        let item = find(&tree, "New Window");
        assert!(item.enabled);
        assert_eq!(item.action, MenuAction::Command("action:new-window".into()));
        let shortcut = item.shortcut.as_ref().unwrap();
        assert_eq!((shortcut.keystroke.as_str(), shortcut.display.as_str()), ("cmd-n", "⌘N"));
    }

    #[test]
    fn file_names_projects_by_label() {
        let tree = build(&fixture(), &defaults(), WindowFacts::default());
        let item = find(&tree, "API");
        assert_eq!(item.action, MenuAction::Command("action:switch-project:api".into()));
        assert!(find(&tree, "Edit Project Settings").enabled);
    }

    // The macOS spellings; Linux's are `linux_*` below.
    #[cfg(target_os = "macos")]
    #[test]
    fn keys_yaml_chords_become_key_equivalents() {
        let tree = build(&fixture(), &defaults(), WindowFacts::default());
        let shortcut = |title: &str| find(&tree, title).shortcut.clone().map(|s| s.display);
        assert_eq!(shortcut("Command Palette").as_deref(), Some("⌃P"));
        assert_eq!(shortcut("Focus Sidebar").as_deref(), Some("⌃H"));
        assert_eq!(shortcut("Focus Main Area").as_deref(), Some("⌃L"));
        assert_eq!(shortcut("Turn Zen Mode On").as_deref(), Some("⌥Z"));
        assert_eq!(find(&tree, "Turn Zen Mode On").shortcut.as_ref().unwrap().keystroke, "alt-z");

        // A rebinding in keys.yaml moves the key equivalent with it.
        let custom = keymaps("defaults:\n  global:\n    zen_toggle: ctrl-alt-shift-z\n    open_palette: super-shift-p\n");
        let tree = build(&fixture(), &custom, WindowFacts::default());
        let item = find(&tree, "Turn Zen Mode On");
        assert_eq!(item.shortcut.as_ref().unwrap().display, "⌃⌥⇧Z");
        assert_eq!(item.shortcut.as_ref().unwrap().keystroke, "ctrl-alt-shift-z");
        let palette = find(&tree, "Command Palette").shortcut.clone().unwrap();
        assert_eq!((palette.keystroke.as_str(), palette.display.as_str()), ("shift-cmd-p", "⇧⌘P"));
    }

    // The macOS spellings; Linux's are `linux_*` below.
    #[cfg(target_os = "macos")]
    #[test]
    fn view_has_the_terminal_font_zoom_beside_the_window_zoom() {
        let tree = build(&fixture(), &defaults(), WindowFacts::default());
        let view = tree.menu("View").unwrap();
        assert_eq!(
            titles(&view.items),
            [
                "Command Palette",
                "Hide Sidebar",
                "-",
                "Focus Sidebar",
                "Focus Main Area",
                "-",
                "Change Theme…",
                "-",
                "Bigger",
                "Smaller",
                "Actual Size",
                "-",
                "Turn Zen Mode On",
                "Error Log",
                "Switch Provider…",
                "Switch Orchestrator Provider…",
                "-",
                "Open in Terminal View",
                "Simulators…",
                // A remote is held in the fixture: the switcher shows.
                "Switch Machine…",
            ]
        );
        assert_eq!(
            find(&tree, "Switch Machine…").shortcut.as_ref().map(|s| (s.keystroke.as_str(), s.display.as_str())),
            Some(("shift-cmd-m", "⇧⌘M"))
        );
        for (title, command, keystroke, display) in [
            ("Bigger", AppCommand::FontBigger, "cmd-+", "⌘+"),
            ("Smaller", AppCommand::FontSmaller, "cmd--", "⌘-"),
            ("Actual Size", AppCommand::FontActualSize, "cmd-0", "⌘0"),
        ] {
            let item = find(&tree, title);
            assert!(item.enabled, "{title}");
            assert_eq!(item.action, MenuAction::App(command));
            let shortcut = item.shortcut.as_ref().unwrap();
            assert_eq!(
                (shortcut.keystroke.as_str(), shortcut.display.as_str()),
                (keystroke, display)
            );
        }
        // Window ▸ Zoom stays the window zoom.
        assert_eq!(find(&tree, "Zoom").action, MenuAction::App(AppCommand::Zoom));
        assert_eq!(titles(&tree.menu("Window").unwrap().items)[..2], ["Minimize", "Zoom"]);
    }

    #[test]
    fn window_menu_holds_previous_and_next_place_over_the_window_list() {
        let tree = build(&fixture(), &defaults(), WindowFacts::default());
        let window = titles(&tree.menu("Window").unwrap().items);
        let previous = window.iter().position(|t| t == "Previous Place").expect("Window ▸ Previous Place");
        assert_eq!(window[previous + 1], "Next Place");
        assert_eq!(window.last().map(String::as_str), Some("-"), "AppKit's window list follows");
        for (title, command, chord) in [
            ("Previous Place", AppCommand::PreviousPlace, crate::keys::previous_place_chord()),
            ("Next Place", AppCommand::NextPlace, crate::keys::next_place_chord()),
        ] {
            let item = find(&tree, title);
            assert_eq!(item.action, MenuAction::App(command));
            assert!(item.enabled);
            assert_eq!(item.shortcut, shortcut(&chord), "{title}");
            assert_eq!(AppCommand::from_id(command.id()), Some(command));
        }
        #[cfg(target_os = "macos")]
        {
            let previous = find(&tree, "Previous Place").shortcut.clone().unwrap();
            assert_eq!((previous.keystroke.as_str(), previous.display.as_str()), ("cmd-`", "⌘`"));
            let next = find(&tree, "Next Place").shortcut.clone().unwrap();
            assert_eq!(next.display, "⇧⌘`");
        }
    }

    #[test]
    fn window_panes_holds_every_pane_command_with_its_chord() {
        use shelbi_app::panes::{PaneCommand, PaneModel};
        let panes_of = |tree: &MenuTree| -> Vec<MenuEntry> {
            let window = tree.menu("Window").unwrap();
            window
                .items
                .iter()
                .find_map(|e| match e {
                    MenuEntry::Submenu { title, items } if title == "Panes" => Some(items.clone()),
                    _ => None,
                })
                .expect("Window ▸ Panes")
        };
        // A split tab, a session pane focused: every item live, grouped.
        let mut model = fixture();
        model.panes = Some(PaneModel { can_split: true, count: 2, focused_is_session: true, zoomed: false });
        let tree = build(&model, &defaults(), WindowFacts::default());
        let panes = panes_of(&tree);
        assert_eq!(
            titles(&panes),
            [
                "Split Right", "Split Down", "Close Pane", "Zoom Pane", "Equalize Panes", "-",
                "Focus Pane Left", "Focus Pane Right", "Focus Pane Up", "Focus Pane Down",
                "Focus Next Pane", "Focus Previous Pane", "-",
                "Resize Pane Left", "Resize Pane Right", "Resize Pane Up", "Resize Pane Down", "-",
                "Swap Pane Left", "Swap Pane Right", "Swap Pane Up", "Swap Pane Down",
            ]
        );
        // After Minimize (macOS only: Hyprland owns it on Linux) and Zoom.
        let window = titles(&tree.menu("Window").unwrap().items);
        let zoom = window.iter().position(|t| t == "Zoom").expect("Window ▸ Zoom");
        assert_eq!(window[zoom + 2], "Panes ▸", "{window:?}");
        for command in PaneCommand::all() {
            let item = items(&panes).into_iter().find(|i| i.action == MenuAction::Command(command.id())).unwrap();
            assert!(item.enabled, "{}", item.title);
            assert_eq!(item.shortcut, shortcut(&crate::keys::pane_chord_for(command)), "{}", item.title);
            assert!(item.shortcut.is_some(), "{}", item.title);
            assert_eq!(place(&CommandKind::Pane(command)), Placement::Window);
        }
        #[cfg(target_os = "macos")]
        {
            let split = find(&tree, "Split Right").shortcut.clone().unwrap();
            assert_eq!((split.keystroke.as_str(), split.display.as_str()), ("cmd-\\", "⌘\\"));
            assert_eq!(find(&tree, "Close Pane").shortcut.as_ref().map(|s| s.display.as_str()), Some("⌘W"));
        }
        // Zoomed: the toggle says what it does now.
        model.panes = Some(PaneModel { zoomed: true, ..model.panes.unwrap() });
        let tree = build(&model, &defaults(), WindowFacts::default());
        assert!(find(&tree, "Unzoom Pane").enabled);
        // A tab of one pane: only the splits; the main pane focused: no Close
        // Pane. Nothing to split (the New tab): every item gray, no chord.
        model.panes = Some(PaneModel { can_split: true, count: 1, focused_is_session: false, zoomed: false });
        let tree = build(&model, &defaults(), WindowFacts::default());
        let live: Vec<String> = items(&panes_of(&tree)).into_iter().filter(|i| i.enabled).map(|i| i.title.clone()).collect();
        assert_eq!(live, ["Split Right", "Split Down"]);
        model.panes = None;
        let tree = build(&model, &defaults(), WindowFacts::default());
        assert!(items(&panes_of(&tree)).iter().all(|i| !i.enabled && i.shortcut.is_none()));
    }

    #[test]
    fn zen_and_sidebar_titles_follow_state() {
        let on = CommandModel {
            zen_on: true,
            ..fixture()
        };
        let tree = build(&on, &defaults(), WindowFacts { sidebar_collapsed: true, ..Default::default() });
        assert!(find(&tree, "Turn Zen Mode Off").enabled);
        assert!(find(&tree, "Show Sidebar").enabled);
    }

    // The macOS spellings; Linux's are `linux_*` below.
    #[cfg(target_os = "macos")]
    #[test]
    fn menu_shortcuts_need_a_modifier_and_a_free_chord() {
        let chord = |s: &str| KeyChord::parse(s).unwrap();
        // Bare keys would steal typing.
        assert_eq!(menu_shortcut(&chord("q")), None);
        assert_eq!(menu_shortcut(&chord("shift-j")), None);
        assert_eq!(menu_shortcut(&chord("enter")), None);
        // Function keys stand alone.
        assert_eq!(menu_shortcut(&chord("f6")).unwrap().keystroke, "f6");
        // macOS's own.
        assert_eq!(menu_shortcut(&chord("super-w")), None);
        assert_eq!(menu_shortcut(&chord("ctrl-space")), None);

        let rendered = |s: &str| {
            let sc = menu_shortcut(&chord(s)).unwrap();
            (sc.keystroke, sc.display)
        };
        assert_eq!(rendered("ctrl-p"), ("ctrl-p".into(), "⌃P".into()));
        assert_eq!(rendered("alt-z"), ("alt-z".into(), "⌥Z".into()));
        assert_eq!(rendered("super-k"), ("cmd-k".into(), "⌘K".into()));
        assert_eq!(rendered("ctrl-alt-shift-super-x"), ("ctrl-alt-shift-cmd-x".into(), "⌃⌥⇧⌘X".into()));
        assert_eq!(rendered("ctrl-shift-up"), ("ctrl-shift-up".into(), "⌃⇧↑".into()));
        assert_eq!(rendered("alt-page-down"), ("alt-pagedown".into(), "⌥⇟".into()));
        assert_eq!(rendered("ctrl-esc"), ("ctrl-escape".into(), "⌃Esc".into()));
    }

    #[test]
    fn go_documentation_carries_its_chord() {
        let mut model = fixture();
        model.views.push(ViewItem {
            id: "view:docs".into(),
            title: "Documentation".into(),
            view: View::Docs,
            decoration: None,
            in_nav: true,
        });
        let tree = build(&model, &defaults(), WindowFacts::default());
        let shortcut = find(&tree, "Documentation").shortcut.clone().unwrap();
        let want = if MAC { ("cmd-d", "⌘D") } else { ("ctrl-shift-d", "⌃⇧D") };
        assert_eq!(shortcut.keystroke, want.0);
        if MAC {
            assert_eq!(shortcut.display, want.1);
        }
    }

    /// A view Settings ▸ Navigation hides stays in the Go menu, without the
    /// chord its nav row would carry.
    #[test]
    fn a_view_off_the_nav_keeps_no_chord() {
        let mut model = fixture();
        model.views.push(ViewItem {
            id: "view:docs".into(),
            title: "Documentation".into(),
            view: View::Docs,
            decoration: None,
            in_nav: false,
        });
        let tree = build(&model, &defaults(), WindowFacts::default());
        assert_eq!(find(&tree, "Documentation").shortcut, None);
    }

    // The macOS spellings; Linux's are `linux_*` below.
    #[cfg(target_os = "macos")]
    #[test]
    fn fixed_shortcuts_render_as_the_mac_standards() {
        let display = |c| fixed_shortcut(c).map(|s| s.display);
        assert_eq!(display(AppCommand::Settings).as_deref(), Some("⌘,"));
        assert_eq!(display(AppCommand::QuitClient).as_deref(), Some("⌘Q"));
        assert_eq!(display(AppCommand::HideOthers).as_deref(), Some("⌥⌘H"));
        assert_eq!(display(AppCommand::ToggleSidebar).as_deref(), Some("⌃⌘S"));
        assert_eq!(fixed_shortcut(AppCommand::ToggleSidebar).unwrap().keystroke, "ctrl-cmd-s");
        assert_eq!(display(AppCommand::Zoom), None);
    }

    #[test]
    fn the_default_keymap_has_no_reserved_conflicts() {
        assert_eq!(reserved_conflicts(&defaults()), []);
    }

    // The macOS spellings; Linux's are `linux_*` below.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_reserved_rebinding_is_reported_and_kept_off_the_menu() {
        let km = keymaps("defaults:\n  global:\n    open_palette: super-w\n  kanban:\n    refresh: [r, super-space]\n");
        let conflicts = reserved_conflicts(&km);
        assert_eq!(
            conflicts
                .iter()
                .map(|c| (c.mode, c.action, c.chord.as_str(), c.reserved_by))
                .collect::<Vec<_>>(),
            [
                ("global", "open_palette", "⌘W", "Close Window"),
                ("kanban", "refresh", "⌘Space", "Spotlight"),
            ]
        );
        assert_eq!(
            conflicts[0].message(),
            "⌘W won't reach Shelbi: macOS uses it for Close Window."
        );
        let tree = build(&fixture(), &km, WindowFacts::default());
        assert_eq!(find(&tree, "Command Palette").shortcut, None);
    }

    #[test]
    fn placement_is_by_command_family() {
        let s = String::new;
        assert_eq!(place(&CommandKind::ShowView(View::Activity)), Placement::GoView);
        assert_eq!(place(&CommandKind::ToggleZen), Placement::View);
        assert_eq!(place(&CommandKind::QuitShelbi), Placement::App);
        assert_eq!(place(&CommandKind::AddProject), Placement::File);
        assert_eq!(place(&CommandKind::NewWindow), Placement::File);
        assert_eq!(place(&CommandKind::ApproveReview { id: s() }), Placement::GoReview);
        assert_eq!(place(&CommandKind::StartIssue { id: s() }), Placement::Board);
        assert_eq!(place(&CommandKind::OpenIssue { id: s() }), Placement::Search);
    }

    #[test]
    fn the_palette_lists_every_client_action_the_platform_offers() {
        let tree = build(&fixture(), &defaults(), WindowFacts::default());
        let entries = client_entries(&tree);
        let commands: Vec<AppCommand> = entries.iter().map(|e| e.command).collect();
        for want in [
            AppCommand::QuitClient,
            AppCommand::NewTab,
            AppCommand::CloseWindow,
            AppCommand::Zoom,
            AppCommand::ToggleSidebar,
            AppCommand::FocusSidebar,
            AppCommand::FocusMain,
            AppCommand::Cut,
            AppCommand::Copy,
            AppCommand::Paste,
            AppCommand::SelectAll,
            AppCommand::FontBigger,
            AppCommand::FontSmaller,
            AppCommand::FontActualSize,
            AppCommand::Documentation,
            AppCommand::ReportIssue,
        ] {
            assert!(commands.contains(&want), "{want:?}");
        }
        // The palette is open already; Settings is the registry's.
        assert!(!commands.contains(&AppCommand::CommandPalette));
        assert!(!commands.contains(&AppCommand::Settings));
        // Every client item in the tree is listed, once, and runs by its id.
        for item in tree.items() {
            if let MenuAction::App(command) = item.action {
                if command != AppCommand::CommandPalette {
                    assert!(commands.contains(&command), "{command:?}");
                }
            }
        }
        for e in &entries {
            assert_eq!(AppCommand::from_id(e.command.id()), Some(e.command));
            assert!(e.command.offered());
        }
        assert_eq!(commands.len(), entries.iter().map(|e| e.command).collect::<HashSet<_>>().len());
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn linux_menus_leave_the_window_manager_to_hyprland() {
        let tree = build(&fixture(), &defaults(), WindowFacts::default());
        let all: Vec<String> = tree.menus.iter().flat_map(|m| titles(&m.items)).collect();
        for gone in ["Services ▸", "Hide Shelbi", "Hide Others", "Show All", "Minimize"] {
            assert!(!all.iter().any(|t| t == gone), "{gone}");
        }
        assert_eq!(find(&tree, "Quit Shelbi").shortcut.as_ref().unwrap().display, "Ctrl+Shift+Q");
        let settings = find(&tree, "Settings…").shortcut.clone().unwrap();
        // Ctrl+Shift+, as gpui's Linux keyboard reports it.
        assert_eq!((settings.keystroke.as_str(), settings.display.as_str()), ("ctrl-<", "Ctrl+Shift+,"));
        let new_window = find(&tree, "New Window").shortcut.clone().unwrap();
        assert_eq!((new_window.keystroke.as_str(), new_window.display.as_str()), ("ctrl-shift-n", "Ctrl+Shift+N"));
        let new_tab = find(&tree, "New Tab").shortcut.clone().unwrap();
        assert_eq!((new_tab.keystroke.as_str(), new_tab.display.as_str()), ("ctrl-shift-t", "Ctrl+Shift+T"));
        let focus = find(&tree, "Focus Sidebar").shortcut.clone().unwrap();
        assert_eq!(focus.display, "Ctrl+Shift+H");
        for (title, keystroke, display) in [
            ("Bigger", "ctrl-+", "Ctrl+Shift+="),
            ("Smaller", "ctrl-_", "Ctrl+Shift+-"),
            ("Actual Size", "ctrl-)", "Ctrl+Shift+0"),
        ] {
            let s = find(&tree, title).shortcut.clone().unwrap();
            assert_eq!((s.keystroke.as_str(), s.display.as_str()), (keystroke, display), "{title}");
        }
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn linux_fixed_shortcuts_are_ctrl_shift() {
        let display = |c| fixed_shortcut(c).map(|s| (s.keystroke, s.display));
        let pair = |k: &str, d: &str| Some((k.to_string(), d.to_string()));
        assert_eq!(display(AppCommand::CloseWindow), pair("ctrl-shift-w", "Ctrl+Shift+W"));
        assert_eq!(display(AppCommand::QuitClient), pair("ctrl-shift-q", "Ctrl+Shift+Q"));
        assert_eq!(display(AppCommand::ToggleSidebar), pair("ctrl-shift-s", "Ctrl+Shift+S"));
        assert_eq!(display(AppCommand::Copy), pair("ctrl-shift-c", "Ctrl+Shift+C"));
        assert_eq!(display(AppCommand::Paste), pair("ctrl-shift-v", "Ctrl+Shift+V"));
        assert_eq!(display(AppCommand::Hide), None);
        assert_eq!(display(AppCommand::HideOthers), None);
        assert_eq!(display(AppCommand::Minimize), None);
        // None holds Super or is a plain Ctrl chord.
        for (command, _) in FIXED_SHORTCUTS {
            if let Some(chord) = fixed_chord(*command) {
                assert!(!chord.mods.contains(Mods::SUPER), "{command:?}");
                assert_ne!(chord.mods, Mods::CONTROL, "{command:?}");
            }
        }
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn linux_reserves_the_apps_chords_and_the_compositors() {
        let chord = |s: &str| KeyChord::parse(s).unwrap();
        assert_eq!(reserved_by(&chord("ctrl-shift-w")), Some("Close Window"));
        assert_eq!(reserved_by(&chord("ctrl-shift-c")), Some("Copy"));
        assert_eq!(reserved_by(&chord("super-w")), Some("Hyprland's Super shortcuts"));
        assert_eq!(reserved_by(&chord("super-shift-p")), Some("Hyprland's Super shortcuts"));
        assert_eq!(reserved_by(&chord("alt-tab")), Some("switching windows"));
        // A terminal's keys and keys.yaml's defaults are free.
        assert_eq!(reserved_by(&chord("ctrl-w")), None);
        assert_eq!(reserved_by(&chord("ctrl-p")), None);
        assert_eq!(reserved_conflicts(&defaults()), []);
        let km = keymaps("defaults:\n  global:\n    open_palette: ctrl-shift-w\n");
        let conflicts = reserved_conflicts(&km);
        assert_eq!(conflicts.len(), 1);
        assert_eq!(
            conflicts[0].message(),
            "Ctrl+Shift+W won't reach Shelbi: the desktop uses it for Close Window."
        );
        // And a reserved chord never labels a menu item.
        assert_eq!(menu_shortcut(&chord("ctrl-shift-w")), None);
        assert_eq!(menu_shortcut(&chord("super-k")), None);
    }
}
