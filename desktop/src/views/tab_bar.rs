//! The project tab bar (`project-tabs`): the Figma `Tabs` across the top of
//! the window (`Orchestrator · Dark`, node 2977:33621), 52pt tall, the
//! native traffic lights on its left. It has no fill and no rule: it sits on
//! the window's background ([`crate::theme::card`]).
//!
//! Left to right: one tab per open project ([`crate::project_tabs`]),
//! starting just past the traffic lights, each a pill ([`pill`]) in its slot
//! with a green dot and the project's name, then the `+` slot. The bar's right end is empty:
//! the command palette opens from the sidebar's header row (its Search
//! button), so the bar doesn't compete with the screens' own search fields.
//! While the sidebar is hidden a Toggle sidebar button slides in before the
//! first tab, with the sidebar's own reveal, to bring it back (the sidebar's
//! header row has the toggle otherwise). The selected tab is a raised chip of
//! the canvas; the rest are unfilled, and fade a fill in under the pointer.
//! Selecting another tab slides that chip to it, under the names, as the
//! sidebar's selection slides, longer to a farther tab
//! ([`motion::SlideTrack`], [`sliding_pill`]); at rest the selected tab draws it itself. While the tabs themselves move (a
//! drag, the toggle or the switcher coming in) it jumps instead, so it is
//! always on its tab.
//! Hovering a tab swaps
//! its dot for an `×` that closes the project. While ⌘ is held each of the
//! first nine tabs shows its ⌘N ([`hotkey_badge`]) over the end of its name,
//! which fades out before it ([`fading_text`]): no tab changes its width.
//!
//! A shell tab (`desktop-open-shell`, a login shell the New tab's Open Shell
//! opened) draws the terminal mark where a project's tab has its dot, and
//! says the shell's name; hovered, its mark is the same `×`, which closes
//! the shell without asking. It lives in its window: it never drags, and its
//! context menu has one row, Rename Tab.
//!
//! Double-clicking a tab, or its menu's Rename Project (Rename Tab on a
//! shell's), edits its name in place ([`super::name_field`]): the name becomes
//! a field with all of it selected. Return or leaving the field saves, Esc
//! doesn't. The tab takes no click or drag meanwhile: they are the field's.
//!
//! A tab whose project is quitting (its close confirmed, the orchestrator's
//! handoff and shutdown still in flight) shows the app's spinner in its
//! `×`'s slot and reads "Closing…" over its name, at the width its name
//! gives it, until its tab goes (or comes back as it was, the quit refused).
//! The spinner isn't a button: there is no second close.
//!
//! The `+` slot (`new-tab-plus-morph`) is a toolbar button that becomes the
//! window's New tab (`new-tab-launch`) when clicked: the `+` turns 45°
//! counterclockwise into an `×` while "New tab" slides out from under it to
//! its right, clipped at the tab's edge as the button grows into the tab's
//! pill ([`PlusShape`], [`PlusMorph`], on the motion module's curve over [`motion::TAB_MORPH`];
//! at once under Reduce Motion). The New tab's content is the launch screen
//! ([`super::launch`]). One glyph turns, never two cross-fading: a `+` turned
//! 45° is an `×`. While the New tab is open there is no other `+`, so a
//! window has one New tab at most. It is selected (the raised chip)
//! while its launch screen shows and unselected like any tab otherwise; a
//! click on its body selects it, and its `×` closes it without asking
//! (nothing stops), turning back into the lone `+`. A project picked on its
//! launch screen takes its place as the last project tab, and a fresh `+`
//! is just there (no turn back). The New tab is pinned to the bar's end: it
//! never drags, reorders or tears off, and no tab is dropped past it.
//!
//! Right-clicking a project's tab (never the `+` slot) opens its context menu at
//! the pointer ([`TabMenu`]): "Close Project", closing that tab's project as
//! its `×` does, and "Close All Other Projects", closing every other tab's
//! after one confirmation (dimmed while it's the only tab), then, past a
//! rule, "Rename Project" and "Move to Window", whose submenu lists the other Shelbi windows (by
//! title) and New Window: picking one moves the tab there as a drag between
//! windows would, which is the only way to on Wayland, where a drag can't
//! find another window ([`tab_tearoff`]). It is dimmed with nowhere to go
//! (no other window, and the tab is the window's only one). Hovering the row,
//! clicking it, or → on it opens the submenu; ← or Esc closes it. The menu
//! closes on a press outside it or Esc.
//!
//! Dragging a tab moves it ([`TabReorder`], [`super::tab_drag`]): a
//! tab-shaped ghost ([`TabGhost`]) follows the pointer, the dragged tab's
//! slot empties (it is "lifted"), and the other tabs slide aside so that
//! empty slot opens in the gap it lands in: a tab's left half is the gap
//! before it, its right half the gap after (judged where the tabs rest, so
//! a tab sliding out from under the pointer doesn't flip it), the bar
//! before the first tab is the start, and its empty space past the `+` slot
//! the end. Over the `+` slot (the `+`, or the New tab) there is no gap: the
//! tabs slide back, and a drop there leaves the order alone. The gap follows the pointer while it is within
//! [`tab_tearoff::TEAR_OFF_PX`] of the bar, on it or off it. Dropped, the tab
//! settles from under the ghost into its slot. A press without movement
//! stays a click.
//!
//! Dragged further from every bar, the ghost turns into a card and the tab
//! tears off into a window of its own; over another window's bar it drops
//! into that one ([`tab_tearoff`]). The bar follows its own drags past the
//! window's edges for that, and records where it is for other windows'.
//!
//! The bar stays where it is while the sidebar hides and shows; only the
//! tabs step right to make room for the toggle.
//!
//! While a remote machine is in use the machine switcher
//! ([`super::machine_switcher`], `ms-switcher-ui`) sits between the lead
//! (and the toggle) and the first tab, sliding in and out with the
//! tabs moving by its width. With no remote, nothing of it is drawn and the
//! bar is as it was. The strip's measured origin (`first_x`) follows it, so
//! the drop gaps and tear-off are judged where the tabs really are.
//!
//! The window owns its titlebar drag (`app_owns_titlebar_drag`), so a press
//! on a tab is the tab's. The bar's empty space moves the window instead
//! ([`window_drag::region`]): the traffic lights' room before the first
//! item, and the space past the `+` slot. A double click there is the system's
//! titlebar action.
//!
//! In macOS full screen there are no traffic lights, so the bar starts where
//! the sidebar's rows do ([`lead_x`]) and the room comes back with them.
//!
//! On Windows the window's own buttons sit over the bar's right end
//! (`elements::window_controls`). The bar keeps their room clear, and a
//! little more that always moves the window; the tabs, their gaps and the
//! `+` are cut off before it however many there are.

use std::f32::consts::FRAC_PI_4;
use std::time::Instant;

use gpui::{
    canvas, deferred, div, point, prelude::*, px, radians, AnyElement, App, Bounds, ClickEvent, Context, DispatchPhase,
    Div, Entity, FocusHandle, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, SharedString, Size, Stateful, Transformation,
    Window,
};
use gpui_kit::component::input::InputState;
use shelbi_app::overlay::palette::{project_indicator, ProjectIndicator};

use super::name_field::{self, NamePlace};
use super::project_menu;
use super::sidebar::{
    self, SidebarEvent, SidebarHost, ROWS_X, TOOLBAR_BUTTON, TOOLBAR_BUTTON_RADIUS, TRAFFIC_LIGHTS_RIGHT, WINDOW_CONTROLS_W,
};
use super::tab_drag::{SharedLayout, TabFrame};
use super::tab_tearoff;
pub use super::tab_drag::TabReorder;
use crate::assets::{heroicon, icons, ICON_SIZE_MENU};
use crate::elements::fading_text::{fading_text, FadeEdge};
use crate::elements::pane_icon::PaneIcon;
use crate::elements::placed::placed;
use crate::elements::spinner;
use crate::project_tabs::NEW_TAB;
use crate::elements::window_drag;
use crate::keys::tab_hotkey;
use crate::project_icons::DrawnIcon;
use crate::theme::motion::{self, SharedTrack};
use crate::theme::style::{self, Anchor, Type, Typography, NAV_RADIUS};
use crate::theme::Theme;

/// The bar's height: [`sidebar::TITLEBAR_TOP`] of room, then the tabs'
/// slots. The traffic lights center on the pills
/// (`sidebar::traffic_light_position`).
pub const TAB_BAR_H: f32 = sidebar::TITLEBAR_H;
/// A tab's slot, as tall as it is square for the `+`: a pill with
/// [`SLOT_PAD`] all round it, so two pills are 8pt apart and no press
/// between them falls on nothing.
pub const SLOT_H: f32 = sidebar::TITLEBAR_ROW_H;
pub const SLOT_PAD: f32 = 4.0;
/// A pill's corners: fully round.
const PILL_RADIUS: f32 = SLOT_H / 2.0 - SLOT_PAD;

/// The gap from the traffic lights' right edge to the bar's first item.
/// Figma draws its lights ending at 74 and the first tab's slot at 94; the
/// real lights end at [`TRAFFIC_LIGHTS_RIGHT`], so the bar keeps the frame's
/// 20pt past them.
const LIGHTS_GAP: f32 = 20.0;
/// Where the bar's first item starts beside them: the first tab's slot, or,
/// while the sidebar is hidden, the Toggle sidebar button.
pub const LEAD_X: f32 = TRAFFIC_LIGHTS_RIGHT + LIGHTS_GAP;
/// Where the bar's first item starts: [`LEAD_X`], or in `full_screen`
/// (`sidebar::full_screen`) wherever puts what it draws in line with the
/// sidebar's rows. A tab's pill is [`SLOT_PAD`] into its slot and a button
/// (the toggle, the machine switcher) isn't, so it moves by that as one comes
/// in, `button` of the way (0 to 1).
pub fn lead_x(full_screen: bool, button: f32) -> f32 {
    if full_screen {
        ROWS_X - SLOT_PAD * (1.0 - button.clamp(0.0, 1.0))
    } else {
        LEAD_X
    }
}
/// The room the Toggle sidebar button takes while the sidebar is hidden:
/// the button, as far from the first pill as the pills are from each other.
pub const TOGGLE_ROOM: f32 = TOOLBAR_BUTTON + SLOT_PAD;

/// On Windows, the empty space between the tabs and the window's buttons
/// that stays to move the window by when the tabs fill the bar. None
/// elsewhere.
const DRAG_ROOM: f32 = if cfg!(windows) { 24.0 } else { 0.0 };

/// A pill's padding: 12pt before its dot or icon, 16pt after its name, 8pt between.
pub(super) const TAB_PAD_LEFT: f32 = 12.0;
pub(super) const TAB_PAD_RIGHT: f32 = 16.0;
pub(super) const TAB_GAP: f32 = 8.0;
/// From a tab's ⌘N to its pill's right edge: 4pt into the name's own
/// [`TAB_PAD_RIGHT`], so it covers less of a short name.
const HOTKEY_PAD_RIGHT: f32 = TAB_PAD_RIGHT - 4.0;
/// Between the end of a name's fade and the ⌘N.
const HOTKEY_GAP: f32 = 2.0;
/// The widest a tab's slot grows; a longer name truncates.
pub(super) const TAB_MAX_W: f32 = 248.0;
/// The narrowest a tab is while its name is edited, so a short name's field
/// has room to type in.
const TAB_RENAME_MIN_W: f32 = 188.0;
/// The lone `+`'s slot: square, the button in its middle. No drop gap over
/// it.
pub const PLUS_SLOT_W: f32 = SLOT_H;
/// The room round the lone `+`'s button in its slot, so 8pt past the last
/// tab's.
const PLUS_PAD: f32 = (PLUS_SLOT_W - TOOLBAR_BUTTON) / 2.0;
/// The `+` slot's `×` while it is the New tab: a project tab's `×` box.
const PLUS_CLOSE_BOX: f32 = 16.0;
/// Where that box is in the slot once it is the New tab: a pill's padding
/// in. (A lone `+` is centered.)
const PLUS_CLOSE_X: f32 = SLOT_PAD + TAB_PAD_LEFT;
/// Where the New tab's label starts in the `+` slot: past the `×` and the
/// tabs' gap.
const PLUS_LABEL_X: f32 = PLUS_CLOSE_X + PLUS_CLOSE_BOX + TAB_GAP;
/// The New tab's label width before it has painted ("New tab" in Base
/// Medium, near enough for one frame).
const PLUS_LABEL_W_GUESS: f32 = 52.0;

/// A tab's context menu's width.
const MENU_W: f32 = 240.0;
/// Its Move to Window submenu's width.
const SUBMENU_W: f32 = 200.0;
/// How far down the menu the Move to Window row starts: the menu's 4pt
/// padding, the two Close rows, the rule ([`project_menu::divider`]'s
/// 8 + 1 + 8), and the Rename row. The submenu's first row lines up with it.
const MOVE_ROW_Y: f32 = 4.0 + 3.0 * project_menu::ROW_H + 17.0;
/// A tab's context menu's gap under the pointer.
pub(super) const CONTEXT_GAP: f32 = 2.0;

/// What the New tab says.
pub const NEW_TAB_LABEL: &str = "New tab";

/// What a tab whose project is quitting says in place of its name.
pub const CLOSING_LABEL: &str = "Closing…";
/// The closing spinner's size, centered in the `×`'s box.
const CLOSING_SPINNER: f32 = 14.0;

/// A project tab's dot, for one with no icon: green, breathing while it works (a tab's project is
/// always loaded). The New tab has none: its `+` slot shows its `×`.
pub fn indicator(working: bool) -> ProjectIndicator {
    project_indicator(true, working)
}

/// One tab, as a frame draws it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tab {
    /// The tab id (`crate::project_tabs::tab_id`): a project's name here,
    /// `host:name` for one on another machine.
    pub name: String,
    /// What the tab says: the project's display name. Every tab is on the
    /// machine the window is on (`ms-window-machine`), so none names it.
    pub label: SharedString,
    /// The window shows this project.
    pub selected: bool,
    /// One of its workspaces' agents is working: the dot breathes. A tab's
    /// project is always loaded, so it is the pulsing disc or the solid one.
    pub working: bool,
    /// Its project is quitting: a spinner in the `×`'s slot, "Closing…"
    /// over its name.
    pub closing: bool,
    /// Its project's icon, in the dot's place (`crate::project_icons`).
    pub icon: Option<DrawnIcon>,
    /// A shell's tab, no project's: the terminal mark in its dot's place,
    /// Rename Tab alone in its context menu, no drag.
    pub shell: bool,
    /// The mark of the program in front of the shell, in the terminal mark's
    /// place ([`shelbi_app::panes::program`]).
    pub program: Option<char>,
}

/// Everything one bar frame draws.
pub struct TabBarProps<'a> {
    /// The window is in macOS full screen (`sidebar::full_screen`).
    pub full_screen: bool,
    pub tabs: &'a [Tab],
    /// The tab under the pointer (its dot is an `×`).
    pub hovered: Option<&'a str>,
    /// The tab whose name is being edited, and the field it's edited in.
    pub rename: Option<(&'a str, &'a Entity<InputState>)>,
    /// ⌘ is held: the first nine tabs show their ⌘N.
    pub command_held: bool,
    /// The sidebar shows, or is on its way (the Toggle sidebar tooltip says
    /// what a click does).
    pub sidebar_shown: bool,
    /// Where the sidebar stands, 0 hidden to 1 shown, eased
    /// ([`super::sidebar_reveal`]): the Toggle sidebar button shows as far as
    /// the sidebar is hidden.
    pub reveal: f32,
    /// A tab's context menu while it shows (opening, open or closing).
    pub tab_menu: Option<TabMenuProps<'a>>,
    /// Where the pointer was when a tab was last right-clicked: the context
    /// menu's anchor, which the right-click sets.
    pub tab_menu_anchor: &'a Anchor,
    /// The tabs' slide this frame ([`TabReorder::frame`]): each tab's x
    /// offset from where it rests, and the dragged (lifted) tab, whose slot
    /// draws empty.
    pub slide: &'a TabFrame,
    /// Where the tabs rest, measured as they paint (the drop gap is judged
    /// against it), and a drag's start.
    pub layout: &'a SharedLayout,
    /// How far the `+` slot has turned into the New tab, 0 (a `+`) to 1
    /// (the New tab), eased ([`PlusMorph::phase`]).
    pub plus_phase: f32,
    /// Where the tabs' pills are, measured as they paint, for the selected
    /// one's chip to slide between.
    pub track: &'a SharedTrack,
    /// That chip while it slides, in the strip (`None`: the selected tab
    /// draws its own).
    pub chip: Option<Bounds<Pixels>>,
    /// The machine switcher, while it's in the bar or sliding (`None`, or a
    /// phase of 0: not drawn).
    pub switcher: Option<super::machine_switcher::SwitcherProps<'a>>,
}

/// The value a tab drag carries.
#[derive(Debug, Clone)]
pub struct TabDrag {
    pub project: String,
    label: SharedString,
    working: bool,
    icon: Option<DrawnIcon>,
}

/// The tab that follows the pointer during a drag: the tab as the selected
/// one draws it, lifted off the bar with a shadow; torn off, the card
/// ([`tab_tearoff::ghost`]). While the tab isn't over this window's bar the
/// floating ghost window draws it instead ([`tab_tearoff::FloatingGhost`]),
/// and this one draws nothing.
pub struct TabGhost {
    label: SharedString,
    indicator: ProjectIndicator,
    icon: Option<DrawnIcon>,
    /// The dragged tab's width.
    tab_w: f32,
}

impl Render for TabGhost {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(cx).opaque();
        let now = Instant::now();
        let Some(drag) = tab_tearoff::session(cx) else {
            let icon = self.icon.as_ref();
            return tab_tearoff::ghost(self.label.clone(), self.indicator, icon, 0.0, self.tab_w, &theme).into_any_element();
        };
        if drag.floats() {
            return div().into_any_element();
        }
        if drag.morph.animating(now) {
            crate::frame_trace::request(window, "tab-drag-morph");
        }
        // gpui draws the ghost at the tab's grab point; the card is held
        // elsewhere ([`tab_tearoff::DragState::hold`]).
        let shift = drag.grab - drag.hold(now);
        div()
            .relative()
            .left(px(shift.x))
            .top(px(shift.y))
            .child(tab_tearoff::ghost(
                self.label.clone(),
                self.indicator,
                self.icon.as_ref(),
                drag.morph.at(now),
                self.tab_w,
                &theme,
            ))
            .into_any_element()
    }
}

/// The tab drag in this window is live: its ghost is up.
fn drag_live(layout: &SharedLayout, cx: &App) -> bool {
    cx.has_active_drag() && layout.borrow().ghost_alive()
}

/// How one tab draws this frame, beyond the tab itself.
struct TabLook<'a> {
    hovered: bool,
    /// Its name is being edited, in this field.
    rename: Option<Entity<InputState>>,
    hotkey: Option<String>,
    /// It is the tab being dragged: its slot draws empty.
    lifted: bool,
    pill: PillLook<'a>,
}

/// How the bar's pills draw the selection this frame.
#[derive(Clone, Copy)]
struct PillLook<'a> {
    track: &'a SharedTrack,
    /// The selected one's chip is sliding to it ([`sliding_pill`]): it draws
    /// none of its own.
    sliding: bool,
}

/// Where Move to Window can take a tab: another window, or a new one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MoveTarget {
    /// The window (`None`: a new one).
    pub window: Option<gpui::WindowId>,
    /// What the row says: the window's title, or "New Window".
    pub label: SharedString,
}

/// Window titles as Move to Window's rows: a title another window already
/// has gets its ordinal (`pa`, `pa (2)`), so two windows on one project
/// (File ▸ New Window) are two different rows.
pub fn distinct_labels(titles: Vec<String>) -> Vec<String> {
    let mut seen: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    titles
        .into_iter()
        .map(|title| {
            let n = seen.entry(title.clone()).or_insert(0);
            *n += 1;
            if *n == 1 { title } else { format!("{title} ({n})") }
        })
        .collect()
}

impl MoveTarget {
    /// The submenu's last row.
    pub fn new_window() -> MoveTarget {
        MoveTarget {
            window: None,
            label: "New Window".into(),
        }
    }
}

/// A tab's context menu, as one frame draws it.
pub struct TabMenuProps<'a> {
    /// The project whose tab was right-clicked.
    pub project: &'a str,
    /// It's a shell's tab: the menu is Rename Tab alone.
    pub shell: bool,
    /// Where Rename edits the name: where the menu was opened.
    pub place: NamePlace,
    /// Its name can be edited now (the row is dimmed while it can't).
    pub can_rename: bool,
    /// Another tab is open: "Close All Other Projects" can run.
    pub can_close_others: bool,
    /// Where Move to Window can take the tab (none: the row is dimmed).
    pub targets: &'a [MoveTarget],
    /// The Move to Window submenu shows, and its keyboard row.
    pub submenu: bool,
    pub sub_highlight: Option<usize>,
    /// The keyboard's row ([`TabMenuRow`]), if the keys have moved onto one.
    pub highlight: Option<TabMenuRow>,
    /// How shown the menu is: 0 (hidden) to 1, eased.
    pub phase: f32,
    /// Open, not fading out: only an open menu takes the window's presses.
    pub open: bool,
}

/// A row of a tab's context menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TabMenuRow {
    CloseProject,
    CloseOthers,
    /// Edits the tab's name in place.
    Rename,
    /// Opens the Move to Window submenu.
    MoveToWindow,
}

impl TabMenuRow {
    pub const ALL: [TabMenuRow; 4] = [
        TabMenuRow::CloseProject,
        TabMenuRow::CloseOthers,
        TabMenuRow::Rename,
        TabMenuRow::MoveToWindow,
    ];

    /// The rows a tab's menu lists: a project's all of them, a shell's only
    /// Rename.
    pub fn listed(shell: bool) -> &'static [TabMenuRow] {
        if shell {
            &[TabMenuRow::Rename]
        } else {
            &TabMenuRow::ALL
        }
    }

    pub fn label(self, shell: bool) -> &'static str {
        match self {
            TabMenuRow::Rename if shell => "Rename Tab",
            TabMenuRow::Rename => "Rename Project",
            TabMenuRow::CloseProject => "Close Project",
            TabMenuRow::CloseOthers => "Close All Other Projects",
            TabMenuRow::MoveToWindow => "Move to Window",
        }
    }

    fn selector(self) -> &'static str {
        match self {
            TabMenuRow::CloseProject => "tab-context-close",
            TabMenuRow::CloseOthers => "tab-context-close-others",
            TabMenuRow::Rename => "tab-context-rename",
            TabMenuRow::MoveToWindow => "tab-context-move",
        }
    }
}

/// A tab's context menu's state, owned by the window: which tab it was
/// opened on (kept while it fades out), open or closed and when that last
/// changed, and the keyboard's row.
#[derive(Debug, Default)]
pub struct TabMenu {
    project: Option<String>,
    open: bool,
    changed: Option<Instant>,
    highlight: Option<TabMenuRow>,
    /// The Move to Window submenu shows, and its keyboard row.
    submenu: bool,
    sub_highlight: Option<usize>,
    /// The pointer where the tab was right-clicked (the menu's anchor).
    pub anchor: Anchor,
    /// What was right-clicked: the tab, or the sidebar header's name.
    pub place: NamePlace,
    /// What had the keyboard when it opened: a rename gives it back.
    pub focus_before: Option<FocusHandle>,
}

impl TabMenu {
    pub fn is_open(&self) -> bool {
        self.open
    }

    /// The tab it was opened on, while it shows or fades.
    pub fn project(&self) -> Option<&str> {
        self.project.as_deref()
    }

    pub fn highlight(&self) -> Option<TabMenuRow> {
        self.highlight
    }

    /// Open on `project`'s tab, no row lit (as a right-click opens it).
    pub fn open(&mut self, project: &str, now: Instant) {
        if !self.open || self.project.as_deref() != Some(project) {
            self.changed = Some(now);
        }
        self.project = Some(project.to_string());
        self.open = true;
        self.highlight = None;
        self.close_submenu();
    }

    pub fn close(&mut self, now: Instant) {
        if self.open {
            self.open = false;
            self.changed = Some(now);
        }
        self.close_submenu();
    }

    pub fn submenu_open(&self) -> bool {
        self.submenu
    }

    pub fn sub_highlight(&self) -> Option<usize> {
        self.sub_highlight
    }

    /// Show the Move to Window submenu (its row lit), its keyboard row on
    /// `first` (the keys open it on its first row, the pointer on none).
    pub fn open_submenu(&mut self, first: Option<usize>) {
        self.highlight = Some(TabMenuRow::MoveToWindow);
        if !self.submenu {
            self.sub_highlight = first;
        }
        self.submenu = true;
    }

    pub fn close_submenu(&mut self) {
        self.submenu = false;
        self.sub_highlight = None;
    }

    /// Move the submenu's keyboard row by `delta` over its `len` rows,
    /// wrapping.
    pub fn step_submenu(&mut self, delta: isize, len: usize) {
        if len == 0 {
            return;
        }
        let n = len as isize;
        let at = match self.sub_highlight {
            Some(ix) => (ix as isize + delta).rem_euclid(n),
            None if delta < 0 => n - 1,
            None => 0,
        };
        self.sub_highlight = Some(at as usize);
    }

    /// Move the keyboard's row by `delta` over the rows `enabled` allows,
    /// wrapping; from none, ↓ lands on the first and ↑ on the last.
    pub fn step(&mut self, delta: isize, enabled: impl Fn(TabMenuRow) -> bool) {
        let rows: Vec<TabMenuRow> = TabMenuRow::ALL.into_iter().filter(|r| enabled(*r)).collect();
        if rows.is_empty() {
            return;
        }
        let n = rows.len() as isize;
        let at = match self.highlight.and_then(|h| rows.iter().position(|r| *r == h)) {
            Some(ix) => (ix as isize + delta).rem_euclid(n),
            None if delta < 0 => n - 1,
            None => 0,
        };
        self.highlight = Some(rows[at as usize]);
    }

    /// How shown the menu is at `now`, `None` once it has finished closing.
    pub fn phase(&self, now: Instant, reduce_motion: bool) -> Option<f32> {
        menu_phase(self.open, self.changed, now, reduce_motion)
    }

    pub fn animating(&self, now: Instant, reduce_motion: bool) -> bool {
        menu_animating(self.changed, now, reduce_motion)
    }
}

/// The `+` slot turning into the New tab and back (`new-tab-plus-morph`),
/// owned by the window: which way it last turned, and when. Whether the
/// window has a New tab is the window's tabs' to say; a New tab that came or
/// went without [`Self::animate`] (a project picked on it takes its place)
/// is drawn where it ends, without turning.
#[derive(Debug, Default)]
pub struct PlusMorph {
    open: bool,
    changed: Option<Instant>,
}

impl PlusMorph {
    /// The `+` was clicked (`open`) or the New tab's `×` (`!open`): turn
    /// from where it stands now.
    pub fn animate(&mut self, open: bool, now: Instant) {
        self.open = open;
        self.changed = Some(now);
    }

    /// How far the slot has turned into the New tab at `now` (0 a `+`, 1
    /// the New tab), eased on the motion module's curve, for a window that
    /// `has_new_tab` or not. At its end under `reduce_motion`.
    pub fn phase(&self, has_new_tab: bool, now: Instant, reduce_motion: bool) -> f32 {
        let end = if has_new_tab { 1.0 } else { 0.0 };
        if self.open != has_new_tab || reduce_motion {
            return end;
        }
        let t = match self.changed {
            Some(at) => now.saturating_duration_since(at).as_secs_f32() / motion::TAB_MORPH.as_secs_f32(),
            None => 1.0,
        };
        if t >= 1.0 {
            return end;
        }
        let eased = motion::ease_out_expo(t);
        if has_new_tab {
            eased
        } else {
            1.0 - eased
        }
    }

    /// Whether the slot is mid-turn at `now`: draw another frame.
    pub fn animating(&self, has_new_tab: bool, now: Instant, reduce_motion: bool) -> bool {
        !reduce_motion
            && self.open == has_new_tab
            && self.changed.is_some_and(|at| now.saturating_duration_since(at) < motion::TAB_MORPH)
    }
}

/// A menu's slide-and-fade at `now` (0..=1 on Taskpage's curve), `None`
/// once a closed one has finished fading. Instant under `reduce_motion`.
fn menu_phase(open: bool, changed: Option<Instant>, now: Instant, reduce_motion: bool) -> Option<f32> {
    let t = match changed {
        Some(at) if !reduce_motion => now.saturating_duration_since(at).as_secs_f32() / motion::MENU_IN.as_secs_f32(),
        _ => 1.0,
    };
    let eased = motion::ease_out_expo(t.min(1.0));
    if open {
        Some(eased)
    } else if t < 1.0 {
        Some(1.0 - eased)
    } else {
        None
    }
}

/// Whether a menu that last changed at `changed` is mid-transition at `now`.
fn menu_animating(changed: Option<Instant>, now: Instant, reduce_motion: bool) -> bool {
    !reduce_motion && changed.is_some_and(|at| now.saturating_duration_since(at) < motion::MENU_IN)
}

/// A tab's pill with `radius` corners, `key` naming it for its fade: the
/// selected one the chip a selected nav row has (nothing while that chip is
/// on its way), any other clear until the pointer is over it. `tab` is the
/// tab it is measured as.
fn pill(key: String, tab: &str, selected: bool, radius: f32, look: PillLook<'_>, theme: &Theme) -> Stateful<Div> {
    let radius = px(radius);
    let selector = key.clone();
    let d = div()
        .id(SharedString::from(key.clone()))
        .debug_selector(move || selector)
        .relative()
        .h_full()
        .min_w_0()
        .rounded(radius)
        .child(motion::probe(look.track, tab.to_string()));
    if selected && look.sliding {
        d
    } else if selected {
        style::nav_chip(d, theme)
    } else {
        let clear = theme.background.opacity(0.0);
        motion::fill_layer(d, key, radius, [clear, theme.background, theme.background_hover])
    }
}

/// The selected tab's chip on its way there, at `bounds` in the strip: under
/// every tab, its ends round at any size.
fn sliding_pill(bounds: Bounds<Pixels>, theme: &Theme) -> Div {
    motion::floating_chip(bounds, |d| {
        style::nav_chip(d.rounded(bounds.size.height / 2.0), theme).debug_selector(|| "tab-sliding-pill".into())
    })
}

/// A probe filling its parent, handing it the bounds it painted at.
fn probe(f: impl Fn(Bounds<Pixels>) + 'static) -> impl IntoElement {
    canvas(move |bounds, _, _| f(bounds), |_, _, _, _| {})
        .absolute()
        .top_0()
        .left_0()
        .size_full()
}

/// Render the bar.
pub fn render<H: SidebarHost>(props: TabBarProps<'_>, theme: &Theme, cx: &mut Context<H>) -> AnyElement {
    // Toggle sidebar, while the sidebar is hidden or on its way: its room
    // opens as the sidebar leaves (the tabs step right) and closes as it
    // comes back, the button fading with it.
    let hidden = 1.0 - props.reveal.clamp(0.0, 1.0);
    let lead = lead_x(props.full_screen, props.switcher.as_ref().map_or(0.0, |s| s.phase).max(hidden));
    props.layout.borrow_mut().lead = lead;
    let toggle = (hidden > 0.0).then(|| {
        div()
            .flex()
            .flex_none()
            .items_center()
            .w(px(TOGGLE_ROOM * hidden))
            .h(px(TAB_BAR_H))
            .pt(px(sidebar::TITLEBAR_TOP))
            .overflow_hidden()
            .opacity(hidden)
            .child(
                sidebar::toggle_button("tab-bar-sidebar", Some(props.sidebar_shown), theme).on_click(cx.listener(
                    |this, _, window, cx| this.sidebar_event(SidebarEvent::Collapse, window, cx),
                )),
            )
    });

    // Each project's tab in its slot, laid out where it rests and drawn at
    // its slide offset. The New tab, always last, is the `+` slot's.
    let mut strip: Vec<AnyElement> = Vec::new();
    let pills = PillLook { track: props.track, sliding: props.chip.is_some() };
    let new_tab_ix = props.tabs.iter().position(|t| t.name == NEW_TAB);
    for (ix, tab) in props.tabs.iter().enumerate().filter(|(_, t)| t.name != NEW_TAB) {
        let look = TabLook {
            hovered: props.hovered == Some(tab.name.as_str()),
            rename: props.rename.filter(|(id, _)| *id == tab.name).map(|(_, input)| input.clone()),
            hotkey: (props.command_held && ix < 9).then(|| tab_hotkey(ix as u8 + 1)),
            lifted: props.slide.lifted.as_deref() == Some(tab.name.as_str()),
            pill: pills,
        };
        let measure = {
            let (layout, name) = (props.layout.clone(), tab.name.clone());
            probe(move |b| layout.borrow_mut().set_width(&name, b.size.width.as_f32()))
        };
        // The dragged tab gone from this bar: its slot isn't drawn (the tabs
        // after it close up over it).
        let gone = look.lifted && props.slide.away;
        strip.push(
            div()
                .relative()
                .left(px(props.slide.offset(&tab.name)))
                .flex()
                .flex_row()
                .min_w_0()
                .when(gone, |d| d.opacity(0.0))
                .child(render_tab(tab, look, props.tab_menu_anchor, props.layout, theme, cx))
                .child(measure)
                .into_any_element(),
        );
    }
    // The `+` slot follows the tabs' end: in when a tab leaves,
    // out when another window's tab opens a gap.
    let plus = PlusSlot {
        new_tab: new_tab_ix.map(|ix| &props.tabs[ix]),
        hotkey: new_tab_ix
            .filter(|ix| props.command_held && *ix < 9)
            .map(|ix| tab_hotkey(ix as u8 + 1)),
        phase: props.plus_phase.clamp(0.0, 1.0),
        pill: pills,
    };
    let tail_measure = {
        let layout = props.layout.clone();
        probe(move |b| layout.borrow_mut().tail_w = Some(b.size.width.as_f32()))
    };
    strip.push(
        div()
            .relative()
            .left(px(props.slide.tail_offset()))
            .flex()
            .flex_row()
            .flex_none()
            .child(plus_tab(plus, props.layout, theme, cx))
            .child(tail_measure)
            .into_any_element(),
    );
    // The bar's empty space past the `+`: the gap after the last tab, and,
    // with no drag, a press there moves the window.
    strip.push(
        window_drag::region("tab-bar-drag-end")
            .debug_selector(|| "tab-bar-drag-end".into())
            .flex_1()
            .h(px(SLOT_H))
            .into_any_element(),
    );
    let strip_origin = {
        let layout = props.layout.clone();
        probe(move |b| layout.borrow_mut().first_x = b.origin.x.as_f32())
    };
    // The bar's bounds, for a tab dragged over it from another window.
    let bar_probe = {
        let layout = props.layout.clone();
        probe(move |b| {
            layout.borrow_mut().bar = Some(Bounds::new(
                point(b.origin.x.as_f32(), b.origin.y.as_f32()),
                gpui::size(b.size.width.as_f32(), b.size.height.as_f32()),
            ))
        })
    };
    // A tab drag of this window's, followed wherever the pointer goes (past
    // the window's edges too: AppKit keeps sending this window the press's
    // moves and its release), so the window can tell which bar the tab is
    // over, in any window, or that it is torn off (`tab-tearoff`).
    let follow = {
        let host = cx.entity().downgrade();
        let layout = props.layout.clone();
        canvas(
            |_, _, _| {},
            move |_, _, window, _| {
                let (moved_host, moved_layout) = (host.clone(), layout.clone());
                window.on_mouse_event(move |_: &MouseMoveEvent, phase, window, cx| {
                    if phase == DispatchPhase::Capture && drag_live(&moved_layout, cx) {
                        moved_host
                            .update(cx, |this, cx| this.sidebar_event(SidebarEvent::DragTabMoved, window, cx))
                            .ok();
                    }
                });
                let (up_host, up_layout) = (host.clone(), layout.clone());
                window.on_mouse_event(move |ev: &MouseUpEvent, phase, window, cx| {
                    if phase == DispatchPhase::Capture && ev.button == MouseButton::Left && drag_live(&up_layout, cx) {
                        up_host
                            .update(cx, |this, cx| this.sidebar_event(SidebarEvent::DropTab, window, cx))
                            .ok();
                    }
                });
            },
        )
        .absolute()
        .size_full()
    };

    let tab_menu = props
        .tab_menu
        .as_ref()
        .map(|menu| render_tab_menu_layer(menu, props.tab_menu_anchor, theme, cx));
    let switcher = props
        .switcher
        .as_ref()
        .and_then(|s| super::machine_switcher::render_slot(s, theme, cx));
    let switcher_menu = props
        .switcher
        .as_ref()
        .and_then(|s| super::machine_switcher::render_menu_layer(s, theme, cx));

    div()
        .id("tab-bar")
        .debug_selector(|| "tab-bar".into())
        .relative()
        .flex()
        .flex_row()
        .flex_none()
        .items_start()
        .w_full()
        .h(px(TAB_BAR_H))
        // No fill and no rule: it sits on the window's background.
        .text_color(theme.foreground)
        // The traffic lights' room (none in full screen), up to the first
        // item: it moves the window (the lights are native buttons over it).
        .child(
            window_drag::region("tab-bar-drag-lead")
                .debug_selector(|| "tab-bar-drag-lead".into())
                .flex_none()
                .w(px(lead))
                .h(px(TAB_BAR_H)),
        )
        .children(toggle)
        .children(switcher)
        .child(
            div()
                .relative()
                .flex()
                .flex_row()
                .flex_1()
                .min_w_0()
                .h(px(TAB_BAR_H))
                .pt(px(sidebar::TITLEBAR_TOP))
                .debug_selector(|| "tab-bar-strip".into())
                .when(cfg!(windows), |d| d.overflow_hidden())
                .child(strip_origin)
                .child(motion::origin_probe(props.track))
                .children(props.chip.map(|bounds| sliding_pill(bounds, theme)))
                .children(strip),
        )
        // The room over the tabs (and the buttons before them) moves the
        // window, as the rest of the bar's does. It runs between the bar's
        // full-height regions, never over them: Windows takes no two of its
        // drag areas in one spot.
        .child(
            window_drag::region("tab-bar-drag-top")
                .debug_selector(|| "tab-bar-drag-top".into())
                .absolute()
                .top_0()
                .left(px(lead))
                .right(px(WINDOW_CONTROLS_W + DRAG_ROOM))
                .h(px(sidebar::TITLEBAR_TOP)),
        )
        .children(window_drag::windows_region("tab-bar-drag-room").map(|r| {
            r.debug_selector(|| "tab-bar-drag-room".into())
                .flex_none()
                .w(px(DRAG_ROOM))
                .h(px(TAB_BAR_H))
                .mr(px(WINDOW_CONTROLS_W))
        }))
        .child(bar_probe)
        .child(follow)
        .children(tab_menu)
        .children(switcher_menu)
        .into_any_element()
}

/// A tab's ⌘N, over the right end of its pill (its parent) and in no one's
/// way: the pill lays out as it does without it, and a press on it is the
/// tab's. It says where it starts through `edge`, for the name under it to
/// have faded out by ([`fading_text`]).
///
/// It starts past the tab's first `lead` (its dot's or icon's box), which a
/// very short name's would reach into otherwise.
fn hotkey_badge(key: &str, hotkey: &str, lead: Pixels, edge: &FadeEdge, theme: &Theme) -> Div {
    let selector = format!("tab-hotkey-{key}");
    let edge = edge.clone();
    div()
        .absolute()
        .top_0()
        .bottom_0()
        .left(px(TAB_PAD_LEFT) + lead)
        .right(px(HOTKEY_PAD_RIGHT))
        .flex()
        .flex_row()
        .items_center()
        .child(
            style::hotkey(hotkey, theme)
                .px_0()
                // Against the right, unless that would start it before the
                // left.
                .ml_auto()
                .relative()
                .debug_selector(move || selector)
                .child(probe(move |b| edge.set(Some(b.left() - px(HOTKEY_GAP))))),
        )
}

/// A tab's name. While the project quits, "Closing…" reads over it
/// instead: the name stays laid out, unseen, so the tab keeps its width.
/// While the tab shows its ⌘N (`fade`), what it says is drawn over the same
/// unseen name, whole and fading out: no "…" of a name cut short beside it.
fn tab_name(tab: &Tab, fade: Option<FadeEdge>, theme: &Theme) -> Div {
    let key = &tab.name;
    let unseen = tab.closing || fade.is_some();
    let fading = fade.map(|edge| {
        let (says, color) = if tab.closing {
            (CLOSING_LABEL.into(), theme.muted)
        } else {
            (tab.label.clone(), theme.text_loud)
        };
        fading_text(says, edge).type_style(Type::BaseMedium).text_color(color)
    });
    let closing = (tab.closing && fading.is_none()).then(|| {
        let selector = format!("tab-closing-label-{key}");
        div()
            .debug_selector(move || selector)
            .absolute()
            .inset_0()
            .flex()
            .items_center()
            .min_w_0()
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .type_style(Type::BaseMedium)
                    .text_color(theme.muted)
                    .child(CLOSING_LABEL),
            )
    });
    let selector = format!("tab-name-{key}");
    div()
        .debug_selector(move || selector)
        .relative()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(TAB_GAP))
        .min_w_0()
        .child(
            div()
                .min_w_0()
                .truncate()
                .type_style(Type::BaseMedium)
                .text_color(theme.text_loud)
                // Not a transparent color, which an emoji would ignore.
                .when(unseen, |d| d.invisible())
                .child(tab.label.clone()),
        )
        .children(closing)
        .children(fading)
}

/// One project's tab (never the New tab: the `+` slot is that): its dot (an
/// `×` while hovered), its name, and its ⌘N over that while ⌘ is held;
/// dragged, it moves to another place in the bar. A shell's tab draws the terminal mark
/// for its dot, and stays put.
fn render_tab<H: SidebarHost>(
    tab: &Tab,
    look: TabLook<'_>,
    menu_anchor: &Anchor,
    layout: &SharedLayout,
    theme: &Theme,
    cx: &mut Context<H>,
) -> Stateful<Div> {
    let TabLook { hovered, rename, hotkey, lifted, pill: pills } = look;
    let editing = rename.is_some();
    // It keeps its width while it's edited, with room for a short name's
    // field.
    let edit_w = layout.borrow().width(&tab.name).clamp(TAB_RENAME_MIN_W, TAB_MAX_W);
    let key = tab.name.clone();
    let selector = format!("tab-{key}");
    let name = tab.name.clone();
    let hover_name = tab.name.clone();
    let menu_name = tab.name.clone();
    let menu_anchor = menu_anchor.clone();
    let drag = TabDrag {
        project: tab.name.clone(),
        label: tab.label.clone(),
        working: tab.working,
        icon: tab.icon.clone(),
    };
    let host = cx.entity().downgrade();
    let layout = layout.clone();
    // As wide as its icon whatever is in it, so the name stays put when the
    // `×` or the spinner takes the icon's place.
    let lead_side = project_menu::mark_side(tab.icon.as_ref());
    let lead = if tab.closing {
        // Not a button: the quit is on its way, and a second won't be sent.
        // A click on it is swallowed (the tab's body still selects it).
        let selector = format!("tab-closing-{key}");
        div()
            .id(SharedString::from(selector.clone()))
            .debug_selector(move || selector)
            .on_click(|_, _, cx| cx.stop_propagation())
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .size(ICON_SIZE_MENU)
            .child(spinner::spinner_sized(
                SharedString::from(format!("tab-closing-spinner-{key}")),
                theme.gray,
                CLOSING_SPINNER,
            ))
            .into_any_element()
    } else if hovered {
        let close_selector = format!("tab-close-{key}");
        let close = tab.name.clone();
        let group = SharedString::from(close_selector.clone());
        let loud = theme.text_loud;
        let hover_fill = theme.background_hover;
        div()
            .id(SharedString::from(close_selector.clone()))
            .debug_selector(move || close_selector.clone())
            .group(group.clone())
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .size(ICON_SIZE_MENU)
            .rounded(px(4.0))
            .cursor_pointer()
            .hover(move |s| s.bg(hover_fill))
            .tooltip(style::tooltip(if tab.shell { "Close Shell" } else { "Close Project" }))
            .child(
                heroicon(icons::X_MARK_MENU)
                    .text_color(theme.gray)
                    .group_hover(group, move |s| s.text_color(loud)),
            )
            .on_click(cx.listener(move |this, _, window, cx| {
                cx.stop_propagation();
                this.sidebar_event(SidebarEvent::CloseTab(close.clone()), window, cx)
            }))
            .into_any_element()
    } else if tab.shell {
        let mark = format!("tab-shell-{key}");
        div()
            .debug_selector(move || mark)
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .size(ICON_SIZE_MENU)
            .child(PaneIcon::of(tab.program, icons::COMMAND_LINE_MENU).draw(ICON_SIZE_MENU, theme.gray))
            .into_any_element()
    } else {
        let dot = format!("tab-dot-{key}");
        div()
            .debug_selector({
                let dot = dot.clone();
                move || dot
            })
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .size(lead_side)
            .child(project_menu::mark(SharedString::from(dot), indicator(tab.working), tab.icon.as_ref(), theme))
            .into_any_element()
    };
    let shell = tab.shell;
    // The name being edited is a field, with no ⌘N over it.
    let hotkey = hotkey.filter(|_| !editing);
    let edge = FadeEdge::default();
    let badge = hotkey.map(|h| hotkey_badge(&key, &h, lead_side, &edge, theme));
    let fade = badge.is_some().then_some(edge);
    let label = match &rename {
        Some(input) => name_field::render(input, "tab-rename", Type::BaseMedium, theme, cx).into_any_element(),
        None => tab_name(tab, fade, theme).into_any_element(),
    };
    div()
        .id(SharedString::from(selector.clone()))
        .debug_selector(move || selector.clone())
        .relative()
        .flex()
        .flex_row()
        .h(px(SLOT_H))
        .p(px(SLOT_PAD))
        .min_w_0()
        .max_w(px(TAB_MAX_W))
        .when(editing, |d| d.flex_none().w(px(edit_w)))
        .when(!editing, |d| d.cursor_pointer())
        // Lifted: its slot draws empty (the ghost has it), its dot too, which
        // the system may be drawing.
        .when(lifted, |d| d.opacity(0.0).child(crate::elements::breathing::cover()))
        .child(
            pill(format!("tab-pill-{key}"), &key, tab.selected, PILL_RADIUS, pills, theme)
                .flex()
                .flex_row()
                .flex_1()
                .items_center()
                .gap(px(TAB_GAP))
                .pl(px(TAB_PAD_LEFT))
                .pr(px(TAB_PAD_RIGHT))
                .overflow_hidden()
                .child(div().flex().flex_none().items_center().justify_center().w(lead_side).child(lead))
                .child(label)
                .children(badge),
        )
        .on_hover(cx.listener(move |this, hovered: &bool, window, cx| {
            this.sidebar_event(SidebarEvent::HoverTab(hover_name.clone(), *hovered), window, cx)
        }))
        // A click selects it, and the second of a double click edits its name.
        .when(!editing, |d| {
            d.on_click(cx.listener(move |this, ev: &ClickEvent, window, cx| {
                let event = if ev.click_count() == 2 {
                    SidebarEvent::RenameTab(name.clone(), NamePlace::Tab)
                } else {
                    SidebarEvent::SwitchTo(name.clone())
                };
                this.sidebar_event(event, window, cx)
            }))
        })
        // Its context menu, at the pointer.
        .when(!editing, |d| {
            d.on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, ev: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    menu_anchor.set(Some(Bounds::new(ev.position, Size::default())));
                    this.sidebar_event(SidebarEvent::OpenTabMenu(menu_name.clone(), NamePlace::Tab), window, cx)
                }),
            )
        })
        // A drag (past gpui's threshold, so a click stays a click) carries
        // the tab; the ghost starts where the tab sits under the pointer. A
        // shell's stays put, and so does one being renamed (a drag in its
        // field selects text).
        .when(!shell && !editing, |d| d.on_drag(drag, move |drag: &TabDrag, offset, window, cx: &mut App| {
            let (label, indicator, icon) = (drag.label.clone(), indicator(drag.working), drag.icon.clone());
            let tab_w = layout.borrow().width(&drag.project);
            let ghost = cx.new(|_| TabGhost { label, indicator, icon, tab_w });
            {
                let mut layout = layout.borrow_mut();
                layout.grab_x = offset.x.as_f32();
                layout.grab_y = offset.y.as_f32();
                let at = window.mouse_position() - offset;
                layout.tab_origin = (at.x.as_f32(), at.y.as_f32());
                layout.ghost = Some(ghost.downgrade());
            }
            let project = drag.project.clone();
            host.update(cx, |this, cx| this.sidebar_event(SidebarEvent::DragTab(project), window, cx))
                .ok();
            ghost
        }))
}

/// A tab's context menu at the pointer, drawn over everything
/// (`deferred`); while open, a press outside it closes it and goes no
/// further.
fn render_tab_menu_layer<H: SidebarHost>(
    menu: &TabMenuProps<'_>,
    anchor: &Anchor,
    theme: &Theme,
    cx: &mut Context<H>,
) -> impl IntoElement {
    // The submenu sits beside the menu inside one placed box, so a press on
    // it is a press on the menu (not outside it, which would dismiss both).
    let submenu = (menu.submenu && !menu.targets.is_empty()).then(|| render_move_submenu(menu, theme, cx));
    let body = div()
        .relative()
        .top(px((1.0 - menu.phase) * motion::SLIDE_PX))
        .opacity(menu.phase)
        .flex()
        .flex_row()
        .items_start()
        .gap_1()
        .min_h_0()
        .child(div().flex().flex_col().w(px(MENU_W)).child(render_tab_menu(menu, theme, cx)))
        .children(submenu);
    let placed = placed(anchor, body).gap(CONTEXT_GAP);
    let placed = if menu.open {
        placed.on_dismiss(cx.listener(|this, _: &MouseDownEvent, window, cx| {
            this.sidebar_event(SidebarEvent::CloseTabMenu, window, cx)
        }))
    } else {
        placed
    };
    deferred(placed).with_priority(1)
}

/// The context menu's rows: Close Project, then Close All Other Projects
/// (dimmed while there is no other tab), a rule, Rename Project, and Move to
/// Window (dimmed with nowhere to go), on the menus' raised fill. A shell's is
/// Rename Tab alone.
fn render_tab_menu<H: SidebarHost>(menu: &TabMenuProps<'_>, theme: &Theme, cx: &mut Context<H>) -> impl IntoElement {
    let rows = TabMenuRow::listed(menu.shell).iter().copied().flat_map(|row| {
        let id = SharedString::from(row.selector());
        let rule = (row == TabMenuRow::Rename && !menu.shell).then(|| project_menu::divider(theme).into_any_element());
        let disabled = match row {
            TabMenuRow::CloseProject => false,
            TabMenuRow::CloseOthers => !menu.can_close_others,
            TabMenuRow::Rename => !menu.can_rename,
            TabMenuRow::MoveToWindow => menu.targets.is_empty(),
        };
        let element = if disabled {
            project_menu::disabled_text_row(id.clone(), id, row.label(menu.shell), theme).into_any_element()
        } else if row == TabMenuRow::MoveToWindow {
            let lit = menu.highlight == Some(row) || menu.submenu;
            let row = project_menu::text_row(id.clone(), id, row.label(menu.shell), lit, theme)
                .child(heroicon(icons::CHEVRON_RIGHT_MENU).flex_none().text_color(theme.gray))
                .on_click(cx.listener(|this, _, window, cx| {
                    this.sidebar_event(SidebarEvent::OpenTabSubmenu, window, cx)
                }));
            on_row_hover("tab-context-move-hover", SidebarEvent::OpenTabSubmenu, row, cx).into_any_element()
        } else {
            let project = menu.project.to_string();
            let place = menu.place;
            let hover_id = SharedString::from(format!("{}-hover", row.selector()));
            let row = project_menu::text_row(id.clone(), id, row.label(menu.shell), menu.highlight == Some(row), theme)
                .on_click(cx.listener(move |this, _, window, cx| {
                    let event = match row {
                        TabMenuRow::CloseOthers => SidebarEvent::CloseOtherTabs(project.clone()),
                        TabMenuRow::Rename => SidebarEvent::RenameTab(project.clone(), place),
                        _ => SidebarEvent::CloseTab(project.clone()),
                    };
                    this.sidebar_event(event, window, cx)
                }));
            on_row_hover(hover_id, SidebarEvent::CloseTabSubmenu, row, cx).into_any_element()
        };
        rule.into_iter().chain(std::iter::once(element))
    });
    div()
        .id("tab-context-menu")
        .debug_selector(|| "tab-context-menu".into())
        .flex()
        .flex_col()
        .px_1()
        .py_1()
        .rounded(px(NAV_RADIUS))
        .bg(theme.raised.blend(theme.search))
        .text_color(theme.foreground)
        .occlude()
        .children(rows)
}

/// `row` in a wrapper that sends `event` when the pointer enters it (the
/// row's own hover drives its fill fade, and an element has one).
fn on_row_hover<H: SidebarHost>(
    id: impl Into<SharedString>,
    event: SidebarEvent,
    row: impl IntoElement,
    cx: &mut Context<H>,
) -> Stateful<Div> {
    let id: SharedString = id.into();
    div()
        .id(id)
        .flex()
        .flex_col()
        .on_hover(cx.listener(move |this, hovered: &bool, window, cx| {
            if *hovered {
                this.sidebar_event(event.clone(), window, cx)
            }
        }))
        .child(row)
}

/// The Move to Window submenu, beside the menu at its row: a row per other
/// window (its title), then New Window.
fn render_move_submenu<H: SidebarHost>(menu: &TabMenuProps<'_>, theme: &Theme, cx: &mut Context<H>) -> impl IntoElement {
    let rows = menu.targets.iter().enumerate().map(|(ix, target)| {
        let id = SharedString::from(format!("tab-move-{ix}"));
        let project = menu.project.to_string();
        let to = target.window;
        project_menu::text_row(id.clone(), id, target.label.clone(), menu.sub_highlight == Some(ix), theme).on_click(
            cx.listener(move |this, _, window, cx| {
                this.sidebar_event(SidebarEvent::MoveTab(project.clone(), to), window, cx)
            }),
        )
    });
    div()
        .id("tab-move-menu")
        .debug_selector(|| "tab-move-menu".into())
        .mt(px(MOVE_ROW_Y - 4.0))
        .flex()
        .flex_col()
        .w(px(SUBMENU_W))
        .px_1()
        .py_1()
        .rounded(px(NAV_RADIUS))
        .bg(theme.raised.blend(theme.search))
        .text_color(theme.foreground)
        .occlude()
        .children(rows)
}

/// The `+` slot as one frame draws it.
struct PlusSlot<'a> {
    /// The window's New tab, while it has one: the slot is that tab.
    new_tab: Option<&'a Tab>,
    /// The New tab's ⌘N while ⌘ is held.
    hotkey: Option<String>,
    /// How far it has turned into the New tab (0 a `+`, 1 the New tab).
    phase: f32,
    pill: PillLook<'a>,
}

/// How wide the `+` slot draws `phase` of the way into the New tab whose
/// label is `label_w` wide: a square at 0; the `×`, the label and a tab's
/// right padding at 1.
pub(crate) fn plus_slot_w(phase: f32, label_w: f32) -> f32 {
    let open = PLUS_LABEL_X + label_w + TAB_PAD_RIGHT + SLOT_PAD;
    PLUS_SLOT_W + (open - PLUS_SLOT_W) * phase
}

/// What the `+` slot draws its fill on: a toolbar button in the middle of the
/// slot while it is a lone `+`, a tab's pill once it is the New tab.
#[derive(Debug, Clone, Copy, PartialEq)]
struct PlusShape {
    /// The room round it, in the slot.
    pad: f32,
    radius: f32,
}

impl PlusShape {
    /// `phase` of the way from the button (0) to the pill (1).
    fn at(phase: f32) -> PlusShape {
        let between = |button: f32, pill: f32| button + (pill - button) * phase;
        PlusShape {
            pad: between(PLUS_PAD, SLOT_PAD),
            radius: between(TOOLBAR_BUTTON_RADIUS, PILL_RADIUS),
        }
    }

    fn height(self) -> f32 {
        SLOT_H - 2.0 * self.pad
    }
}

/// The `+` slot: a 20pt Heroicons `plus` in a toolbar button, opening the New
/// tab, which it turns into ([`PlusMorph`]): the `+` turned 45°
/// counterclockwise into its `×`, "New tab" slid out to the right of it, the
/// button grown into a tab's pill ([`PlusShape`]). The lone `+` hovers and
/// presses in its button alone; the New tab takes a press anywhere in its
/// slot, as a project's tab does.
fn plus_tab<H: SidebarHost>(
    plus: PlusSlot<'_>,
    layout: &SharedLayout,
    theme: &Theme,
    cx: &mut Context<H>,
) -> Stateful<Div> {
    let PlusSlot { new_tab, hotkey, phase, pill: pills } = plus;
    let open = new_tab.is_some();
    let selected = new_tab.is_some_and(|t| t.selected);
    let label_w = layout.borrow().plus_label_w.unwrap_or(PLUS_LABEL_W_GUESS);
    let loud = theme.text_loud;
    let hover_fill = theme.background_hover;
    let shape = PlusShape::at(phase);
    let rest_x = (PLUS_SLOT_W - PLUS_CLOSE_BOX) / 2.0;
    let (id, selector) = if open { ("tab-new-tab", "tab-new-tab") } else { ("tab-plus", "tab-plus") };

    // The one glyph, turning: a `+` turned 45° is an `×`.
    let glyph = heroicon(icons::PLUS)
        .with_transformation(Transformation::rotate(radians(-FRAC_PI_4 * phase)))
        .text_color(if open { theme.gray } else { theme.icon });
    let close_group = SharedString::from("tab-close-new-tab");
    let glyph = if open {
        glyph.group_hover(close_group.clone(), move |s| s.text_color(loud))
    } else {
        glyph.group_hover("tab-plus", move |s| s.text_color(loud))
    };
    // Its box, from the lone `+`'s middle to where a tab's `×` is: the New
    // tab's hovers as a project tab's does.
    let close_box = div()
        .id("tab-close-new-tab")
        .absolute()
        .left(px(rest_x + (PLUS_CLOSE_X - rest_x) * phase - shape.pad))
        .top(px((shape.height() - PLUS_CLOSE_BOX) / 2.0))
        .flex()
        .items_center()
        .justify_center()
        .size(px(PLUS_CLOSE_BOX))
        .rounded(px(4.0))
        .child(glyph)
        .when(open, |d| {
            d.debug_selector(|| "tab-close-new-tab".into())
                .group(close_group)
                .cursor_pointer()
                .hover(move |s| s.bg(hover_fill))
                .tooltip(style::tooltip("Close tab"))
                .on_click(cx.listener(|this, _, window, cx| {
                    cx.stop_propagation();
                    this.sidebar_event(SidebarEvent::CloseTab(NEW_TAB.into()), window, cx)
                }))
        });

    // Its ⌘N, over the end of the label as a project tab's is over its name,
    // and in with it.
    let edge = FadeEdge::default();
    let badge = hotkey.map(|h| hotkey_badge("new-tab", &h, ICON_SIZE_MENU, &edge, theme).opacity(phase));
    let fade = badge.is_some().then_some(edge);

    // "New tab", at its natural width, sliding out from under
    // the `×`: clipped where the `×` ends and at the tab's edge.
    // Drawn (clipped out of sight) from the click on, so it has its width
    // before it shows.
    let label = (open || phase > 0.0).then(|| {
        let measure = {
            let layout = layout.clone();
            canvas(
                move |b, window, _| {
                    let w = b.size.width.as_f32();
                    let mut layout = layout.borrow_mut();
                    if layout.plus_label_w != Some(w) {
                        layout.plus_label_w = Some(w);
                        // The slot was drawn at the last width it knew.
                        crate::frame_trace::request(window, "plus-label");
                    }
                },
                |_, _, _, _| {},
            )
            .absolute()
            .top_0()
            .left_0()
            .size_full()
        };
        let text = div()
            .relative()
            .left(px(-label_w * (1.0 - phase)))
            .flex()
            .flex_row()
            .flex_none()
            .items_center()
            .h(px(shape.height()))
            .opacity(phase)
            .child(
                div()
                    .relative()
                    .flex_none()
                    .whitespace_nowrap()
                    .type_style(Type::BaseMedium)
                    .text_color(theme.text_loud)
                    .child(div().when(fade.is_some(), |d| d.invisible()).child(NEW_TAB_LABEL))
                    .children(fade.map(|edge| fading_text(NEW_TAB_LABEL, edge))),
            )
            .child(measure);
        div()
            .debug_selector(|| "tab-new-tab-label".into())
            .absolute()
            .flex()
            .flex_row()
            .top_0()
            .bottom_0()
            .left(px(PLUS_LABEL_X - shape.pad))
            .right_0()
            .overflow_hidden()
            .child(text)
    });

    div()
        .id(id)
        .debug_selector(move || selector.into())
        .flex_none()
        .w(px(plus_slot_w(phase, label_w)))
        .h(px(SLOT_H))
        .p(px(shape.pad))
        .when(open, |d| {
            d.cursor_pointer().on_click(cx.listener(|this, _, window, cx| {
                this.sidebar_event(SidebarEvent::SwitchTo(NEW_TAB.into()), window, cx)
            }))
        })
        .child(
            pill("tab-pill-new-tab".into(), NEW_TAB, selected, shape.radius, pills, theme)
                .group("tab-plus")
                .w_full()
                .overflow_hidden()
                .when(!open, |d| {
                    d.cursor_pointer().tooltip(style::tooltip(NEW_TAB_LABEL)).on_click(cx.listener(
                        |this, _, window, cx| this.sidebar_event(SidebarEvent::NewTab, window, cx),
                    ))
                })
                .children(badge)
                .children(label)
                .child(close_box),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn move_to_window_numbers_a_repeated_title() {
        let titles = ["pa", "pb", "pa", "pa"].map(String::from).to_vec();
        assert_eq!(distinct_labels(titles), ["pa", "pb", "pa (2)", "pa (3)"]);
    }

    #[test]
    fn the_tabs_keep_figmas_gap_past_the_lights() {
        if crate::keys::MAC {
            assert_eq!(LEAD_X, 101.0, "the real lights end at 81, Figma's 20pt past them");
        } else {
            assert_eq!(LEAD_X, 20.0, "no lights on Linux: Figma's 20pt from the edge");
        }
    }

    #[test]
    fn the_tab_menu_steps_over_the_rows_it_can_run() {
        let mut m = TabMenu::default();
        let now = Instant::now();
        m.open("alpha", now);
        assert!(m.is_open());
        assert_eq!(m.project(), Some("alpha"));
        assert_eq!(m.highlight(), None, "a right-click lights no row");
        m.step(1, |_| true);
        assert_eq!(m.highlight(), Some(TabMenuRow::CloseProject));
        m.step(1, |_| true);
        assert_eq!(m.highlight(), Some(TabMenuRow::CloseOthers));
        m.step(1, |_| true);
        assert_eq!(m.highlight(), Some(TabMenuRow::Rename));
        m.step(1, |_| true);
        assert_eq!(m.highlight(), Some(TabMenuRow::MoveToWindow));
        m.step(1, |_| true);
        assert_eq!(m.highlight(), Some(TabMenuRow::CloseProject), "wraps");
        // The only tab, in the only window: Close All Other Projects and
        // Move to Window are skipped.
        let only = |r: TabMenuRow| r == TabMenuRow::CloseProject;
        m.step(1, only);
        assert_eq!(m.highlight(), Some(TabMenuRow::CloseProject));
        // The submenu opens on its first row and steps, wrapping.
        m.open_submenu(Some(0));
        assert_eq!((m.highlight(), m.submenu_open()), (Some(TabMenuRow::MoveToWindow), true));
        m.step_submenu(1, 2);
        m.step_submenu(1, 2);
        assert_eq!(m.sub_highlight(), Some(0), "wraps");
        m.close_submenu();
        assert_eq!((m.submenu_open(), m.sub_highlight()), (false, None));
        m.close(now);
        assert!(!m.is_open());
        assert_eq!(m.project(), Some("alpha"), "kept while it fades");
        assert_eq!(m.phase(now, true), None, "closed at once under Reduce Motion");
    }

    #[test]
    fn a_project_tabs_dot_is_loaded() {
        assert_eq!(indicator(false), ProjectIndicator::LoadedIdle);
        assert_eq!(indicator(true), ProjectIndicator::Working);
    }

    #[test]
    fn the_plus_turns_into_the_new_tab_on_the_motion_curve() {
        let t0 = Instant::now();
        let mut m = PlusMorph::default();
        assert_eq!(m.phase(false, t0, false), 0.0, "a lone +");
        m.animate(true, t0);
        assert_eq!(m.phase(true, t0, false), 0.0, "starts as the +");
        assert!(m.animating(true, t0, false));
        let mid = t0 + motion::TAB_MORPH / 2;
        let at = m.phase(true, mid, false);
        assert!((at - motion::ease_out_expo(0.5)).abs() < 1e-4, "{at}");
        let end = t0 + motion::TAB_MORPH;
        assert_eq!(m.phase(true, end, false), 1.0);
        assert!(!m.animating(true, end, false));
        // Its `×`: back the same way.
        m.animate(false, end);
        assert_eq!(m.phase(false, end, false), 1.0, "starts as the New tab");
        assert!(m.phase(false, end + motion::TAB_MORPH / 2, false) < 0.5);
        assert_eq!(m.phase(false, end + motion::TAB_MORPH, false), 0.0);
    }

    #[test]
    fn a_new_tab_that_comes_or_goes_unturned_is_drawn_where_it_ends() {
        let t0 = Instant::now();
        let mut m = PlusMorph::default();
        m.animate(true, t0);
        // A project picked on it took its place: the `+` is just back.
        assert_eq!(m.phase(false, t0, false), 0.0);
        assert!(!m.animating(false, t0, false));
        // Reduce Motion: every turn is at its end at once.
        m.animate(false, t0);
        assert_eq!(m.phase(false, t0, true), 0.0);
        m.animate(true, t0);
        assert_eq!(m.phase(true, t0, true), 1.0);
        assert!(!m.animating(true, t0, true));
    }

    #[test]
    fn the_plus_slot_widens_from_its_square_to_fit_the_label() {
        assert_eq!(plus_slot_w(0.0, 60.0), 48.0, "a square slot");
        let open = 4.0 + 12.0 + 16.0 + 8.0 + 60.0 + 16.0 + 4.0;
        assert_eq!(plus_slot_w(1.0, 60.0), open, "a tab's slot, its paddings and gaps");
        assert_eq!(plus_slot_w(0.5, 60.0), (48.0 + open) / 2.0);
    }

    #[test]
    fn the_plus_button_grows_into_a_tabs_pill() {
        let button = PlusShape::at(0.0);
        assert_eq!((button.pad, button.height(), button.radius), (8.0, 32.0, 8.0), "a toolbar button");
        let pill = PlusShape::at(1.0);
        assert_eq!((pill.pad, pill.height(), pill.radius), (4.0, 40.0, 20.0), "fully round, as a tab's");
        let half = PlusShape::at(0.5);
        assert_eq!((half.pad, half.height(), half.radius), (6.0, 36.0, 14.0), "between the two");
    }
}
