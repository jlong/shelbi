//! The sidebar: Figma's Navigation component (State=Default, node 2164:4),
//! rendered from `shelbi_app::view::SidebarModel` only.
//!
//! The items come from the shared [`SidebarModel::rows`] layout (the TUI's
//! rows, labels and state badges), arranged the way the component draws
//! them by [`layout`]: the review sections first (Ready for review, then
//! Queued for review), then Workspaces, each section collapsible, and every
//! review and working workspace numbered for its ⌃1 to ⌃9 chord. It starts
//! under the window's tab bar (`crate::views::tab_bar`, which holds the
//! traffic lights and the projects). Top to bottom: the
//! header row ([`header_row`]: the project's name, then Search and Toggle
//! sidebar),
//! a remote window's host, then
//! the nav (Orchestrator ⌘O, Issues ⌘I, Changelog ⌘L, Documentation ⌘D), the sections, then
//! the footer: any status (the orchestrator's failure, the polling
//! indicator, a version mismatch or a stale board), the unread-errors and
//! Settings buttons, and the Zen pill.
//!
//! Where the desktop departs from the TUI (each a Figma decision): the
//! section order; Heroicons and the component's glyphs instead
//! of the TUI's emoji; a numbered chord per row; the issue number on a
//! review's second line; a review's serving location left to the Review
//! view.
//!
//! The width is the shared nav model's, in columns ([`COLUMN_PX`] each),
//! clamped by `shelbi_app::nav::clamp_sidebar_width`.

use std::collections::{BTreeSet, HashMap};
use std::time::Instant;

use gpui::{
    div, prelude::*, px, AnyElement, Bounds, ClickEvent, Context, Div, Entity, Hsla, MouseButton,
    MouseDownEvent, Pixels, ScrollHandle, SharedString, Svg, Window,
};
use gpui_kit::component::input::InputState;
use shelbi_app::nav::{clamp_sidebar_width, View};
use shelbi_app::settings::navigation::view_label;
use shelbi_core::NavView;
use shelbi_app::review::{Decision, ReviewDecisions};
use shelbi_app::view::{ReviewBumpNote, ReviewState, SidebarModel, SidebarRow, WorkspaceBadge};
use shelbi_state::ZenModeState;

use super::name_field::{self, NamePlace};
use super::settings_nav::SettingsPage;
use crate::assets::{glyph, glyphs, heroicon, icons, Icon};
use crate::elements::fitted_label::fitted_label;
use crate::keys::{nav_view_hotkey, row_hotkey};
use crate::refresh::DaemonLink;
use crate::theme::card::{EDGE, GAP};
use crate::theme::fold::{self, Folds};
use crate::theme::motion::{self, fill_layer, SharedTrack};
use crate::theme::style::{self, Anchor, Type, Typography, LIST_ROW_H, ROW_RADIUS, TALL_ROW_RADIUS};
use crate::theme::Theme;

/// Width of one sidebar column in the window, so the shared nav model's
/// widths (default 28, minimum 24) and its clamp apply unchanged: the default
/// 28 columns is the component's 280pt.
pub const COLUMN_PX: f32 = 10.0;

/// The window's top row, in every window that has one: the tab bar
/// (`crate::views::tab_bar`), or a full-window editor's titlebar. It has no
/// fill and no rule of its own, and its content centers on
/// [`TITLEBAR_CENTER_Y`].
pub const TITLEBAR_H: f32 = 52.0;
/// The empty room at its top: what it holds sits in the [`TITLEBAR_ROW_H`]
/// under it.
pub const TITLEBAR_TOP: f32 = 4.0;
pub const TITLEBAR_ROW_H: f32 = TITLEBAR_H - TITLEBAR_TOP;
/// Where the row's content, and the traffic lights beside it, center.
pub const TITLEBAR_CENTER_Y: f32 = TITLEBAR_TOP + TITLEBAR_ROW_H / 2.0;

/// The macOS standard window buttons' frames (14pt squares, measured on
/// macOS 26), so their circles center where Figma draws them.
const TRAFFIC_LIGHT_BUTTON: f32 = 14.0;
/// Where the close button centers from the window's left edge: as far as from
/// its top, where it is on the row's content.
const TRAFFIC_LIGHT_CENTER: f32 = TITLEBAR_CENTER_Y;
/// The traffic lights' right edge (three buttons, 9pt apart), for the
/// collapsed sidebar's toggle beside them. Linux draws no window buttons
/// (Hyprland has none) and Windows' are on the right, so there the room is nothing and the tabs and the
/// toggle start at the window's edge plus their own gap.
pub const TRAFFIC_LIGHTS_RIGHT: f32 = if crate::keys::MAC {
    TRAFFIC_LIGHT_CENTER - TRAFFIC_LIGHT_BUTTON / 2.0 + 3.0 * TRAFFIC_LIGHT_BUTTON + 2.0 * 9.0
} else {
    0.0
};
/// The room the window's own buttons take at the right end of its top row
/// (`elements::window_controls`): minimize, maximize and close on Windows,
/// which every titlebar row keeps clear. Nothing elsewhere: macOS has the
/// traffic lights on the left, Linux has no buttons.
pub const WINDOW_CONTROLS_W: f32 = if cfg!(windows) {
    3.0 * crate::elements::window_controls::BUTTON_W
} else {
    0.0
};
/// The gap from the traffic lights' right edge to whatever sits beside them
/// when no sidebar is showing: Figma's Header puts the Back button's frame
/// 12pt past the zoom button.
const TRAFFIC_LIGHTS_GAP: f32 = 12.0;
/// Where a titlebar's content starts beside the traffic lights (the workflow
/// editor's Back, the collapsed sidebar's Show button):
/// every no-sidebar titlebar takes its left edge from here, through
/// [`beside_traffic_lights`].
pub const BESIDE_TRAFFIC_LIGHTS: f32 = TRAFFIC_LIGHTS_RIGHT + TRAFFIC_LIGHTS_GAP;

/// Whether `window` is in macOS full screen (the green button, ⌃⌘F), where it
/// has no traffic lights and its titlebar row keeps no room for them. The one
/// place that is decided. A zoomed window has its buttons; Linux and Windows
/// draw the same row in full screen.
pub fn full_screen(window: &Window) -> bool {
    crate::keys::MAC && window.is_fullscreen()
}

/// [`BESIDE_TRAFFIC_LIGHTS`] in `window`: in full screen only the gap, from
/// the window's edge, as where there are no traffic lights at all.
pub fn beside_traffic_lights(window: &Window) -> f32 {
    if full_screen(window) {
        TRAFFIC_LIGHTS_GAP
    } else {
        BESIDE_TRAFFIC_LIGHTS
    }
}

/// The close button's origin for gpui's `traffic_light_position` (the
/// button's frame, inside a titlebar as tall as the button plus twice the
/// origin's y), so the lights center on what the titlebar row holds.
pub fn traffic_light_position() -> gpui::Point<Pixels> {
    let at = |center: f32| px(center - TRAFFIC_LIGHT_BUTTON / 2.0);
    gpui::point(at(TRAFFIC_LIGHT_CENTER), at(TITLEBAR_CENTER_Y))
}

/// The main sidebar's blocks (State=Default, 2164:4): 8pt in from the sides,
/// 8pt above and below. The task panels' and Settings' frames keep 12pt.
const BLOCK_X: f32 = 8.0;
const BLOCK_Y: f32 = 8.0;
/// Where its rows (their highlights) start from the window's left edge.
pub const ROWS_X: f32 = EDGE + BLOCK_X;

/// A nav item's height (Orchestrator, Issues, Changelog).
const NAV_ITEM_H: f32 = 34.0;
/// What a nav item holds clears its round ends: the icon starts 8pt in, the
/// hotkey ends 12pt in.
pub const NAV_ITEM_PAD_LEFT: f32 = 8.0;
const NAV_ITEM_PAD_RIGHT: f32 = 12.0;
/// A workspace or review row's inset on each side, clear of its corners.
const ROW_PAD_X: f32 = 12.0;
/// A section's, a machine's and a message line's inset on each side, so their
/// text lines up with the nav icons and the project's name.
const HEAD_PAD_X: f32 = 8.0;

/// The toolbar buttons' square: the header row's, the footer's, the tab
/// bar's Toggle sidebar.
pub const TOOLBAR_BUTTON: f32 = 32.0;
/// Its corners.
pub const TOOLBAR_BUTTON_RADIUS: f32 = 8.0;

/// The column's header row (the Navigation component's Toolbar, 2196:6837,
/// in every state): 58pt, the buttons 8pt from the right edge, 4pt apart.
pub const HEADER_H: f32 = 58.0;
/// The header row's insets: Settings' and the Documentation's back buttons
/// start 12pt in, the task panels' 16pt; the main sidebar's project name is
/// in line with its blocks ([`BLOCK_X`]).
pub const HEADER_PAD_LEFT: f32 = 12.0;
pub const HEADER_PAD_RIGHT: f32 = 8.0;
const HEADER_GAP: f32 = 4.0;
/// The project name's inset in the header row, the nav icons' in their rows.
const HEADER_NAME_PAD: f32 = 8.0;
/// The Zen pill's height and corner radius, the same in State=Default,
/// State=Workspace and State=Review.
const ZEN_PILL_H: f32 = 24.0;
const ZEN_PILL_RADIUS: f32 = 8.0;

/// The sidebar's displayed width in pixels: the user's chosen `width_cols`,
/// clamped to the window (at least 24 columns, at most half the window).
pub fn width_px(width_cols: u16, window_px: f32) -> f32 {
    let window_cols = (window_px / COLUMN_PX).max(0.0) as u16;
    f32::from(clamp_sidebar_width(width_cols, window_cols)) * COLUMN_PX
}

/// The middle of the gap after a sidebar `width` points wide, in the window.
pub fn gap_middle(width: f32) -> f32 {
    EDGE + width + GAP / 2.0
}

/// The width, in columns, that puts the middle of the gap after the sidebar
/// at `x`, clamped to the window by the same rule.
pub fn drag_width_cols(x: f32, window_px: f32) -> u16 {
    let desired = ((x - gap_middle(0.0)) / COLUMN_PX).round().clamp(0.0, f32::from(u16::MAX)) as u16;
    clamp_sidebar_width(desired, (window_px / COLUMN_PX).max(0.0) as u16)
}

// ---------------------------------------------------------------------------
// Layout: the shared rows, as the Navigation component arranges them.
// ---------------------------------------------------------------------------

/// A collapsible section of the sidebar.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Section {
    Workspaces,
    Ready,
    Queued,
}

impl Section {
    /// Top to bottom, the shared model's (and the TUI's) order.
    pub const ORDER: [Section; 3] = [Section::Workspaces, Section::Ready, Section::Queued];

    /// The section a shared row label heads.
    fn of_label(label: &str) -> Option<Section> {
        match label {
            "Ready for Review" => Some(Section::Ready),
            "Queued for Review" => Some(Section::Queued),
            "Workspaces" => Some(Section::Workspaces),
            _ => None,
        }
    }

    /// The header as the component spells it (sentence case).
    pub fn label(self) -> &'static str {
        match self {
            Section::Ready => "Ready for review",
            Section::Queued => "Queued for review",
            Section::Workspaces => "Workspaces",
        }
    }

    /// How the collapsed state is saved (`ProjectViewState`).
    pub fn key(self) -> &'static str {
        match self {
            Section::Ready => "ready",
            Section::Queued => "queued",
            Section::Workspaces => "workspaces",
        }
    }

    pub fn from_key(key: &str) -> Option<Section> {
        Section::ORDER.into_iter().find(|s| s.key() == key)
    }
}

/// A body that folds open and closed in the sidebar: a section's rows, or
/// a machine group's workspaces.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Body {
    Section(Section),
    Machine(String),
}

/// The sections' and machine groups' folds, owned by the window.
pub type SidebarFolds = Folds<Body>;

/// A section header's decorations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SectionHead {
    pub section: Section,
    /// The count badge (the review sections; Workspaces draws none).
    pub count: Option<usize>,
    pub collapsed: bool,
}

/// One laid-out sidebar line: a shared row, with what the desktop adds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub row: SidebarRow,
    /// On a section header row.
    pub head: Option<SectionHead>,
    /// The row's ⌃1 to ⌃9 chord.
    pub shortcut: Option<u8>,
    /// The section whose body the row is in (not its header, nor the blank
    /// before it).
    pub section: Option<Section>,
    /// The machine group whose body the row is in (a grouped workspace).
    pub machine: Option<String>,
}

impl Entry {
    fn plain(row: SidebarRow) -> Entry {
        Entry {
            row,
            head: None,
            shortcut: None,
            section: None,
            machine: None,
        }
    }

    /// The row is in a body folding closed (`collapsed` sections, the
    /// model's collapsed machine groups): drawn while it closes, but no
    /// longer selectable or clickable.
    fn closing(&self, collapsed: &BTreeSet<Section>, model: &SidebarModel) -> bool {
        self.section.is_some_and(|s| collapsed.contains(&s))
            || self
                .machine
                .as_ref()
                .is_some_and(|m| model.collapsed_machines.contains(m))
    }
}

/// The sidebar as the Navigation component lays it out: the nav, then the
/// shared rows' Workspaces, Ready and Queued sections in the shared order,
/// each header carrying its count and collapse state, a collapsed section's
/// rows left out. Working workspaces and reviews are numbered 1 to 9 top to
/// bottom whether or not their section is collapsed, so a chord keeps its row.
///
/// The window selects and activates over this list's selectable rows, so
/// what the keyboard walks is what is drawn.
pub fn layout(model: &SidebarModel, collapsed: &BTreeSet<Section>) -> Vec<Entry> {
    let rows = model.rows();
    let nav_n = rows
        .iter()
        .take_while(|r| matches!(r, SidebarRow::Nav { .. }))
        .count();
    let mut out: Vec<Entry> = rows[..nav_n].iter().cloned().map(Entry::plain).collect();

    // The rest is groups, each opened by a blank: a section (its header and
    // rows) or the cold board's placeholder.
    let mut groups: Vec<Vec<SidebarRow>> = Vec::new();
    for row in &rows[nav_n..] {
        match (row, groups.last_mut()) {
            (SidebarRow::Blank, _) | (_, None) => groups.push(vec![row.clone()]),
            (_, Some(group)) => group.push(row.clone()),
        }
    }
    let section_of = |group: &[SidebarRow]| {
        group.iter().find_map(|r| match r {
            SidebarRow::Section(label) => Section::of_label(label),
            _ => None,
        })
    };

    let mut next = 1u8;
    let mut number = || {
        let n = next;
        next = next.saturating_add(1);
        (n <= 9).then_some(n)
    };
    for group in groups {
        let section = section_of(&group);
        let count = group.iter().filter(|r| matches!(r, SidebarRow::Review { .. })).count();
        let folded = section.is_some_and(|s| collapsed.contains(&s));
        let mut machine: Option<String> = None;
        for row in group {
            let shortcut = match &row {
                SidebarRow::Review { .. } => number(),
                SidebarRow::Workspace { name, .. } if workspace_busy(model, name) => number(),
                _ => None,
            };
            let head = match (&row, section) {
                (SidebarRow::Section(_), Some(section)) => Some(SectionHead {
                    section,
                    count: (section != Section::Workspaces).then_some(count),
                    collapsed: folded,
                }),
                _ => None,
            };
            let in_body = !matches!(row, SidebarRow::Blank | SidebarRow::Section(_));
            match &row {
                SidebarRow::MachineGroup { name, .. } => machine = Some(name.clone()),
                SidebarRow::Workspace { indent: true, .. } => {}
                _ => machine = None,
            }
            let in_machine = match &row {
                SidebarRow::Workspace { indent: true, .. } => machine.clone(),
                _ => None,
            };
            if !(folded && in_body) {
                out.push(Entry {
                    row,
                    head,
                    shortcut,
                    section: section.filter(|_| in_body),
                    machine: in_machine,
                });
            }
        }
    }
    out
}

/// The rows a frame draws at `now`: [`layout`]'s, plus the rows of each
/// section and machine group still folding closed, so they can close
/// rather than vanish. Chords are [`layout`]'s (a row folding away shows
/// none), and the headers say what is collapsed, not what is still drawn.
pub fn drawn(
    model: &SidebarModel,
    collapsed: &BTreeSet<Section>,
    folds: &SidebarFolds,
    now: Instant,
) -> Vec<Entry> {
    let hidden: BTreeSet<Section> = collapsed
        .iter()
        .copied()
        .filter(|s| !folds.is_folding(&Body::Section(*s), true, now))
        .collect();
    let closing: Vec<&String> = model
        .collapsed_machines
        .iter()
        .filter(|m| folds.is_folding(&Body::Machine((*m).clone()), true, now))
        .collect();
    let mut entries = if closing.is_empty() {
        layout(model, &hidden)
    } else {
        let mut open = model.clone();
        for m in closing {
            open.collapsed_machines.remove(m);
        }
        let chords: HashMap<String, u8> = layout(model, &BTreeSet::new())
            .iter()
            .filter_map(|e| e.shortcut.map(|n| (row_selector(&e.row), n)))
            .collect();
        let mut entries = layout(&open, &hidden);
        for e in &mut entries {
            if let SidebarRow::MachineGroup { name, collapsed, .. } = &mut e.row {
                *collapsed = model.collapsed_machines.contains(name);
            }
            e.shortcut = chords.get(&row_selector(&e.row)).copied();
        }
        entries
    };
    for head in entries.iter_mut().filter_map(|e| e.head.as_mut()) {
        head.collapsed = collapsed.contains(&head.section);
    }
    entries
}

/// Whether workspace `name` is working a task (its row names the agent and
/// takes a chord; an idle one reads "Idle").
fn workspace_busy(model: &SidebarModel, name: &str) -> bool {
    model
        .workspaces
        .iter()
        .any(|w| w.name == name && w.current_task.is_some())
}

/// The workspace row's tooltip: its state as a sentence when the glyph alone
/// doesn't say enough (what a waiting workspace waits on,
/// [`WorkspaceRow::state_detail`](shelbi_app::view::WorkspaceRow::state_detail)).
/// `None` for every other row, which draws no tooltip.
pub fn workspace_tooltip(model: &SidebarModel, name: &str) -> Option<String> {
    model
        .workspaces
        .iter()
        .find(|w| w.name == name)
        .and_then(|w| w.state_detail())
}

/// The `ordinal`-th selectable entry's selection-chip key: its selector, so
/// the chip follows the item (not its ordinal) when rows come and go.
pub fn selected_key(entries: &[Entry], ordinal: usize) -> Option<SharedString> {
    entries
        .iter()
        .filter(|e| e.row.is_selectable())
        .nth(ordinal)
        .map(|e| row_selector(&e.row).into())
}

// ---------------------------------------------------------------------------
// The window's side.
// ---------------------------------------------------------------------------

/// What the user did in the sidebar. The host (the window) acts on it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SidebarEvent {
    /// Open the `index`-th selectable row (selecting it first).
    Activate(usize),
    /// A header row's Search button: opens the command palette.
    OpenSearch,
    /// The tab bar's `+`: open a New tab, or select the window's.
    NewTab,
    /// Switch to a tab: a project's, or the New tab.
    SwitchTo(String),
    /// Close a tab: a project's `×` (or its context menu's Close Project),
    /// which asks first and stops it; or the New tab's.
    CloseTab(String),
    /// Open a tab's context menu (a right-click on it, or on the header's
    /// project name; the menu's anchor is already set to the pointer).
    OpenTabMenu(String, NamePlace),
    /// Edit a tab's name in place (a double click on it, or its context
    /// menu's Rename), there or in the header.
    RenameTab(String, NamePlace),
    /// Drop the edit, keeping the old name (Esc in the field).
    CancelRename,
    /// Close the tab's context menu (a press outside it).
    CloseTabMenu,
    /// Show the tab menu's Move to Window submenu (its row hovered or
    /// clicked).
    OpenTabSubmenu,
    /// Hide it (another row hovered).
    CloseTabSubmenu,
    /// Move to Window: move a project's tab into another window (`None`: a
    /// new one).
    MoveTab(String, Option<gpui::WindowId>),
    /// A tab's context menu's Close All Other Projects: close every other
    /// tab's project, keeping this one.
    CloseOtherTabs(String),
    /// The pointer entered (`true`) or left a project's tab.
    HoverTab(String, bool),
    /// A drag of a project's tab began (the pointer moved past the drag
    /// threshold with the button down on it).
    DragTab(String),
    /// The dragged tab moved (anywhere: the window follows a tab drag
    /// past its edges, `tab-tearoff`), the pointer at the window's mouse
    /// position.
    DragTabMoved,
    /// The dragged tab was released: it lands in the bar it is over (in the
    /// gap there, if any), or, torn off, in a window of its own.
    DropTab,
    /// The machine switcher's button was clicked: open its menu, or close
    /// it (`ms-switcher-ui`).
    ToggleMachineMenu,
    /// Space or Return on the focused switcher: open its menu with the
    /// window's machine lit.
    OpenMachineMenuKeys,
    /// Close the switcher's menu (a press outside it).
    CloseMachineMenu,
    /// The pointer moved onto a row of the switcher's menu.
    LightMachineItem(super::machine_switcher::MenuItem),
    /// A machine picked in the switcher's menu.
    PickMachine(shelbi_app::launch::machines::MachineId),
    /// The switcher's Connect to remote.
    ConnectFromSwitcher,
    /// Open a machine row's context menu (a right-click on it; its anchor is
    /// already set to the pointer).
    OpenMachineRowMenu(shelbi_app::launch::machines::MachineId),
    /// Close a machine row's context menu (a press outside it).
    CloseMachineRowMenu,
    /// One of a machine row's context menu's actions.
    MachineRowAction(
        shelbi_app::launch::machines::MachineId,
        super::machine_switcher::RowAction,
    ),
    /// Collapse or expand a section (its header).
    ToggleSection(Section),
    /// The Zen pill.
    ToggleZen,
    /// The unread-errors button.
    OpenErrors,
    OpenSettings,
    /// The footer's megaphone: Contact Us.
    SendFeedback,
    /// Toggle sidebar (a header row's, or the tab bar's while the sidebar
    /// is hidden): hide or show the sidebar.
    Collapse,
    /// The settings sidebar's back button.
    LeaveSettings,
    /// A settings sidebar row.
    ShowSettingsPage(SettingsPage),
}

/// The window the sidebar is drawn into.
pub trait SidebarHost: 'static + Sized {
    fn sidebar_event(&mut self, event: SidebarEvent, window: &mut Window, cx: &mut Context<Self>);
}

/// Everything one sidebar frame draws. All of it is in memory: rendering
/// never reads state.
pub struct SidebarProps<'a> {
    pub model: &'a SidebarModel,
    /// The shown project's tab id: whose name the header shows.
    pub project: &'a str,
    /// The field the header's name is being edited in.
    pub rename: Option<&'a Entity<InputState>>,
    /// The tab context menu's anchor, which a right-click on the header's
    /// name sets.
    pub tab_menu_anchor: &'a Anchor,
    /// The review decisions running: their rows say so.
    pub decisions: &'a ReviewDecisions,
    /// The sections the user has collapsed.
    pub collapsed: &'a BTreeSet<Section>,
    /// The sections and machine groups folding open or closed.
    pub folds: &'a SidebarFolds,
    /// The frame's time, for the folds.
    pub now: Instant,
    /// The selected row's selectable-row ordinal over [`layout`]'s rows, or
    /// `None` when what the main area shows has no row.
    pub selection: Option<usize>,
    pub link: Option<DaemonLink>,
    pub width: f32,
    /// The rows' scroll, owned by the window so it outlives frames the
    /// sidebar isn't drawn in (a review panel standing in for it).
    pub scroll: ScrollHandle,
    /// The selectable rows, measured for the selection chip's slide.
    pub track: SharedTrack,
    /// The sliding selection chip's bounds while it moves between rows.
    pub chip: Option<Bounds<Pixels>>,
    /// The palette-open chord, for the header's Search tooltip (`⌘K`).
    pub palette_chord: &'a str,
}

/// One row's text: the primary label, the right-aligned label, and a
/// review's second line (`#401` and the branch).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RowText {
    pub label: String,
    pub right: Option<String>,
    /// A review's issue number (`#401`), when its tracker has one.
    pub number: Option<String>,
    pub branch: Option<String>,
}

/// The text of a non-nav row. Pure, so its labels are tested.
pub fn row_text(row: &SidebarRow, model: &SidebarModel) -> RowText {
    let plain = |label: String| RowText {
        label,
        right: None,
        number: None,
        branch: None,
    };
    match row {
        SidebarRow::Nav { label, .. } => plain(label.clone()),
        SidebarRow::Section(label) => plain(
            Section::of_label(label)
                .map_or_else(|| label.clone(), |s| s.label().to_string()),
        ),
        SidebarRow::ConfigError(message) => plain(format!("! {message}")),
        SidebarRow::Blank => plain(String::new()),
        SidebarRow::Loading => plain("Loading…".into()),
        SidebarRow::MachineGroup {
            name,
            collapsed,
            total,
            active,
        } => RowText {
            label: name.clone(),
            right: collapsed.then(|| format!("({total}, {active} active)")),
            number: None,
            branch: None,
        },
        SidebarRow::Workspace {
            name,
            badge,
            right_label,
            ..
        } => RowText {
            label: name.clone(),
            right: if *badge == WorkspaceBadge::Unknown {
                Some(right_label.clone())
            } else if workspace_busy(model, name) {
                (!right_label.is_empty()).then(|| right_label.clone())
            } else if *badge == WorkspaceBadge::Loading {
                None
            } else {
                Some("Idle".into())
            },
            number: None,
            branch: None,
        },
        SidebarRow::Review {
            task_id,
            title,
            branch,
            result,
            ..
        } => RowText {
            label: title.clone(),
            right: None,
            number: model
                .reviews
                .iter()
                .find(|r| &r.task_id == task_id)
                .and_then(|r| r.number)
                .map(|n| format!("#{n}")),
            // A result issue hands off no branch: its result's summary
            // takes the line (`✓ Deployed v1.8.2 to production.`).
            branch: Some(result.as_ref().map_or_else(|| branch.clone(), |r| r.line())),
        },
    }
}

/// How a row's state glyph draws: one of the component's glyphs in a
/// color, or (for the states the component doesn't draw) the shared badge's
/// text glyph.
#[derive(Debug, Clone, PartialEq)]
pub enum StateGlyph {
    Drawn(crate::assets::Glyph, Hsla),
    /// The awaiting-input disc: yellow, its `?` cut out over a dark disc.
    Question(Hsla),
    /// The waiting disc: cyan, three dots cut out over a white disc.
    Waiting(Hsla),
    Text(String, Hsla),
}

/// A workspace's state glyph: green play while working, the yellow `?`
/// while it waits for input, the cyan `⋯` while a job or background work it
/// started will wake it, a yellow raised hand while its runner is stopped at
/// a usage limit, a quiet dot while idle, a fainter one while its state is
/// unknown.
pub fn workspace_glyph(badge: WorkspaceBadge, theme: &Theme) -> StateGlyph {
    match badge {
        WorkspaceBadge::Working => StateGlyph::Drawn(glyphs::PLAY, theme.icon_green),
        WorkspaceBadge::AwaitingInput => StateGlyph::Question(theme.icon_yellow),
        WorkspaceBadge::Waiting => StateGlyph::Waiting(theme.icon_cyan),
        // A runner stopped at a usage limit: the raised hand, in the pause's
        // yellow. The row's right label names the limit and its reset; its
        // tooltip says the same as a sentence.
        WorkspaceBadge::LimitReached => StateGlyph::Drawn(glyphs::HAND_RAISED, theme.icon_yellow),
        WorkspaceBadge::Idle => StateGlyph::Drawn(glyphs::DOT, quiet_glyph(theme)),
        WorkspaceBadge::Loading => StateGlyph::Text(badge.glyph().to_string(), theme.muted),
        // The idle dot, dimmed: no state claimed.
        WorkspaceBadge::Unknown => StateGlyph::Drawn(glyphs::DOT, unknown_glyph(theme)),
        WorkspaceBadge::AwaitingPermission | WorkspaceBadge::Paused => StateGlyph::Text(
            badge.glyph().to_string(),
            theme.decoration(badge.decoration_color()),
        ),
    }
}

/// A review's state glyph: the cyan check while it is served, a quiet dot
/// while it waits for a slot, a cyan play while it loads onto one.
pub fn review_glyph(state: ReviewState, theme: &Theme) -> StateGlyph {
    match state {
        ReviewState::Serving => StateGlyph::Drawn(glyphs::CHECK, theme.icon_cyan),
        ReviewState::Loading => StateGlyph::Drawn(glyphs::PLAY, theme.icon_cyan),
        ReviewState::Pending => StateGlyph::Drawn(glyphs::DOT, quiet_glyph(theme)),
    }
}

/// A queued review's glyph while a bump of it is pending
/// (`bump-queued-review`): a 12pt spinning arc in the warning yellow while it
/// waits (gpui holds an animation still under Reduce Motion), a red `!` once
/// the swap failed.
pub fn review_bump_glyph(note: &ReviewBumpNote, theme: &Theme) -> AnyElement {
    if note.is_waiting() {
        let id = SharedString::from(format!("sidebar-review-bump-{}", note.task_id));
        crate::elements::spinner::spinner_sized(id, theme.warning, 12.0).into_any_element()
    } else {
        render_glyph(StateGlyph::Text("!".into(), theme.error))
    }
}

/// An unknown workspace's dot: the quiet glyph's slate at half its strength.
fn unknown_glyph(theme: &Theme) -> Hsla {
    let mut c = theme.gray;
    c.a = 0.3;
    c
}

/// The component's quiet glyphs (the idle dot, the section chevron):
/// `theme.gray`'s slate at 60%.
fn quiet_glyph(theme: &Theme) -> Hsla {
    let mut c = theme.gray;
    c.a = 0.6;
    c
}

pub fn render_glyph(g: StateGlyph) -> AnyElement {
    match g {
        StateGlyph::Drawn(g, color) => glyph(g).text_color(color).into_any_element(),
        StateGlyph::Question(color) => cutout_disc(glyphs::QUESTION, color),
        StateGlyph::Waiting(color) => cutout_disc(glyphs::WAITING, color),
        StateGlyph::Text(text, color) => div()
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .size(px(12.0))
            .type_style(Type::XSmall)
            .text_color(color)
            .child(text)
            .into_any_element(),
    }
}

/// The near-black fill under a cut-out glyph's mark, the same in every theme:
/// it shows through the Question glyph's `?` and the Waiting glyph's dots.
const CUTOUT_UNDER: u32 = 0x131418;

/// A disc glyph with its mark cut out, over a 10pt disc in [`CUTOUT_UNDER`]
/// so the mark reads on either theme (the Figma `Status` glyphs' `circle`
/// layer).
fn cutout_disc(g: crate::assets::Glyph, color: Hsla) -> AnyElement {
    div()
        .relative()
        .flex_none()
        .size(g.size())
        .child(
            div()
                .absolute()
                .top(px(1.0))
                .left(px(1.0))
                .size(px(10.0))
                .rounded_full()
                .bg(gpui::rgb(CUTOUT_UNDER)),
        )
        .child(glyph(g).absolute().top_0().left_0().text_color(color))
        .into_any_element()
}

/// The Heroicon for a nav view.
pub fn nav_icon(view: &View) -> Icon {
    match view {
        View::Session(_) => icons::CHAT_BUBBLE_OVAL_LEFT_ELLIPSIS,
        View::Issues => icons::RECTANGLE_STACK,
        View::Changelog => icons::ROCKET_LAUNCH,
        View::Docs => icons::BOOK_OPEN,
        // Palette-only now (no sidebar row): the bolt the Figma Activity
        // frame draws, beside the Changelog's rocket there.
        View::Activity => icons::BOLT,
        View::Machines => icons::SERVER_STACK,
        // A queue of work running in the background (Activity has the
        // bolt, Reminders the clock, the shells the command line).
        View::Jobs => icons::QUEUE_LIST,
        View::Reminders => icons::CLOCK,
    }
}

/// A nav view's name: its row's, and its page's header.
pub fn nav_name(view: &View) -> &'static str {
    match view {
        View::Session(_) => view_label(NavView::Orchestrator),
        View::Issues => view_label(NavView::Issues),
        View::Changelog => view_label(NavView::Changelog),
        View::Docs => view_label(NavView::Docs),
        View::Jobs | View::Reminders => view_label(NavView::JobsReminders),
        // Palette-only: they have no row.
        View::Activity => "Activity",
        View::Machines => "Machines",
    }
}

/// A stable debug-selector name for a row, for tests and the inspector.
pub fn row_selector(row: &SidebarRow) -> String {
    match row {
        SidebarRow::Nav { label, .. } => format!("sidebar-nav-{label}"),
        SidebarRow::Section(label) => format!("sidebar-section-{label}"),
        SidebarRow::ConfigError(_) => "sidebar-config-error".into(),
        SidebarRow::Blank => "sidebar-blank".into(),
        SidebarRow::Loading => "sidebar-loading".into(),
        SidebarRow::MachineGroup { name, .. } => format!("sidebar-machine-{name}"),
        SidebarRow::Workspace { name, .. } => format!("sidebar-ws-{name}"),
        SidebarRow::Review { task_id, .. } => format!("sidebar-review-{task_id}"),
    }
}

/// The header row's Search button (Heroicons `magnifying-glass`), its
/// tooltip naming the palette's chord; the caller adds the click.
pub fn search_button(id: &'static str, palette_chord: &str, theme: &Theme) -> gpui::Stateful<gpui::Div> {
    toolbar_button(id, heroicon(icons::MAGNIFYING_GLASS), theme).tooltip(style::tooltip(search_tip(palette_chord)))
}

/// The palette-open chord (`⌘K`) for views that aren't the window (the
/// review panel's Search tooltip): the window sets it with its keymaps.
#[derive(Debug, Clone, Default)]
pub struct PaletteChord(pub SharedString);

impl gpui::Global for PaletteChord {}

impl PaletteChord {
    /// The chord set, or nothing before the window's keymaps are read.
    pub fn of(cx: &gpui::App) -> SharedString {
        cx.try_global::<PaletteChord>().map(|c| c.0.clone()).unwrap_or_default()
    }
}

/// What Search says in its tooltip: `Search (⌘K)`.
pub fn search_tip(palette_chord: &str) -> String {
    if palette_chord.is_empty() {
        "Search".to_string()
    } else {
        format!("Search ({palette_chord})")
    }
}

/// A Toggle sidebar button (Heroicons `sidebar`); `shown`, when known,
/// says what a click does in its tooltip (a task panel stands in a hidden
/// sidebar's column too, so its toggle says only "Toggle sidebar"). The
/// caller adds the click.
pub fn toggle_button(id: &'static str, shown: Option<bool>, theme: &Theme) -> gpui::Stateful<gpui::Div> {
    let tip = match shown {
        Some(true) => "Hide the sidebar",
        Some(false) => "Show the sidebar",
        None => "Toggle sidebar",
    };
    toolbar_button(id, heroicon(icons::SIDEBAR), theme).tooltip(style::tooltip(tip))
}

/// The column's header row (the Navigation component's Toolbar, 2196:6837
/// and its Workspace, Review and Settings variants): [`HEADER_H`] tall,
/// `lead` from `pad_left` in and growing, then Search and Toggle sidebar
/// ([`search_button`], [`toggle_button`]), 32pt each, [`HEADER_GAP`] apart,
/// 8pt from the right. `search` is `None` where the frame hides it (the
/// Workspace task panel, 2220:18764): the toggle alone.
pub fn header_row(
    lead: impl IntoElement,
    pad_left: f32,
    search: Option<gpui::Stateful<gpui::Div>>,
    toggle: gpui::Stateful<gpui::Div>,
) -> Div {
    div()
        .flex()
        .flex_row()
        .flex_none()
        .items_center()
        .gap(px(HEADER_GAP))
        .h(px(HEADER_H))
        .pl(px(pad_left))
        .pr(px(HEADER_PAD_RIGHT))
        .child(div().flex().flex_row().flex_1().min_w_0().items_center().child(lead))
        .children(search)
        .child(toggle)
}

/// The default sidebar's header label: the shown project's name, as its tab
/// says it (Large/Semibold, in a 28pt row 8pt in, where the frame's
/// switcher trigger sits), an ellipsis cutting a long one short of the
/// toggle. The tab bar switches projects; a double click here edits the name
/// in place (`rename`, the field, while it is), and a right-click opens the
/// project's tab menu, whose Rename Project does the same.
fn project_label<H: SidebarHost>(
    name: &str,
    project: &str,
    rename: Option<&Entity<InputState>>,
    menu_anchor: &Anchor,
    theme: &Theme,
    cx: &mut Context<H>,
) -> AnyElement {
    if let Some(input) = rename {
        // Its 1pt border and this put the text where the name's was.
        return name_field::render(input, "sidebar-header-rename", Type::LargeSemibold, theme, cx)
            .px(px(HEADER_NAME_PAD - 1.0))
            .into_any_element();
    }
    let name = name.to_string();
    let (renamed, menu_for) = (project.to_string(), project.to_string());
    let menu_anchor = menu_anchor.clone();
    div()
        .id("sidebar-header-title")
        .debug_selector(|| "sidebar-header-title".into())
        .on_click(cx.listener(move |this, ev: &ClickEvent, window, cx| {
            if ev.click_count() == 2 {
                this.sidebar_event(SidebarEvent::RenameTab(renamed.clone(), NamePlace::Header), window, cx)
            }
        }))
        .on_mouse_down(
            MouseButton::Right,
            cx.listener(move |this, ev: &MouseDownEvent, window, cx| {
                cx.stop_propagation();
                menu_anchor.set(Some(Bounds::new(ev.position, gpui::Size::default())));
                this.sidebar_event(SidebarEvent::OpenTabMenu(menu_for.clone(), NamePlace::Header), window, cx)
            }),
        )
        .flex()
        .flex_row()
        .items_center()
        .h(px(28.0))
        .px(px(HEADER_NAME_PAD))
        .min_w_0()
        .child(
            div()
                .debug_selector(|| "sidebar-header-name".into())
                .min_w_0()
                .truncate()
                .type_style(Type::LargeSemibold)
                .text_color(theme.foreground)
                .child(name),
        )
        .into_any_element()
}

/// What the default sidebar's header says: the shown project's display
/// name, the label its tab shows (a remote window's, its far project's).
pub fn header_title(model: &SidebarModel) -> &str {
    &model.project_label
}

/// A 32pt square toolbar button (a header row's, the footer's): the icon in
/// gray, a fill fading in and the icon going loud on hover.
pub(crate) fn toolbar_button(id: &'static str, icon: Svg, theme: &Theme) -> gpui::Stateful<gpui::Div> {
    let radius = px(TOOLBAR_BUTTON_RADIUS);
    let loud = theme.text_loud;
    let d = div()
        .id(id)
        .debug_selector(move || id.into())
        .group(id)
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(px(TOOLBAR_BUTTON))
        .rounded(radius)
        .cursor_pointer();
    fill_layer(
        d,
        id,
        radius,
        [theme.background.opacity(0.0), theme.background_hover, theme.background_active],
    )
    .child(
        icon.text_color(theme.icon)
            .group_hover(id, move |s| s.text_color(loud)),
    )
}

/// Render the sidebar.
pub fn render<H: SidebarHost>(
    props: SidebarProps<'_>,
    theme: &Theme,
    cx: &mut Context<H>,
) -> AnyElement {
    // With the daemon unreachable, the rows claim no live state: each draws
    // it unknown, saying why on hover (`shelbi_app::daemon_link`).
    let unknown;
    let props = if props.link == Some(DaemonLink::Polling) {
        unknown = props.model.with_statuses_unknown();
        SidebarProps { model: &unknown, ..props }
    } else {
        props
    };
    let entries = drawn(props.model, props.collapsed, props.folds, props.now);
    let nav_n = entries
        .iter()
        .take_while(|e| matches!(e.row, SidebarRow::Nav { .. }))
        .count();
    // Selectable ordinal for each entry, over [`layout`]'s rows: a row
    // folding away is drawn but has none.
    let mut ordinal = 0usize;
    let ordinals: Vec<Option<usize>> = entries
        .iter()
        .map(|e| {
            (e.row.is_selectable() && !e.closing(props.collapsed, props.model)).then(|| {
                ordinal += 1;
                ordinal - 1
            })
        })
        .collect();

    let nav = entries[..nav_n]
        .iter()
        .zip(&ordinals)
        .map(|(entry, ord)| render_nav_row(&entry.row, *ord, &props, theme, cx))
        .collect::<Vec<_>>();
    // While the selection chip slides it is drawn here, under every row.
    let chip = props.chip.map(|bounds| {
        style::sliding_nav_chip(bounds, theme)
    });
    let rest = render_bodies(&entries[nav_n..], &ordinals[nav_n..], &props, theme, cx);
    let header = header_row(
        project_label(header_title(props.model), props.project, props.rename, props.tab_menu_anchor, theme, cx),
        BLOCK_X,
        Some(search_button("sidebar-search", props.palette_chord, theme).on_click(cx.listener(
            |this, _, window, cx| this.sidebar_event(SidebarEvent::OpenSearch, window, cx),
        ))),
        toggle_button("sidebar-toggle", Some(true), theme).on_click(cx.listener(|this, _, window, cx| {
            this.sidebar_event(SidebarEvent::Collapse, window, cx)
        })),
    )
    .debug_selector(|| "sidebar-header".into());

    div()
        .id("sidebar")
        .debug_selector(|| "sidebar".into())
        .flex()
        .flex_col()
        .w(px(props.width))
        .h_full()
        .flex_none()
        .relative()
        .bg(theme.nested(theme.sidebar))
        .text_color(theme.foreground)
        .type_style(Type::Base)
        .child(motion::origin_probe(&props.track))
        .children(chip)
        .child(header)
        .child(
            div()
                .flex()
                .flex_col()
                .flex_none()
                .gap_1()
                .px(px(BLOCK_X))
                .pt(px(BLOCK_Y))
                .pb(px(BLOCK_Y))
                .children(nav),
        )
        .child(
            div()
                .id("sidebar-rest")
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                .px(px(BLOCK_X))
                .pb(px(BLOCK_Y))
                .overflow_y_scroll()
                .track_scroll(&props.scroll)
                .children(rest),
        )
        .child(render_footer(props.model, props.link, theme, cx))
        .into_any_element()
}

/// The leading column with a task panel in the sidebar's place (the
/// Navigation component's State=Workspace and State=Review): the sidebar's
/// footer under `panel`.
pub fn render_panel_column<H: SidebarHost>(
    panel: impl IntoElement,
    model: &SidebarModel,
    link: Option<DaemonLink>,
    theme: &Theme,
    cx: &mut Context<H>,
) -> AnyElement {
    div()
        .flex()
        .flex_col()
        .size_full()
        .bg(theme.nested(theme.sidebar))
        .text_color(theme.foreground)
        .type_style(Type::Base)
        .child(div().flex().flex_col().flex_1().min_h_0().child(panel))
        .child(render_footer(model, link, theme, cx))
        .into_any_element()
}

fn render_nav_row<H: SidebarHost>(
    row: &SidebarRow,
    ordinal: Option<usize>,
    props: &SidebarProps<'_>,
    theme: &Theme,
    cx: &mut Context<H>,
) -> AnyElement {
    let SidebarRow::Nav { label, view, count } = row else {
        return div().into_any_element();
    };
    let selected = ordinal.is_some() && ordinal == props.selection;
    let selector = row_selector(row);
    let ord = ordinal.unwrap_or_default();
    let painted = div()
        .id(SharedString::from(selector.clone()))
        .debug_selector(move || selector)
        // A screen reader hears the row's name with its count in words.
        .role(gpui::Role::Button)
        .aria_label(shelbi_app::view::nav_accessible_label(label, *count))
        .text_color(theme.foreground)
        .map(|d| selected_row(d, &row_selector(row), selected, ROW_RADIUS, props, theme));
    let hotkey = nav_view_hotkey(view).map(|chord| style::hotkey(&chord, theme).px_0().into_any_element());
    // The running jobs on Jobs & Reminders, in the section headers' badge.
    let badge = count.map(|n| {
        let label = label.clone();
        count_badge(n, selected, theme)
            .debug_selector(move || format!("sidebar-nav-count-{label}"))
            .into_any_element()
    });
    let trailing = match (badge, hotkey) {
        (Some(badge), Some(hotkey)) => Some(
            div()
                .flex()
                .flex_row()
                .flex_none()
                .items_center()
                .gap(px(6.0))
                .child(badge)
                .child(hotkey)
                .into_any_element(),
        ),
        (badge, hotkey) => badge.or(hotkey),
    };
    nav_item(painted, nav_icon(view), label.clone(), trailing, selected, theme)
        .on_click(cx.listener(move |this, _, window, cx| {
            this.sidebar_event(SidebarEvent::Activate(ord), window, cx)
        }))
        .into_any_element()
}

/// The component's nav item (the sidebar's nav, the task panels' views):
/// 34pt, fully rounded, 8pt in on the left and 12 on the right, the icon, the
/// label growing, then `trailing` (the hotkey, with no inset of its own);
/// `current` turns the icon to the accent. `d` comes painted with its state
/// (the chip and its loud, medium label, the keyboard's fill, the hover fill),
/// so the content lands over the fill.
pub fn nav_item(
    d: gpui::Stateful<gpui::Div>,
    icon: Icon,
    label: impl Into<SharedString>,
    trailing: Option<AnyElement>,
    current: bool,
    theme: &Theme,
) -> gpui::Stateful<gpui::Div> {
    let label = label.into();
    let (icon_name, end_name) = (label.clone(), label.clone());
    d.relative()
        .flex()
        .flex_row()
        .flex_none()
        .items_center()
        .gap(px(6.0))
        .pl(px(NAV_ITEM_PAD_LEFT))
        .pr(px(NAV_ITEM_PAD_RIGHT))
        .h(px(NAV_ITEM_H))
        .rounded(px(ROW_RADIUS))
        .cursor_pointer()
        .child(
            heroicon(icon)
                .text_color(if current { theme.accent } else { theme.icon })
                .debug_selector(move || format!("nav-item-icon-{icon_name}")),
        )
        .child(div().flex_1().min_w_0().truncate().child(label))
        .children(trailing.map(|trailing| {
            div()
                .flex()
                .flex_none()
                .debug_selector(move || format!("nav-item-end-{end_name}"))
                .child(trailing)
        }))
}

/// Paint a row selected (the chip) or hoverable, and measure it for the
/// chip's slide. While the chip slides, the floating one stands in for the
/// row's own.
fn selected_row(
    d: gpui::Stateful<gpui::Div>,
    key: &str,
    selected: bool,
    radius: f32,
    props: &SidebarProps<'_>,
    theme: &Theme,
) -> gpui::Stateful<gpui::Div> {
    let inline = props.chip.is_none();
    style::row_state_rounded(
        d,
        key.to_string(),
        selected,
        false,
        inline,
        px(radius),
        theme,
    )
    .child(motion::probe(&props.track, key.to_string()))
    .when(selected, |d| d.child(selection_marker()))
}

/// A zero-size marker inside the selected row, so a test can find the
/// selection.
fn selection_marker() -> impl IntoElement {
    div()
        .debug_selector(|| "sidebar-selection".into())
        .absolute()
        .size_0()
}

/// The count badge's corners.
const COUNT_BADGE_RADIUS: f32 = 4.0;

/// The count badge: a section header's reviews, the Jobs & Reminders nav
/// row's running jobs. 16pt tall, at least as wide, XSmall/Medium on the
/// window's background. On the selected nav row (`on_chip`) the chip is that
/// color, so there it takes the sidebar's and keeps its shape, cut where the
/// card's edge crosses it as the chip is ([`style::region_chip`]).
fn count_badge(n: usize, on_chip: bool, theme: &Theme) -> Div {
    let d = div()
        .relative()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .h(px(16.0))
        .min_w(px(16.0))
        .px_1()
        .rounded(px(COUNT_BADGE_RADIUS));
    let d = match on_chip {
        true => style::surface_fill(d, theme.sidebar_sides(), theme.sidebar, px(COUNT_BADGE_RADIUS)),
        false => d.bg(theme.background),
    };
    d.type_style(Type::XSmallMedium).text_color(theme.foreground).child(n.to_string())
}

/// A section header: the label (Small/Medium, muted), the count badge, and
/// the chevron, which turns to point right as the section folds closed
/// (`openness`, 1 open). A click anywhere on it collapses or expands the
/// section.
fn render_section_head<H: SidebarHost>(
    base: gpui::Stateful<gpui::Div>,
    head: &SectionHead,
    openness: f32,
    label: String,
    theme: &Theme,
    cx: &mut Context<H>,
) -> AnyElement {
    let section = head.section;
    let chevron = glyph(glyphs::CHEVRON_DOWN)
        .text_color(quiet_glyph(theme))
        .with_transformation(fold::chevron(openness));
    base.flex()
        .flex_row()
        .items_center()
        .gap_1()
        .px(px(HEAD_PAD_X))
        .pt_2()
        .pb_1()
        .cursor_pointer()
        .child(
            div()
                .debug_selector(move || format!("sidebar-section-label-{}", section.key()))
                .type_style(Type::SmallMedium)
                .text_color(theme.muted)
                .child(label),
        )
        .children(head.count.map(|n| count_badge(n, false, theme)))
        .child(chevron)
        .on_click(cx.listener(move |this, _, window, cx| {
            this.sidebar_event(SidebarEvent::ToggleSection(section), window, cx)
        }))
        .into_any_element()
}

/// The rows under the nav, each section's body (and each machine group's,
/// inside it) in its own fold.
fn render_bodies<H: SidebarHost>(
    entries: &[Entry],
    ordinals: &[Option<usize>],
    props: &SidebarProps<'_>,
    theme: &Theme,
    cx: &mut Context<H>,
) -> Vec<AnyElement> {
    // A run of consecutive rows sharing `key`'s body (`None`: no body).
    type Run<T> = (Option<T>, std::ops::Range<usize>);
    fn runs<T: PartialEq>(range: std::ops::Range<usize>, key: impl Fn(usize) -> Option<T>) -> Vec<Run<T>> {
        let mut out: Vec<Run<T>> = Vec::new();
        for i in range {
            let k = key(i);
            match out.last_mut() {
                Some((last, r)) if k.is_some() && *last == k => r.end = i + 1,
                _ => out.push((k, i..i + 1)),
            }
        }
        out
    }
    let mut out = Vec::new();
    for (section, range) in runs(0..entries.len(), |i| entries[i].section) {
        let mut rows = Vec::new();
        for (machine, range) in runs(range, |i| entries[i].machine.clone()) {
            let mut machine_rows: Vec<AnyElement> = range
                .map(|i| render_row(i, &entries[i], ordinals[i], props, theme, cx))
                .collect();
            match machine {
                Some(name) => {
                    let collapsed = props.model.collapsed_machines.contains(&name);
                    rows.push(fold_body(props, Body::Machine(name), collapsed, machine_rows));
                }
                None => rows.append(&mut machine_rows),
            }
        }
        match section {
            Some(section) => {
                let collapsed = props.collapsed.contains(&section);
                out.push(fold_body(props, Body::Section(section), collapsed, rows));
            }
            None => out.append(&mut rows),
        }
    }
    out
}

/// `rows` as body `key`'s fold, as open as it is this frame.
fn fold_body(props: &SidebarProps<'_>, key: Body, collapsed: bool, rows: Vec<AnyElement>) -> AnyElement {
    let openness = props.folds.openness(&key, collapsed, props.now);
    let selector = match &key {
        Body::Section(s) => format!("sidebar-body-{}", s.key()),
        Body::Machine(name) => format!("sidebar-body-machine-{name}"),
    };
    props
        .folds
        .body(key, openness, div().flex().flex_col().children(rows))
        .debug_selector(move || selector)
        .into_any_element()
}

fn render_row<H: SidebarHost>(
    index: usize,
    entry: &Entry,
    ordinal: Option<usize>,
    props: &SidebarProps<'_>,
    theme: &Theme,
    cx: &mut Context<H>,
) -> AnyElement {
    let row = &entry.row;
    let selector = row_selector(row);
    let text = row_text(row, props.model);
    // A row's element is its row's, not its position's: its fade (the
    // spring's state lives under the element) stays with it as rows arrive,
    // leave and reorder above it. The blanks between sections repeat.
    let id: gpui::ElementId = match row {
        SidebarRow::Blank => ("sidebar-row", index).into(),
        _ => SharedString::from(selector.clone()).into(),
    };
    let base = div()
        .id(id)
        .debug_selector({
            let selector = selector.clone();
            move || selector
        })
        .flex_none();
    let selected = ordinal.is_some() && ordinal == props.selection;
    let ord = ordinal.unwrap_or_default();
    // A selectable row's frame: `pad_x` in, 4pt above and below, fully rounded
    // or, with two lines, a card's corners; selectable and clickable.
    let radius = if matches!(row, SidebarRow::Review { .. }) { TALL_ROW_RADIUS } else { ROW_RADIUS };
    let item = |base: gpui::Stateful<gpui::Div>, pad_x: f32| {
        base.relative()
            .flex()
            .px(px(pad_x))
            .py_1()
            .rounded(px(radius))
            .cursor_pointer()
            .text_color(theme.foreground)
            .map(|d| selected_row(d, &selector, selected, radius, props, theme))
            .when(ordinal.is_some(), |d| {
                d.on_click(cx.listener(move |this, _, window, cx| {
                    this.sidebar_event(SidebarEvent::Activate(ord), window, cx)
                }))
            })
    };
    let shortcut = entry.shortcut.map(|n| {
        let selector = format!("{selector}-hotkey");
        style::hotkey(&row_hotkey(n), theme).px_0().debug_selector(move || selector)
    });
    // A message in the list (loading, a config error), named for tests.
    let message = |text: String| div().debug_selector(|| "sidebar-message".into()).child(text);
    match row {
        // The space between sections: each section's own 8pt below, the
        // next one's 8pt above. Under the nav, whose block already ends 8pt
        // down, only the section's own.
        SidebarRow::Blank if index == 0 => base.h(px(BLOCK_Y)).into_any_element(),
        SidebarRow::Blank => base.h(px(2.0 * BLOCK_Y)).into_any_element(),
        SidebarRow::Section(_) => match &entry.head {
            Some(head) => {
                let openness = props.folds.openness(&Body::Section(head.section), head.collapsed, props.now);
                render_section_head(base, head, openness, text.label, theme, cx)
            }
            None => base
                .px(px(HEAD_PAD_X))
                .pt_2()
                .pb_1()
                .type_style(Type::SmallMedium)
                .text_color(theme.muted)
                .child(text.label)
                .into_any_element(),
        },
        SidebarRow::Loading => base
            .px(px(HEAD_PAD_X))
            .h(px(LIST_ROW_H))
            .flex()
            .items_center()
            .italic()
            .type_style(Type::Small)
            .text_color(theme.muted)
            .child(message(text.label))
            .into_any_element(),
        SidebarRow::ConfigError(_) => base
            .px(px(HEAD_PAD_X))
            .py_1()
            .type_style(Type::Small)
            .text_color(theme.error)
            .child(message(text.label))
            .into_any_element(),
        SidebarRow::Nav { .. } => base.into_any_element(),
        SidebarRow::MachineGroup { name, collapsed, .. } => {
            let openness = props.folds.openness(&Body::Machine(name.clone()), *collapsed, props.now);
            let chevron = glyph(glyphs::CHEVRON_DOWN)
                .text_color(quiet_glyph(theme))
                .with_transformation(fold::chevron(openness))
                .debug_selector({
                    let name = name.clone();
                    move || format!("sidebar-machine-chevron-{name}")
                });
            // The name then its chevron, inset as a section header draws them.
            item(base, HEAD_PAD_X)
                .flex_row()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap_1()
                        .min_w_0()
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .type_style(Type::SmallMedium)
                                .text_color(theme.muted)
                                .child(text.label)
                                .debug_selector({
                                    let name = name.clone();
                                    move || format!("sidebar-machine-name-{name}")
                                }),
                        )
                        .child(chevron),
                )
                .child(div().flex_1())
                .children(text.right.map(|right| {
                    let name = name.clone();
                    div()
                        .flex_none()
                        .type_style(Type::XSmall)
                        .text_color(theme.muted)
                        .child(right)
                        .debug_selector(move || format!("sidebar-machine-count-{name}"))
                }))
                .into_any_element()
        }
        SidebarRow::Workspace { name, badge, .. } => {
            // An unknown row reads plain: it may not be working at all.
            let busy = workspace_busy(props.model, name) && *badge != WorkspaceBadge::Unknown;
            let tip = workspace_tooltip(props.model, name);
            // A machine's workspaces have the same frame as a lone machine's:
            // no indent under its name but the rows' own inset.
            item(base, ROW_PAD_X)
                .when_some(tip, |d, tip| d.tooltip(style::tooltip(tip)))
                .flex_row()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .flex()
                        .flex_none()
                        .child(render_glyph(workspace_glyph(*badge, theme)))
                        .debug_selector({
                            let name = name.clone();
                            move || format!("sidebar-ws-glyph-{name}")
                        }),
                )
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .map(|d| {
                            if busy || selected {
                                d.type_style(Type::SmallMedium).text_color(theme.text_loud)
                            } else {
                                d.type_style(Type::Small).text_color(theme.foreground)
                            }
                        })
                        .child(text.label)
                        .debug_selector({
                            let name = name.clone();
                            move || format!("sidebar-ws-name-{name}")
                        }),
                )
                // The label takes only the room the name leaves, in its
                // longest form that fits there (`Limit · resumes 11pm`); the
                // tooltip keeps the whole sentence.
                .child(
                    div()
                        .flex()
                        .flex_1()
                        .min_w_0()
                        .map(|d| {
                            if busy {
                                d.type_style(Type::XSmallSemibold).text_color(theme.foreground)
                            } else {
                                d.type_style(Type::XSmall).text_color(theme.muted)
                            }
                        })
                        .children(text.right.map(|right| fitted_label(&right)))
                        .debug_selector({
                            let name = name.clone();
                            move || format!("sidebar-ws-right-{name}")
                        }),
                )
                .children(shortcut)
                .into_any_element()
        }
        SidebarRow::Review {
            task_id, state, result, ..
        } => {
            let result_tone = result.as_ref().map(|r| {
                let tone = shelbi_app::review::result::OutcomeTone::of(r.outcome);
                crate::views::result_review::tone_color(tone, theme)
            });
            let deciding = props.decisions.running(task_id).map(Decision::row_note);
            // A pending bump: the spinner (or a failure's red mark) for the
            // glyph, its note for the branch, the sentence in the tooltip.
            let bump = props.model.bump_for(task_id).filter(|_| deciding.is_none());
            let bump_note = bump.map(|b| (b.row_note(), b.is_waiting()));
            let tip = bump.map(|b| b.message());
            let plain = deciding.is_none() && bump.is_none();
            let title = div()
                .flex_1()
                .min_w_0()
                .truncate()
                .type_style(Type::XSmallMedium)
                .text_color(if selected { theme.text_loud } else { theme.foreground })
                .child(text.label);
            let second = div()
                .flex()
                .flex_row()
                .items_center()
                .gap_2()
                .type_style(Type::XSmall)
                .text_color(theme.muted)
                .children(text.number.map(|n| div().flex_none().child(n)))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .when_some(deciding, |line, note| {
                            let selector = format!("sidebar-review-deciding-{task_id}");
                            line.debug_selector(move || selector).text_color(theme.warning).child(note)
                        })
                        .when_some(bump_note, |line, (note, waiting)| {
                            let selector = format!("sidebar-review-bump-{task_id}");
                            line.debug_selector(move || selector)
                                .text_color(if waiting { theme.warning } else { theme.error })
                                .child(note)
                        })
                        .when(plain, |line| {
                            line.child(text.branch.unwrap_or_default())
                        })
                        .when_some(result_tone.filter(|_| plain), |line, tone| {
                            let selector = format!("sidebar-review-result-{task_id}");
                            line.debug_selector(move || selector).text_color(tone)
                        }),
                );
            let glyph = match bump {
                Some(note) => review_bump_glyph(note, theme),
                None => render_glyph(review_glyph(*state, theme)),
            };
            item(base, ROW_PAD_X)
                .when_some(tip, |d, tip| d.tooltip(style::tooltip(tip)))
                .flex_row()
                .items_start()
                .gap_1()
                .child(
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .h(px(16.0))
                        .debug_selector({
                            let task_id = task_id.clone();
                            move || format!("sidebar-review-glyph-{task_id}")
                        })
                        .child(glyph),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_w_0()
                        .gap(px(2.0))
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap_2()
                                .child(title)
                                .children(shortcut),
                        )
                        .child(second),
                )
                .into_any_element()
        }
    }
}

fn render_footer<H: SidebarHost>(
    model: &SidebarModel,
    link: Option<DaemonLink>,
    theme: &Theme,
    cx: &mut Context<H>,
) -> impl IntoElement {
    // The version line says something only when it needs a look (the daemon
    // and the CLI disagree, or the board is stale); otherwise it waits in the
    // Settings button's tooltip, as the component draws no version.
    let version = model
        .daemon_version_line
        .clone()
        .filter(|_| model.daemon_version_mismatch)
        .map(|line| div().text_color(theme.error).child(line));
    let banner = board_warning(model.board_banner.clone())
        .map(|banner| div().text_color(theme.warning).child(banner));
    let polling = (link == Some(DaemonLink::Polling)).then(|| {
        div()
            .debug_selector(|| "sidebar-polling".into())
            .flex()
            .flex_row()
            .items_center()
            .gap_1()
            .text_color(theme.warning)
            .child(heroicon(icons::SIGNAL_SLASH).text_color(theme.warning))
            .child(shelbi_app::daemon_link::UNREACHABLE_NOTE)
    });
    let status = footer_status(model, theme).map(|(line, color)| {
        div()
            .debug_selector(|| "sidebar-status".into())
            .text_color(color)
            .child(line)
    });
    let notes: Vec<AnyElement> = status
        .into_iter()
        .map(IntoElement::into_any_element)
        .chain(polling.map(IntoElement::into_any_element))
        .chain(version.map(IntoElement::into_any_element))
        .chain(banner.map(IntoElement::into_any_element))
        .collect();

    let settings_tip = match &model.daemon_version_line {
        Some(line) => format!("Settings · {line}"),
        None => "Settings".to_string(),
    };
    // Settings and Send Feedback together in the left corner (Figma
    // Navigation's footer Toolbar, 4pt apart), the unread-errors badge after
    // them while there are any, then the flexible space.
    let toolbar = div()
        .debug_selector(|| "sidebar-footer-toolbar".into())
        .flex()
        .flex_row()
        .items_center()
        .gap_1()
        .child(
            toolbar_button("sidebar-settings", heroicon(icons::COG_6_TOOTH), theme)
                .tooltip(style::tooltip(settings_tip))
                .on_click(cx.listener(|this, _, window, cx| {
                    this.sidebar_event(SidebarEvent::OpenSettings, window, cx)
                })),
        )
        .child(
            toolbar_button("sidebar-feedback", heroicon(icons::MEGAPHONE), theme)
                .tooltip(style::tooltip("Send Feedback"))
                .on_click(cx.listener(|this, _, window, cx| {
                    this.sidebar_event(SidebarEvent::SendFeedback, window, cx)
                })),
        )
        .when(model.unread_errors > 0, |d| {
            d.child(
                div()
                    .id("sidebar-errors")
                    .debug_selector(|| "sidebar-errors".into())
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .size(px(TOOLBAR_BUTTON))
                    .rounded(px(8.0))
                    .bg(theme.danger_fill)
                    .tooltip(style::tooltip(format!(
                        "{} unread error{}",
                        model.unread_errors,
                        if model.unread_errors == 1 { "" } else { "s" }
                    )))
                    .text_color(theme.error)
                    .type_style(Type::XSmallSemibold)
                    .cursor_pointer()
                    .child("!")
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.sidebar_event(SidebarEvent::OpenErrors, window, cx)
                    })),
            )
        })
        .child(div().flex_1());

    div()
        .flex()
        .flex_col()
        .flex_none()
        .gap_2()
        .p_2()
        .when(!notes.is_empty(), |d| {
            d.child(
                div()
                    .debug_selector(|| "sidebar-version".into())
                    .flex()
                    .flex_col()
                    .gap_1()
                    .px_1()
                    .type_style(Type::XSmall)
                    .children(notes),
            )
        })
        .child(toolbar)
        .child(render_zen_pill(model.zen_mode, theme, cx))
}

/// The Zen pill's fills at rest, hovered and pressed: its own green while Zen
/// is on, the neutral button's while it is off.
fn zen_fills(on: bool, theme: &Theme) -> [Hsla; 3] {
    if on {
        [theme.zen, theme.zen_hover, theme.zen_active]
    } else {
        [theme.background, theme.background_hover, theme.background_active]
    }
}

/// The Zen pill: the footer's full width, 24pt tall, 8pt corners. On, it is
/// a green tint over the canvas with a centered green "Zen mode on"; off
/// (or paused), which the component doesn't draw, the neutral fill with
/// "Zen mode off" in the same shape. A click toggles Zen.
fn render_zen_pill<H: SidebarHost>(
    zen: ZenModeState,
    theme: &Theme,
    cx: &mut Context<H>,
) -> impl IntoElement {
    let on = matches!(zen, ZenModeState::On);
    let id = "sidebar-zen";
    let d = div()
        .id(id)
        .debug_selector(move || id.into())
        .relative()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .w_full()
        .h(px(ZEN_PILL_H))
        .px_2()
        .py_1()
        .rounded(px(ZEN_PILL_RADIUS))
        .overflow_hidden()
        .cursor_pointer();
    // The canvas on the sidebar, as the selected nav row's chip, and cut at
    // the card's edge as it is.
    let d = style::surface_fill(d, theme.chip_sides(), theme.nav_selected, px(ZEN_PILL_RADIUS));
    fill_layer(d, id, px(ZEN_PILL_RADIUS), zen_fills(on, theme))
        .when(on, |d| d.child(div().debug_selector(|| "sidebar-zen-band".into()).absolute().size_0()))
        .child(
            div()
                .type_style(Type::SmallMedium)
                .text_color(if on { theme.success } else { theme.foreground })
                .child(if on { "Zen mode on" } else { "Zen mode off" }),
        )
        .on_click(cx.listener(|this, _, window, cx| {
            this.sidebar_event(SidebarEvent::ToggleZen, window, cx)
        }))
}

/// The footer's status row, worded as the TUI's
/// ([`SidebarModel::footer_status`]): the orchestrator supervisor's failure in
/// red while there is one, else the status line in yellow. `None` hides the
/// row.
/// The shared board banner, kept only when the board needs a look: a stale
/// index (`board 4m stale · quota resets 16:03`) or a cache read with no
/// daemon (`board 4m cached · no daemon`). A warm board's banner is just its
/// age (`board 12s`), a refresh timer the desktop doesn't show; the TUI's
/// footer still does. The feed applies this too (`refresh::sidebar_reader`),
/// so the ticking age never changes the model and repaints an idle window.
pub fn board_warning(banner: Option<String>) -> Option<String> {
    let banner = banner?;
    if banner.contains("stale") || banner.contains("no daemon") {
        return Some(banner);
    }
    // A warm board's age is a timer, not a warning; a board-rules notice after
    // it ("board 12s · Rule `X` is ignored: ...") is one.
    banner.split_once(" · ").map(|(_, notice)| notice.to_string())
}

fn footer_status(model: &SidebarModel, theme: &Theme) -> Option<(String, Hsla)> {
    let line = model.footer_status();
    if line.is_empty() {
        return None;
    }
    let color = if model.orchestrator_status.is_some() {
        theme.error
    } else {
        theme.warning
    };
    Some((line, color))
}

#[cfg(test)]
mod tests {
    use super::*;
    use shelbi_app::view::{ReviewRow, WorkspaceRow};

    fn theme() -> Theme {
        Theme::resolve(
            shelbi_state::ThemePreference::Dark,
            gpui::WindowAppearance::Dark,
        )
    }

    fn ws(name: &str, machine: &str, task: Option<&str>, badge: WorkspaceBadge) -> WorkspaceRow {
        WorkspaceRow {
            name: name.into(),
            machine: machine.into(),
            is_remote: false,
            current_task: task.map(str::to_string),
            agent: task.map(|_| "developer".into()),
            badge,
            pause_reason: None,
            pause_detail: None,
            waiting_on: None,
        }
    }

    fn review(id: &str, state: ReviewState, number: Option<i64>) -> ReviewRow {
        ReviewRow {
            task_id: id.into(),
            title: format!("Task {id}"),
            branch: format!("jlong/{id}"),
            location: (state == ReviewState::Serving).then(|| "hub:4101".into()),
            workspace: None,
            state,
            number,
            pr: None,
            review_path: None,
            result: None,
        }
    }

    /// The component's sample: one served review, two queued, four
    /// workspaces (two working).
    fn model() -> SidebarModel {
        let mut m = SidebarModel::skeleton("demo");
        m.board_loading = false;
        // Documentation on (Settings ▸ Navigation), as the nav was before
        // the setting.
        m.nav = shelbi_app::view::nav_items(&[
            shelbi_core::NavView::Orchestrator,
            shelbi_core::NavView::Issues,
            shelbi_core::NavView::Docs,
            shelbi_core::NavView::Changelog,
        ]);
        m.workspaces = vec![
            ws("alpha", "hub", Some("T-1"), WorkspaceBadge::Working),
            ws("bravo", "hub", None, WorkspaceBadge::Idle),
            ws("charlie", "hub", Some("T-2"), WorkspaceBadge::AwaitingInput),
            ws("delta", "hub", None, WorkspaceBadge::Idle),
        ];
        m.reviews = vec![
            review("R-1", ReviewState::Serving, Some(401)),
            review("Q-1", ReviewState::Pending, Some(402)),
            review("Q-2", ReviewState::Pending, None),
        ];
        m
    }

    fn selectors(entries: &[Entry]) -> Vec<String> {
        entries.iter().map(|e| row_selector(&e.row)).collect()
    }

    #[test]
    fn rows_know_the_body_they_fold_with() {
        let mut m = model();
        m.workspaces.push(ws("echo", "box", Some("T-3"), WorkspaceBadge::Working));
        let entries = layout(&m, &BTreeSet::new());
        let body = |sel: &str| {
            let e = entries.iter().find(|e| row_selector(&e.row) == sel).unwrap();
            (e.section, e.machine.clone())
        };
        assert_eq!(body("sidebar-section-Queued for Review"), (None, None), "a header isn't in its body");
        assert_eq!(body("sidebar-review-Q-1"), (Some(Section::Queued), None));
        assert_eq!(body("sidebar-machine-box"), (Some(Section::Workspaces), None));
        assert_eq!(body("sidebar-ws-echo"), (Some(Section::Workspaces), Some("box".into())));
        assert_eq!(body("sidebar-ws-alpha"), (Some(Section::Workspaces), Some("hub".into())));
    }

    #[test]
    fn a_closing_body_stays_drawn_until_its_fold_ends() {
        let mut m = model();
        m.workspaces.push(ws("echo", "box", Some("T-3"), WorkspaceBadge::Working));
        let t0 = Instant::now();
        let mut folds = SidebarFolds::default();
        let collapsed = BTreeSet::from([Section::Queued]);
        folds.toggle(Body::Section(Section::Queued), true, t0, false);
        m.collapsed_machines.insert("hub".into());
        folds.toggle(Body::Machine("hub".into()), true, t0, false);

        let mid = drawn(&m, &collapsed, &folds, t0 + std::time::Duration::from_millis(50));
        let sel = selectors(&mid);
        assert!(sel.contains(&"sidebar-review-Q-1".to_string()), "closing, still drawn");
        assert!(sel.contains(&"sidebar-ws-alpha".to_string()), "the machine's rows too");
        let head = mid.iter().find_map(|e| e.head.clone().filter(|h| h.section == Section::Queued)).unwrap();
        assert!(head.collapsed, "the header says collapsed");
        let group = mid.iter().find(|e| row_selector(&e.row) == "sidebar-machine-hub").unwrap();
        assert!(matches!(group.row, SidebarRow::MachineGroup { collapsed: true, .. }));
        // The chords are the collapsed layout's: none on the closing
        // machine's rows, so the next machine's row takes ⌃1 (not ⌃3).
        let chord = |sel: &str| mid.iter().find(|e| row_selector(&e.row) == sel).and_then(|e| e.shortcut);
        assert_eq!(chord("sidebar-ws-alpha"), None);
        assert_eq!(chord("sidebar-ws-echo"), Some(1));
        assert_eq!(chord("sidebar-review-Q-1"), Some(3), "a section's rows keep theirs");
        // Only what is collapsed counts as closing.
        let closing: Vec<String> = mid
            .iter()
            .filter(|e| e.closing(&collapsed, &m))
            .map(|e| row_selector(&e.row))
            .collect();
        assert_eq!(
            closing,
            ["sidebar-ws-alpha", "sidebar-ws-bravo", "sidebar-ws-charlie", "sidebar-ws-delta", "sidebar-review-Q-1", "sidebar-review-Q-2"]
        );

        let settled = drawn(&m, &collapsed, &folds, t0 + fold::FOLD);
        assert_eq!(selectors(&settled), selectors(&layout(&m, &collapsed)), "then exactly the layout");
    }

    #[test]
    fn width_follows_the_shared_clamp() {
        // The default 28 columns is the component's 280pt.
        assert_eq!(width_px(28, 1200.0), 280.0);
        // Never below the 24-column minimum...
        assert_eq!(width_px(10, 1200.0), 24.0 * COLUMN_PX);
        // ...and never past half the window.
        assert_eq!(width_px(100, 900.0), 45.0 * COLUMN_PX);
        // A drag maps the pointer to columns under the same rule.
        assert_eq!(drag_width_cols(312.0, 1200.0), 30);
        assert_eq!(drag_width_cols(50.0, 1200.0), 24);
        assert_eq!(drag_width_cols(1000.0, 1200.0), 60);
    }

    #[test]
    fn the_traffic_lights_center_where_figma_draws_them() {
        // macOS's 14pt buttons at (21, 21): the close button's circle centers
        // at (28, 28), as far from the left edge as from the top, on the
        // middle of the 48pt row under the title bar's 4pt.
        assert_eq!(traffic_light_position(), gpui::point(px(21.0), px(21.0)));
        assert_eq!((TITLEBAR_H, TITLEBAR_ROW_H, TITLEBAR_CENTER_Y), (52.0, 48.0, 28.0));
        if crate::keys::MAC {
            assert_eq!(TRAFFIC_LIGHTS_RIGHT, 81.0);
            assert_eq!(BESIDE_TRAFFIC_LIGHTS, 93.0, "Figma's 12pt gap past the zoom button");
        } else {
            assert_eq!(TRAFFIC_LIGHTS_RIGHT, 0.0, "no window buttons on the left off macOS");
            assert_eq!(BESIDE_TRAFFIC_LIGHTS, 12.0, "the same 12pt gap, from the edge");
        }
    }

    #[test]
    fn the_layout_keeps_the_shared_section_order() {
        let mut m = model();
        m.workspaces.push(ws("echo", "box", Some("T-3"), WorkspaceBadge::Working));
        let entries = layout(&m, &BTreeSet::new());
        let names = selectors(&entries);
        let at = |s: &str| names.iter().position(|n| n == s).unwrap_or_else(|| panic!("{s}"));
        assert!(at("sidebar-nav-Changelog") < at("sidebar-section-Workspaces"));
        assert!(at("sidebar-section-Workspaces") < at("sidebar-machine-hub"));
        assert!(at("sidebar-ws-echo") < at("sidebar-section-Ready for Review"));
        assert!(at("sidebar-section-Ready for Review") < at("sidebar-review-R-1"));
        assert!(at("sidebar-review-R-1") < at("sidebar-section-Queued for Review"));
        assert!(at("sidebar-section-Queued for Review") < at("sidebar-review-Q-2"));
        // Row for row the shared model's (the TUI's) order.
        let shared: Vec<String> = m.rows().iter().map(row_selector).collect();
        assert_eq!(names, shared);
        let heads: Vec<Section> = entries.iter().filter_map(|e| e.head.as_ref().map(|h| h.section)).collect();
        assert_eq!(heads, Section::ORDER);
    }

    #[test]
    fn working_workspaces_then_reviews_are_numbered() {
        let entries = layout(&model(), &BTreeSet::new());
        let numbered: Vec<(String, u8)> = entries
            .iter()
            .filter_map(|e| e.shortcut.map(|n| (row_selector(&e.row), n)))
            .collect();
        assert_eq!(
            numbered,
            [
                ("sidebar-ws-alpha".to_string(), 1),
                ("sidebar-ws-charlie".to_string(), 2),
                ("sidebar-review-R-1".to_string(), 3),
                ("sidebar-review-Q-1".to_string(), 4),
                ("sidebar-review-Q-2".to_string(), 5),
            ],
            "idle workspaces take no chord"
        );
    }

    #[test]
    fn only_nine_rows_are_numbered() {
        let mut m = model();
        m.reviews = (0..12).map(|i| review(&format!("Q-{i}"), ReviewState::Pending, None)).collect();
        let entries = layout(&m, &BTreeSet::new());
        let numbers: Vec<u8> = entries.iter().filter_map(|e| e.shortcut).collect();
        assert_eq!(numbers, (1..=9).collect::<Vec<_>>());
    }

    #[test]
    fn headers_count_their_reviews_and_a_collapsed_section_hides_its_rows() {
        let m = model();
        let open = layout(&m, &BTreeSet::new());
        let head = |entries: &[Entry], s: Section| {
            entries.iter().find_map(|e| e.head.clone().filter(|h| h.section == s)).unwrap()
        };
        assert_eq!(head(&open, Section::Ready).count, Some(1));
        assert_eq!(head(&open, Section::Queued).count, Some(2));
        assert_eq!(head(&open, Section::Workspaces).count, None, "the component draws no count");
        assert!(!head(&open, Section::Queued).collapsed);

        let folded = layout(&m, &BTreeSet::from([Section::Queued, Section::Workspaces]));
        let names = selectors(&folded);
        assert!(head(&folded, Section::Queued).collapsed);
        assert_eq!(head(&folded, Section::Queued).count, Some(2), "the count stays");
        assert!(names.contains(&"sidebar-section-Queued for Review".into()));
        assert!(!names.contains(&"sidebar-review-Q-1".into()));
        assert!(!names.contains(&"sidebar-ws-alpha".into()));
        assert!(names.contains(&"sidebar-review-R-1".into()), "Ready stays open");
        // A chord keeps its row while its section is collapsed.
        assert_eq!(
            folded.iter().find(|e| row_selector(&e.row) == "sidebar-review-R-1").unwrap().shortcut,
            Some(3)
        );
    }

    #[test]
    fn the_selection_key_walks_the_laid_out_rows() {
        let entries = layout(&model(), &BTreeSet::new());
        // Selectable: 4 nav, the four workspaces, then R-1, Q-1, Q-2.
        assert_eq!(selected_key(&entries, 0).as_deref(), Some("sidebar-nav-Orchestrator"));
        assert_eq!(selected_key(&entries, 2).as_deref(), Some("sidebar-nav-Documentation"));
        assert_eq!(selected_key(&entries, 4).as_deref(), Some("sidebar-ws-alpha"));
        assert_eq!(selected_key(&entries, 8).as_deref(), Some("sidebar-review-R-1"));
        assert_eq!(selected_key(&entries, 10).as_deref(), Some("sidebar-review-Q-2"));
        assert_eq!(selected_key(&entries, 99), None);
    }

    #[test]
    fn sections_save_by_key() {
        for s in Section::ORDER {
            assert_eq!(Section::from_key(s.key()), Some(s));
        }
        assert_eq!(Section::from_key("nope"), None);
        assert_eq!(Section::Ready.label(), "Ready for review");
        assert_eq!(Section::Queued.label(), "Queued for review");
    }

    #[test]
    fn the_shared_nav_ends_on_changelog_with_activity_off_it() {
        let shared = shelbi_app::view::default_nav_items();
        assert!(shared.iter().any(|n| n.view == View::Changelog && n.label == "Changelog"));
        assert!(!shared.iter().any(|n| n.view == View::Activity), "Activity is palette-only");
        assert!(!shared.iter().any(|n| n.view == View::Jobs), "Jobs is palette-only");
        assert!(!shared.iter().any(|n| n.view == View::Reminders), "Reminders is palette-only");
    }

    #[test]
    fn footer_status_shows_the_orchestrator_failure_in_red() {
        let t = theme();
        let mut model = SidebarModel::skeleton("demo");
        assert_eq!(footer_status(&model, &t), None, "no status, no row");
        model.status_line = "Indexing".into();
        assert_eq!(footer_status(&model, &t), Some(("Indexing".into(), t.warning)));
        // The supervisor's failure takes the row, in the TUI's words.
        model.orchestrator_status = Some("supervisor gave up: spawn refused".into());
        assert_eq!(
            footer_status(&model, &t),
            Some(("Orchestrator: supervisor gave up: spawn refused".into(), t.error))
        );
    }

    #[test]
    fn row_text_follows_the_component() {
        let m = model();
        let row = |name: &str| {
            m.rows().into_iter().find(|r| row_selector(r) == name).unwrap()
        };
        let alpha = row_text(&row("sidebar-ws-alpha"), &m);
        assert_eq!(alpha.label, "alpha");
        assert_eq!(alpha.right.as_deref(), Some("Developer"));
        assert_eq!(row_text(&row("sidebar-ws-bravo"), &m).right.as_deref(), Some("Idle"));

        let served = row_text(&row("sidebar-review-R-1"), &m);
        assert_eq!(served.label, "Task R-1");
        assert_eq!(served.number.as_deref(), Some("#401"));
        assert_eq!(served.branch.as_deref(), Some("jlong/R-1"));
        assert_eq!(served.right, None, "the serving location is the Review view's");
        assert_eq!(row_text(&row("sidebar-review-Q-2"), &m).number, None, "no tracker number");

        assert_eq!(
            row_text(&row("sidebar-section-Ready for Review"), &m).label,
            "Ready for review"
        );
        assert_eq!(row_text(&row("sidebar-nav-Changelog"), &m).label, "Changelog");

        let collapsed = SidebarRow::MachineGroup {
            name: "devbox".into(),
            collapsed: true,
            total: 2,
            active: 1,
        };
        let text = row_text(&collapsed, &m);
        assert_eq!(text.label, "devbox");
        assert_eq!(text.right.as_deref(), Some("(2, 1 active)"));

        let loading = SidebarRow::Workspace {
            name: "w".into(),
            badge: WorkspaceBadge::Loading,
            right_label: String::new(),
            indent: false,
        };
        assert_eq!(row_text(&loading, &m).right, None, "a row not read yet says nothing");
        assert_eq!(row_text(&SidebarRow::Loading, &m).label, "Loading…");
        assert_eq!(
            row_text(&SidebarRow::ConfigError("bad yaml".into()), &m).label,
            "! bad yaml"
        );
    }

    /// A waiting row's tooltip names the job it waits on; a row with nothing
    /// more to say than its glyph has none.
    #[test]
    fn a_waiting_rows_tooltip_names_its_job() {
        let mut waiting = ws("bravo", "hub", Some("t-1"), WorkspaceBadge::Waiting);
        waiting.waiting_on = Some("job j372 · bravo desktop checks".into());
        let model = SidebarModel {
            workspaces: vec![
                ws("alpha", "hub", Some("t-2"), WorkspaceBadge::AwaitingInput),
                waiting,
                ws("charlie", "hub", Some("t-3"), WorkspaceBadge::Waiting),
            ],
            ..SidebarModel::default()
        };
        assert_eq!(
            workspace_tooltip(&model, "bravo").as_deref(),
            Some("Waiting on job j372 · bravo desktop checks")
        );
        assert_eq!(workspace_tooltip(&model, "alpha"), None);
        // Waiting on its runner's own background work: nothing to name.
        assert_eq!(workspace_tooltip(&model, "charlie"), None);
        assert_eq!(workspace_tooltip(&model, "nobody"), None);
    }

    /// A row stopped at its weekly limit shows the limit and its reset in
    /// place of the agent, and says it in full, with the reset's timezone,
    /// as its tooltip.
    #[test]
    fn a_limit_reached_rows_label_and_tooltip_name_the_limit() {
        let mut limited = ws("alpha", "hub", Some("t-1"), WorkspaceBadge::LimitReached);
        limited.pause_reason = Some("Weekly limit · resumes 11pm".into());
        limited.pause_detail =
            Some("Stopped at its weekly limit. Continues automatically at 11pm (America/New_York).".into());
        let model = SidebarModel { workspaces: vec![limited], ..SidebarModel::default() };
        let row = model
            .rows()
            .into_iter()
            .find(|r| matches!(r, SidebarRow::Workspace { .. }))
            .unwrap();
        assert_eq!(row_text(&row, &model).right.as_deref(), Some("Weekly limit · resumes 11pm"));
        assert_eq!(
            workspace_tooltip(&model, "alpha").as_deref(),
            Some("Stopped at its weekly limit. Continues automatically at 11pm (America/New_York).")
        );
    }

    #[test]
    fn the_state_glyphs_are_the_components() {
        let t = theme();
        assert_eq!(
            workspace_glyph(WorkspaceBadge::Working, &t),
            StateGlyph::Drawn(glyphs::PLAY, t.icon_green)
        );
        assert_eq!(
            workspace_glyph(WorkspaceBadge::AwaitingInput, &t),
            StateGlyph::Question(t.icon_yellow)
        );
        assert_eq!(
            workspace_glyph(WorkspaceBadge::Waiting, &t),
            StateGlyph::Waiting(t.icon_cyan)
        );
        assert!(matches!(
            workspace_glyph(WorkspaceBadge::Idle, &t),
            StateGlyph::Drawn(g, _) if g == glyphs::DOT
        ));
        assert_eq!(
            review_glyph(ReviewState::Serving, &t),
            StateGlyph::Drawn(glyphs::CHECK, t.icon_cyan)
        );
        assert!(matches!(
            review_glyph(ReviewState::Pending, &t),
            StateGlyph::Drawn(g, _) if g == glyphs::DOT
        ));
        // A runner stopped at a usage limit: the Heroicons raised hand.
        assert_eq!(
            workspace_glyph(WorkspaceBadge::LimitReached, &t),
            StateGlyph::Drawn(glyphs::HAND_RAISED, t.icon_yellow)
        );
        // States the component doesn't draw keep the shared glyph.
        assert!(matches!(
            workspace_glyph(WorkspaceBadge::AwaitingPermission, &t),
            StateGlyph::Text(g, _) if g == "⚠"
        ));
    }

    #[test]
    fn nav_icons_are_heroicons() {
        assert_eq!(nav_icon(&View::Session("orch".into())), icons::CHAT_BUBBLE_OVAL_LEFT_ELLIPSIS);
        assert_eq!(nav_icon(&View::Issues), icons::RECTANGLE_STACK);
        assert_eq!(nav_icon(&View::Changelog), icons::ROCKET_LAUNCH);
        assert_eq!(nav_icon(&View::Docs), icons::BOOK_OPEN);
        assert_eq!(nav_icon(&View::Activity), icons::BOLT);
        assert_eq!(nav_icon(&View::Jobs), icons::QUEUE_LIST);
        assert_eq!(nav_icon(&View::Reminders), icons::CLOCK);
        // Jobs' drawing is its own: no other view shares it.
        let others = [View::Session("orch".into()), View::Issues, View::Changelog, View::Activity, View::Machines, View::Reminders];
        assert!(others.iter().all(|v| nav_icon(v) != nav_icon(&View::Jobs)));
    }
}

/// The sidebar rendered in a gpui test window from fixture models.
#[cfg(test)]
mod render_tests {
    use super::*;
    use gpui::{Modifiers, TestAppContext, VisualTestContext};
    use shelbi_app::view::{ReviewRow, WorkspaceRow};

    /// A window that draws only the sidebar, recording what it asks for.
    struct Fixture {
        model: SidebarModel,
        collapsed: BTreeSet<Section>,
        selection: usize,
        link: Option<DaemonLink>,
        events: Vec<SidebarEvent>,
        /// The sidebar's width in points (280, the default's).
        width: f32,
    }

    impl SidebarHost for Fixture {
        fn sidebar_event(&mut self, event: SidebarEvent, _: &mut Window, _: &mut Context<Self>) {
            self.events.push(event);
        }
    }

    impl Render for Fixture {
        fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let theme = Theme::resolve(
                shelbi_state::ThemePreference::Dark,
                gpui::WindowAppearance::Dark,
            );
            let collapsed = self.collapsed.clone();
            render(
                SidebarProps {
                    model: &self.model,
                    project: "demo",
                    rename: None,
                    tab_menu_anchor: &Anchor::default(),
                    decisions: &ReviewDecisions::default(),
                    collapsed: &collapsed,
                    folds: &SidebarFolds::default(),
                    now: Instant::now(),
                    selection: Some(self.selection),
                    link: self.link,
                    width: self.width,
                    scroll: gpui::ScrollHandle::new(),
                    track: motion::SlideTrack::shared(),
                    chip: None,
                    palette_chord: "⌃P",
                },
                &theme,
                cx,
            )
        }
    }

    fn ws(name: &str, machine: &str, task: Option<&str>, badge: WorkspaceBadge) -> WorkspaceRow {
        WorkspaceRow {
            name: name.into(),
            machine: machine.into(),
            is_remote: false,
            current_task: task.map(str::to_string),
            agent: task.map(|_| "developer".into()),
            badge,
            pause_reason: None,
            pause_detail: None,
            waiting_on: None,
        }
    }

    fn fixture_model() -> SidebarModel {
        let mut model = SidebarModel::skeleton("Demo");
        model.board_loading = false;
        // Documentation on (Settings ▸ Navigation), as the nav was before
        // the setting.
        model.nav = shelbi_app::view::nav_items(&[
            shelbi_core::NavView::Orchestrator,
            shelbi_core::NavView::Issues,
            shelbi_core::NavView::Docs,
            shelbi_core::NavView::Changelog,
        ]);
        model.workspaces = vec![
            ws("alpha", "hub", Some("T-1"), WorkspaceBadge::Working),
            ws("bravo", "hub", None, WorkspaceBadge::Idle),
            ws("delta", "devbox", None, WorkspaceBadge::Idle),
        ];
        model.reviews = vec![ReviewRow {
            task_id: "T-9".into(),
            title: "Ship it".into(),
            branch: "jlong/T-9".into(),
            location: Some("hub:review".into()),
            workspace: Some("review".into()),
            state: ReviewState::Serving,
            number: Some(401),
            pr: None,
            review_path: None,
            result: None,
        }];
        model.zen_mode = ZenModeState::On;
        model.unread_errors = 2;
        model.daemon_version_line = Some("daemon 0.10.0 · cli 0.10.0".into());
        model
    }

    fn open(
        cx: &mut TestAppContext,
        model: SidebarModel,
        selection: usize,
        link: Option<DaemonLink>,
    ) -> (gpui::Entity<Fixture>, VisualTestContext) {
        open_collapsed(cx, model, BTreeSet::new(), selection, link)
    }

    fn open_collapsed(
        cx: &mut TestAppContext,
        model: SidebarModel,
        collapsed: BTreeSet<Section>,
        selection: usize,
        link: Option<DaemonLink>,
    ) -> (gpui::Entity<Fixture>, VisualTestContext) {
        let window = cx.update(|cx| {
            cx.open_window(Default::default(), |_, cx| {
                cx.new(|_| Fixture {
                    model,
                    collapsed,
                    selection,
                    link,
                    events: Vec::new(),
                    width: 280.0,
                })
            })
            .unwrap()
        });
        let mut vcx = VisualTestContext::from_window(window.into(), cx);
        let root = window.root(&mut vcx).unwrap();
        vcx.run_until_parked();
        (root, vcx)
    }

    /// The fixture with Jobs & Reminders in the nav (last), `running` jobs.
    fn jobs_model(running: usize) -> SidebarModel {
        let mut model = fixture_model();
        model.nav = shelbi_app::view::nav_items(&[
            shelbi_core::NavView::Orchestrator,
            shelbi_core::NavView::Issues,
            shelbi_core::NavView::Changelog,
            shelbi_core::NavView::JobsReminders,
        ]);
        model.active_jobs = running;
        model
    }

    const JOBS_ROW: &str = "sidebar-nav-Jobs & Reminders";
    const JOBS_COUNT: &str = "sidebar-nav-count-Jobs & Reminders";

    /// Jobs & Reminders carries the section headers' count badge while jobs
    /// run (one, several) at its right edge, and none at all with none; a job
    /// finishing changes it on the next model, the last one takes it away.
    #[gpui::test]
    fn jobs_and_reminders_shows_its_running_jobs_in_the_count_badge(cx: &mut TestAppContext) {
        let (_, mut vcx) = open(cx, jobs_model(0), 0, None);
        assert!(vcx.debug_bounds(JOBS_ROW).is_some());
        assert!(vcx.debug_bounds(JOBS_COUNT).is_none(), "no jobs: no badge");

        let (fixture, mut vcx) = open(cx, jobs_model(1), 0, None);
        let row = vcx.debug_bounds(JOBS_ROW).unwrap();
        let one = vcx.debug_bounds(JOBS_COUNT).expect("one job: the badge");
        assert_eq!((row.right() - one.right()).as_f32(), 12.0, "at the row's right, 12pt in");
        assert_eq!(one.size.height.as_f32(), 16.0, "the section badge's size");
        assert!(row.top() < one.top() && one.bottom() < row.bottom());
        for other in ["sidebar-nav-count-Orchestrator", "sidebar-nav-count-Issues", "sidebar-nav-count-Changelog"] {
            assert!(vcx.debug_bounds(other).is_none(), "{other}: no count");
        }

        let set = |vcx: &mut VisualTestContext, running: usize| {
            fixture.update(vcx, |f, cx| {
                f.model.active_jobs = running;
                cx.notify();
            });
            vcx.run_until_parked();
        };
        set(&mut vcx, 3);
        assert!(vcx.debug_bounds(JOBS_COUNT).is_some(), "several: the badge");
        // A job finishes: one fewer, still shown.
        set(&mut vcx, 2);
        assert!(vcx.debug_bounds(JOBS_COUNT).is_some());
        // The last one finishes: gone, nothing in its place.
        set(&mut vcx, 0);
        assert!(vcx.debug_bounds(JOBS_COUNT).is_none(), "no 0, no empty badge");
    }

    /// At the narrowest sidebar, and selected, the badge keeps its size
    /// inside the row: the label is what gives way.
    #[gpui::test]
    fn the_count_survives_the_narrowest_sidebar_and_the_selection(cx: &mut TestAppContext) {
        let (fixture, mut vcx) = open(cx, jobs_model(12), 3, None);
        fixture.update(&mut vcx, |f, cx| {
            f.width = f32::from(shelbi_app::nav::SIDEBAR_MIN_COLS) * COLUMN_PX;
            cx.notify();
        });
        vcx.run_until_parked();
        assert!(vcx.debug_bounds("sidebar-selection").is_some());
        let row = vcx.debug_bounds(JOBS_ROW).unwrap();
        let badge = vcx.debug_bounds(JOBS_COUNT).expect("the badge");
        assert!(row.size.width.as_f32() < 240.0, "narrow: {row:?}");
        assert_eq!((row.right() - badge.right()).as_f32(), 12.0, "still at the right edge");
        assert!(badge.size.width.as_f32() >= 16.0);
        assert!(badge.left() > row.left() + px(8.0 + 20.0 + 6.0), "past the icon, the label between");
        assert_eq!(
            shelbi_app::view::nav_accessible_label("Jobs & Reminders", Some(12)),
            "Jobs & Reminders, 12 running jobs",
            "what the row's accessible name says"
        );
    }

    #[gpui::test]
    fn renders_every_row_of_the_model(cx: &mut TestAppContext) {
        let (_, mut cx) = open(cx, fixture_model(), 0, Some(DaemonLink::Live));
        for selector in [
            "sidebar-nav-Orchestrator",
            "sidebar-nav-Issues",
            "sidebar-nav-Changelog",
            "sidebar-section-Workspaces",
            "sidebar-machine-hub",
            "sidebar-machine-devbox",
            "sidebar-ws-alpha",
            "sidebar-ws-bravo",
            "sidebar-ws-delta",
            "sidebar-section-Ready for Review",
            "sidebar-review-T-9",
            "sidebar-zen",
            "sidebar-zen-band",
            "sidebar-errors",
            "sidebar-settings",
            "sidebar-header",
            "sidebar-header-title",
            "sidebar-header-name",
            "sidebar-search",
            "sidebar-toggle",
        ] {
            assert!(cx.debug_bounds(selector).is_some(), "{selector} is drawn");
        }
        // Nothing the model doesn't have: no queued section, no polling
        // indicator while live, no machines nav row, and a matching version
        // stays in the Settings tooltip.
        for absent in [
            "sidebar-section-Queued for Review",
            "sidebar-polling",
            "sidebar-loading",
            "sidebar-nav-Machines",
            "sidebar-version",
            // The tab bar holds the projects now: no switcher, no old
            // collapse button.
            "sidebar-collapse",
            "sidebar-project-title",
            "sidebar-remote-host",
        ] {
            assert!(cx.debug_bounds(absent).is_none(), "{absent} is not drawn");
        }

        // Rows stack in the component's order.
        let y = |cx: &mut VisualTestContext, s: &'static str| cx.debug_bounds(s).unwrap().top();
        let order = [
            "sidebar-header",
            "sidebar-nav-Orchestrator",
            "sidebar-nav-Changelog",
            "sidebar-section-Workspaces",
            "sidebar-machine-hub",
            "sidebar-ws-alpha",
            "sidebar-ws-bravo",
            "sidebar-machine-devbox",
            "sidebar-ws-delta",
            "sidebar-section-Ready for Review",
            "sidebar-review-T-9",
            "sidebar-settings",
            "sidebar-zen",
        ];
        for pair in order.windows(2) {
            assert!(y(&mut cx, pair[0]) < y(&mut cx, pair[1]), "{} above {}", pair[0], pair[1]);
        }
    }

    #[gpui::test]
    fn the_component_geometry(cx: &mut TestAppContext) {
        let (_, mut cx) = open(cx, fixture_model(), 0, None);
        let b = |cx: &mut VisualTestContext, s: &'static str| cx.debug_bounds(s).unwrap();
        // The header row (2196:6837): 58pt, the project's name 8pt + 8pt
        // in, then Search and Toggle sidebar, 32pt with 20pt icons, 4pt
        // apart, 8pt off the right edge.
        let header = b(&mut cx, "sidebar-header");
        assert_eq!((header.top().as_f32(), header.size.height.as_f32()), (0.0, 58.0));
        let title = b(&mut cx, "sidebar-header-title");
        assert_eq!((title.left().as_f32(), title.top().as_f32(), title.size.height.as_f32()), (8.0, 15.0, 28.0));
        let name = b(&mut cx, "sidebar-header-name");
        assert_eq!((name.left().as_f32(), name.size.height.as_f32()), (16.0, 24.0), "8pt in, Large's 24pt line");
        let search = b(&mut cx, "sidebar-search");
        assert_eq!((search.left().as_f32(), search.top().as_f32()), (204.0, 13.0));
        assert_eq!(search.size, gpui::size(px(32.0), px(32.0)));
        let toggle = b(&mut cx, "sidebar-toggle");
        assert_eq!((toggle.left().as_f32(), toggle.top().as_f32()), (240.0, 13.0));
        assert_eq!(toggle.size, gpui::size(px(32.0), px(32.0)));
        // The nav: right under the header, 8pt in its block, 8pt in, 34pt
        // items, 4pt apart (2164:21 at y 58).
        let orch = b(&mut cx, "sidebar-nav-Orchestrator");
        let issues = b(&mut cx, "sidebar-nav-Issues");
        assert_eq!(orch.top().as_f32(), 66.0);
        assert_eq!(orch.left().as_f32(), 8.0);
        assert_eq!(orch.size.width.as_f32(), 264.0);
        assert_eq!(orch.size.height.as_f32(), 34.0);
        assert_eq!((issues.top() - orch.bottom()).as_f32(), 4.0);
        // A two-line review row: 42pt; a workspace row: 26pt.
        assert_eq!(b(&mut cx, "sidebar-review-T-9").size.height.as_f32(), 42.0);
        assert_eq!(b(&mut cx, "sidebar-ws-bravo").size.height.as_f32(), 26.0);
        // The Zen pill: full width inside 8pt, 24pt tall, 8pt under the
        // footer's buttons and 8pt off the foot.
        let zen = b(&mut cx, "sidebar-zen");
        assert_eq!(zen.left().as_f32(), 8.0);
        assert_eq!(zen.size.width.as_f32(), 264.0);
        assert_eq!(zen.size.height.as_f32(), 24.0);
        let sidebar = b(&mut cx, "sidebar");
        assert_eq!((sidebar.bottom() - zen.bottom()).as_f32(), 8.0);
        let settings = b(&mut cx, "sidebar-settings");
        assert_eq!((zen.top() - settings.bottom()).as_f32(), 8.0);
    }

    #[gpui::test]
    fn a_machine_rows_chevron_follows_its_name(cx: &mut TestAppContext) {
        // A collapsed group, so it shows its count.
        let mut model = fixture_model();
        model.collapsed_machines.insert("devbox".into());
        let (_, mut cx) = open(cx, model, 0, None);
        let b = |cx: &mut VisualTestContext, s: &'static str| cx.debug_bounds(s).unwrap_or_else(|| panic!("{s}"));
        let row = b(&mut cx, "sidebar-machine-devbox");
        let name = b(&mut cx, "sidebar-machine-name-devbox");
        let chevron = b(&mut cx, "sidebar-machine-chevron-devbox");
        let count = b(&mut cx, "sidebar-machine-count-devbox");
        assert_eq!((name.left() - row.left()).as_f32(), 8.0, "the name leads the row");
        assert_eq!((chevron.left() - name.right()).as_f32(), 4.0, "the chevron 4pt past the name");
        assert_eq!(chevron.size.width.as_f32(), 12.0);
        assert_eq!((row.right() - count.right()).as_f32(), 8.0, "the count at the far right");
        assert!(chevron.right() < count.left());
    }

    #[gpui::test]
    fn a_machines_rows_share_one_frame(cx: &mut TestAppContext) {
        // The section title and each machine's name start 16pt in (the
        // block's 8pt plus their own 8pt), the workspaces' status glyphs 20pt
        // (their rows' 12pt), and every row spans the same width.
        let (_, mut cx) = open(cx, fixture_model(), 0, None);
        let b = |cx: &mut VisualTestContext, s: &'static str| cx.debug_bounds(s).unwrap_or_else(|| panic!("{s}"));
        for name in ["sidebar-machine-name-hub", "sidebar-machine-name-devbox"] {
            assert_eq!(b(&mut cx, name).left().as_f32(), 16.0, "{name}");
        }
        for glyph in ["sidebar-ws-glyph-alpha", "sidebar-ws-glyph-bravo", "sidebar-ws-glyph-delta"] {
            assert_eq!(b(&mut cx, glyph).left().as_f32(), 20.0, "{glyph}");
        }
        assert_eq!(b(&mut cx, "sidebar-section-label-workspaces").left().as_f32(), 16.0);
        let machine = b(&mut cx, "sidebar-machine-hub");
        for row in ["sidebar-ws-alpha", "sidebar-ws-bravo", "sidebar-ws-delta"] {
            let row = b(&mut cx, row);
            assert_eq!(row.left(), machine.left(), "the hover fill starts at the row's edge");
            assert_eq!(row.size.width, machine.size.width, "and spans the full width");
        }
    }

    /// The Default frame's insets (2164:4), the same with one machine and
    /// with several: rows 8pt from each edge, what they hold 8 and 12pt in on
    /// a nav item and 12pt on each side of a workspace or review row.
    #[gpui::test]
    fn rows_clear_their_round_ends_with_one_machine_or_several(cx: &mut TestAppContext) {
        for several in [false, true] {
            let mut model = fixture_model();
            if !several {
                model.workspaces.retain(|w| w.machine == "hub");
            }
            let (_, mut cx) = open(cx, model, 0, None);
            assert_eq!(cx.debug_bounds("sidebar-machine-hub").is_some(), several);
            let mut b = |s: &'static str| cx.debug_bounds(s).unwrap_or_else(|| panic!("{s}"));
            for row in ["sidebar-nav-Orchestrator", "sidebar-nav-Issues", "sidebar-ws-alpha", "sidebar-review-T-9"] {
                let row = b(row);
                assert_eq!((row.left().as_f32(), row.right().as_f32()), (8.0, 272.0), "{row:?}");
            }
            // One left edge for the name, the icons and the labels.
            for lead in [
                "sidebar-header-name",
                "nav-item-icon-Orchestrator",
                "nav-item-icon-Issues",
                "sidebar-section-label-workspaces",
                "sidebar-section-label-ready",
            ] {
                assert_eq!(b(lead).left().as_f32(), 16.0, "{lead}, several: {several}");
            }
            for glyph in ["sidebar-ws-glyph-alpha", "sidebar-ws-glyph-bravo", "sidebar-review-glyph-T-9"] {
                assert_eq!(b(glyph).left().as_f32(), 20.0, "{glyph}");
            }
            for hotkey in ["nav-item-end-Orchestrator", "sidebar-ws-alpha-hotkey", "sidebar-review-T-9-hotkey"] {
                assert_eq!(b(hotkey).right().as_f32(), 260.0, "{hotkey}");
            }
        }
    }

    /// The list's messages start where the section labels do.
    #[gpui::test]
    fn messages_line_up_with_the_section_labels(cx: &mut TestAppContext) {
        let (_, mut loading) = open(cx, SidebarModel::skeleton("Demo"), 0, None);
        assert!(loading.debug_bounds("sidebar-loading").is_some());
        assert_eq!(loading.debug_bounds("sidebar-message").unwrap().left().as_f32(), 16.0);
        let mut model = fixture_model();
        model.config_error = Some("workflows.yaml: line 3".into());
        let (_, mut error) = open(cx, model, 0, None);
        assert!(error.debug_bounds("sidebar-config-error").is_some());
        assert_eq!(error.debug_bounds("sidebar-message").unwrap().left().as_f32(), 16.0);
    }

    /// At the narrowest sidebar long names give way: the hotkeys stay whole
    /// at the rows' right inset, and no name or label reaches them.
    #[gpui::test]
    fn long_names_stop_short_of_the_hotkeys_at_the_narrowest_sidebar(cx: &mut TestAppContext) {
        let long = "integration-tests-for-every-runner";
        let mut model = fixture_model();
        model.workspaces[0].name = long.into();
        model.reviews[0].title = "A review with a title far too long for the sidebar".into();
        let (fixture, mut cx) = open(cx, model, 0, None);
        let width = f32::from(shelbi_app::nav::SIDEBAR_MIN_COLS) * COLUMN_PX;
        fixture.update(&mut cx, |f, cx| {
            f.width = width;
            cx.notify();
        });
        cx.run_until_parked();
        let mut b = |s: &'static str| cx.debug_bounds(s).unwrap_or_else(|| panic!("{s}"));
        let hotkey = b("sidebar-ws-integration-tests-for-every-runner-hotkey");
        assert!(hotkey.size.width > px(0.0));
        assert_eq!(hotkey.right().as_f32(), width - 20.0);
        let name = b("sidebar-ws-name-integration-tests-for-every-runner");
        let label = b("sidebar-ws-right-integration-tests-for-every-runner");
        assert!(name.right() <= label.left() && label.right() <= hotkey.left(), "{name:?} {label:?} {hotkey:?}");
        let review = b("sidebar-review-T-9-hotkey");
        assert_eq!(review.right().as_f32(), width - 20.0);
        assert_eq!(b("nav-item-end-Orchestrator").right().as_f32(), width - 20.0);
    }

    /// At the default sidebar width a long right label (the weekly limit's,
    /// a runner's pause reason) takes only the room the name leaves: every
    /// name keeps the width it has beside a short label, and its label
    /// starts past it.
    #[gpui::test]
    fn a_long_right_label_never_squeezes_the_name(cx: &mut TestAppContext) {
        let names = ["alpha", "integration-tests"];
        let short = SidebarModel {
            workspaces: names.iter().map(|n| ws(n, "hub", Some("t-1"), WorkspaceBadge::Working)).collect(),
            ..SidebarModel::default()
        };
        let mut long = short.clone();
        long.workspaces[0].badge = WorkspaceBadge::LimitReached;
        long.workspaces[0].pause_reason = Some("Weekly limit · resumes 11pm".into());
        long.workspaces[1].badge = WorkspaceBadge::Paused;
        long.workspaces[1].pause_reason = Some("Unexpected provider state from the runner".into());
        let width = |model: SidebarModel, cx: &mut TestAppContext| {
            let (_, mut cx) = open(cx, model, 0, None);
            names.map(|n| {
                // `debug_bounds` takes a `'static` selector.
                let leak = |s: String| -> &'static str { Box::leak(s.into_boxed_str()) };
                let name = cx.debug_bounds(leak(format!("sidebar-ws-name-{n}"))).unwrap();
                let right = cx.debug_bounds(leak(format!("sidebar-ws-right-{n}"))).unwrap();
                assert!(right.left() > name.right(), "{n}: label {right:?} past name {name:?}");
                name.size.width
            })
        };
        assert_eq!(width(long, cx), width(short, cx), "no name gives up room to its label");
    }

    #[gpui::test]
    fn the_selection_marks_the_selected_row(cx: &mut TestAppContext) {
        // Selectable rows: 4 nav, hub, alpha, bravo, devbox, delta, T-9.
        let (_, mut cx) = open(cx, fixture_model(), 5, None);
        let marker = cx.debug_bounds("sidebar-selection").expect("a selection");
        let row = cx.debug_bounds("sidebar-ws-alpha").unwrap();
        assert!(row.contains(&marker.origin), "the marker sits in alpha's row");
    }

    /// The Zen pill on gets stronger under the pointer and stronger again
    /// pressed, in every palette: Shelbi's own fills, and an Omarchy theme's
    /// Success button's. Off, it is the neutral button.
    #[test]
    fn the_zen_pill_strengthens_under_the_pointer_and_pressed() {
        use crate::theme::{hsla, omarchy, palette::Rgba};
        use gpui::WindowAppearance;
        use shelbi_app::theme::catalog::PALETTES;
        use shelbi_app::theme::ThemePreference;

        let own = |p| Theme::resolve(p, WindowAppearance::Dark);
        let (dark, light) = (own(ThemePreference::Dark), own(ThemePreference::Light));
        assert_eq!(zen_fills(true, &dark), [0x5ac35159, 0x5ac35173, 0x5ac35191].map(|c| hsla(Rgba::hexa(c))));
        assert_eq!(zen_fills(true, &light), [0x5ac3511f, 0x5ac35138, 0x5ac35152].map(|c| hsla(Rgba::hexa(c))));
        for theme in [&dark, &light] {
            assert_eq!(zen_fills(false, theme), [theme.background, theme.background_hover, theme.background_active]);
            let [rest, hover, pressed] = zen_fills(true, theme);
            assert!(rest.a < hover.a && hover.a < pressed.a);
        }
        for theme in PALETTES {
            let p = omarchy::catalog_theme(theme).palette;
            assert_eq!(
                [p.zen, p.zen_hover, p.zen_active],
                [p.success_fill, p.success_fill_hover, p.success_fill_active],
                "{}",
                theme.id
            );
            assert!(p.zen.a < p.zen_hover.a && p.zen_hover.a < p.zen_active.a, "{}", theme.id);
        }
    }

    #[gpui::test]
    fn a_skeleton_shows_loading_and_polling_shows_the_indicator(cx: &mut TestAppContext) {
        let (_, mut cx) = open(
            cx,
            SidebarModel::skeleton("cold"),
            0,
            Some(DaemonLink::Polling),
        );
        assert!(cx.debug_bounds("sidebar-loading").is_some());
        assert!(cx.debug_bounds("sidebar-polling").is_some());
        assert!(cx.debug_bounds("sidebar-section-Workspaces").is_none());
        assert!(cx.debug_bounds("sidebar-zen").is_some(), "the pill always shows");
        assert!(cx.debug_bounds("sidebar-zen-band").is_none(), "zen is off");
        assert!(cx.debug_bounds("sidebar-errors").is_none(), "no unread errors");
    }

    /// While the daemon is unreachable the rows claim no state: a `—` where
    /// the state or agent was, a fainter dot, the reason on hover.
    #[test]
    fn unknown_rows_claim_no_live_state() {
        let model = fixture_model().with_statuses_unknown();
        for name in ["alpha", "bravo", "delta"] {
            let row = model.rows().into_iter().find(|r| row_selector(r) == format!("sidebar-ws-{name}")).unwrap();
            assert_eq!(row_text(&row, &model).right.as_deref(), Some("—"), "{name}");
            assert_eq!(
                workspace_tooltip(&model, name).as_deref(),
                Some(shelbi_app::daemon_link::UNKNOWN_STATUS_TIP)
            );
        }
        // One the hub can't poll says for how long.
        let mut model = fixture_model();
        let alpha = model.workspaces.iter_mut().find(|w| w.name == "alpha").unwrap();
        alpha.badge = WorkspaceBadge::Unknown;
        alpha.pause_reason = Some(shelbi_app::view::no_update_label("7m"));
        alpha.pause_detail = Some("why".into());
        let row = model.rows().into_iter().find(|r| row_selector(r) == "sidebar-ws-alpha").unwrap();
        assert_eq!(row_text(&row, &model).right.as_deref(), Some("No update 7m"));
        assert_eq!(workspace_tooltip(&model, "alpha").as_deref(), Some("why"));

        let theme = Theme::resolve(shelbi_state::ThemePreference::Dark, gpui::WindowAppearance::Dark);
        let (StateGlyph::Drawn(dot, unknown), StateGlyph::Drawn(idle_dot, idle)) = (
            workspace_glyph(WorkspaceBadge::Unknown, &theme),
            workspace_glyph(WorkspaceBadge::Idle, &theme),
        ) else {
            panic!("both draw the dot");
        };
        assert_eq!((dot.size(), idle_dot.size()), (idle_dot.size(), dot.size()));
        assert!(unknown.a < idle.a, "dimmer than idle");
    }

    #[gpui::test]
    fn polling_rows_say_why_on_hover(cx: &mut TestAppContext) {
        // The tooltip draws in the app's theme.
        cx.update(|cx| {
            cx.set_global(Theme::resolve(shelbi_state::ThemePreference::Dark, gpui::WindowAppearance::Dark))
        });
        for (link, tip) in [(Some(DaemonLink::Live), false), (Some(DaemonLink::Polling), true)] {
            let (_, mut vcx) = open(cx, fixture_model(), 0, link);
            // Idle bravo draws no tooltip while its state is live.
            let row = vcx.debug_bounds("sidebar-ws-bravo").unwrap();
            vcx.simulate_mouse_move(row.center(), None, gpui::Modifiers::none());
            vcx.executor().advance_clock(std::time::Duration::from_millis(600));
            vcx.run_until_parked();
            assert_eq!(vcx.debug_bounds("tooltip").is_some(), tip, "{link:?}");
            assert_eq!(vcx.debug_bounds("sidebar-polling").is_some(), tip);
        }
    }

    #[gpui::test]
    fn a_version_mismatch_shows_in_the_footer(cx: &mut TestAppContext) {
        let mut model = fixture_model();
        model.daemon_version_mismatch = true;
        let (_, mut cx) = open(cx, model, 0, None);
        assert!(cx.debug_bounds("sidebar-version").is_some());
    }

    #[test]
    fn board_warning_drops_the_warm_age_and_keeps_the_warnings() {
        use shelbi_state::{BoardFreshness, BoardSource, ReadPath};
        let freshness = |source, stale| BoardFreshness {
            source,
            stale,
            age_secs: Some(240),
            remaining: None,
            reset: None,
            read_path: ReadPath::Unknown,
            rules_notice: None,
        };
        let warning = |f: BoardFreshness| board_warning(f.banner());
        assert_eq!(warning(freshness(BoardSource::Index, false)), None, "warm: a timer");
        assert_eq!(warning(freshness(BoardSource::Local, false)), None);
        assert_eq!(
            warning(freshness(BoardSource::Index, true)).as_deref(),
            Some("board 4m stale")
        );
        assert_eq!(
            warning(freshness(BoardSource::CacheFallback, false)).as_deref(),
            Some("board 4m cached · no daemon")
        );
        let notice = "Rule `Private` is ignored: it names label `private`, which doesn't exist";
        let ruled = BoardFreshness {
            rules_notice: Some(notice.into()),
            ..freshness(BoardSource::Index, false)
        };
        assert_eq!(warning(ruled).as_deref(), Some(notice), "warm: only the rules notice");
        let ruled_stale = BoardFreshness {
            rules_notice: Some(notice.into()),
            ..freshness(BoardSource::Index, true)
        };
        assert_eq!(
            warning(ruled_stale),
            Some(format!("board 4m stale · {notice}"))
        );
    }

    #[gpui::test]
    fn the_footer_shows_a_stale_board_but_not_a_warm_one(app: &mut TestAppContext) {
        let mut warm = fixture_model();
        warm.board_banner = Some("board 12s".into());
        let (_, mut cx) = open(app, warm, 0, None);
        assert!(cx.debug_bounds("sidebar-version").is_none(), "no refresh timer");

        let mut stale = fixture_model();
        stale.board_banner = Some("board 4m stale · quota resets 16:03".into());
        let (_, mut cx) = open(app, stale, 0, None);
        assert!(cx.debug_bounds("sidebar-version").is_some(), "the stale board shows");
    }

    #[gpui::test]
    fn the_footer_shows_the_orchestrator_failure(app: &mut TestAppContext) {
        let (_, mut healthy) = open(app, fixture_model(), 0, None);
        assert!(healthy.debug_bounds("sidebar-status").is_none(), "healthy: no status row");

        let mut model = fixture_model();
        model.orchestrator_status = Some("supervisor gave up: spawn refused".into());
        let (_, mut cx) = open(app, model, 0, None);
        let status = cx.debug_bounds("sidebar-status").expect("the failure is drawn");
        let settings = cx.debug_bounds("sidebar-settings").unwrap();
        assert!(status.top() < settings.top(), "above the footer's buttons");
    }

    #[gpui::test]
    fn a_collapsed_section_draws_only_its_header(cx: &mut TestAppContext) {
        let (_, mut cx) = open_collapsed(
            cx,
            fixture_model(),
            BTreeSet::from([Section::Workspaces]),
            0,
            None,
        );
        assert!(cx.debug_bounds("sidebar-section-Workspaces").is_some());
        assert!(cx.debug_bounds("sidebar-ws-alpha").is_none());
        assert!(cx.debug_bounds("sidebar-machine-hub").is_none());
        assert!(cx.debug_bounds("sidebar-review-T-9").is_some());
    }

    #[gpui::test]
    fn the_header_names_the_project_and_cuts_a_long_name_short(cx: &mut TestAppContext) {
        let model = fixture_model();
        assert_eq!(header_title(&model), model.project_label, "the project's display name");
        let (_, mut short) = open(cx, model.clone(), 0, None);
        let short_w = short.debug_bounds("sidebar-header-name").unwrap().size.width;

        let mut long = model;
        long.project_label = "A project with a name far too long for the sidebar's header".into();
        let (_, mut cx) = open(cx, long, 0, None);
        let name = cx.debug_bounds("sidebar-header-name").unwrap();
        let title = cx.debug_bounds("sidebar-header-title").unwrap();
        let toggle = cx.debug_bounds("sidebar-toggle").unwrap();
        assert!(name.size.width > short_w, "a longer name takes more room");
        let search = cx.debug_bounds("sidebar-search").unwrap();
        // Ellipsized inside the label's 8pt, the header's 4pt short of
        // Search; Search and the toggle stay put.
        assert!(name.right() <= title.right() - px(8.0), "{name:?} in {title:?}");
        assert!(title.right() <= search.left() - px(HEADER_GAP), "{title:?} before {search:?}");
        assert_eq!((search.left().as_f32(), toggle.left().as_f32()), (204.0, 240.0));
    }

    #[gpui::test]
    fn clicks_reach_the_host(cx: &mut TestAppContext) {
        let (root, mut cx) = open(cx, fixture_model(), 0, None);
        for selector in [
            "sidebar-ws-alpha",
            "sidebar-nav-Issues",
            "sidebar-settings",
            "sidebar-section-Workspaces",
            "sidebar-zen",
            "sidebar-search",
            "sidebar-toggle",
            "sidebar-header-title",
        ] {
            let at = cx.debug_bounds(selector).unwrap().center();
            cx.simulate_click(at, Modifiers::none());
        }
        let events = root.read_with(&cx, |f, _| f.events.clone());
        assert_eq!(
            events,
            [
                SidebarEvent::Activate(5),
                SidebarEvent::Activate(1),
                SidebarEvent::OpenSettings,
                SidebarEvent::ToggleSection(Section::Workspaces),
                SidebarEvent::ToggleZen,
                SidebarEvent::OpenSearch,
                SidebarEvent::Collapse,
                // The project's name is a label: a click on it asks for nothing.
            ]
        );
    }
}
