//! The machine switcher (`ms-switcher-ui`, plan `Plans/desktop-machine-switcher.md`
//! section 7): the button at the tab bar's left, right after the traffic
//! lights, that names the window's machine, and its menu of machines.
//!
//! Figma: `2952:13153` (closed, Dark), `2952:33504` (open, Dark) and the
//! component sheet `2952:26308` (Light: rest, open, and the three dots).
//!
//! **The button** is 28pt tall: the machine's status dot (a 16pt disc in a
//! 20pt slot), its name (Base Medium, at most [`NAME_MAX_W`] then an
//! ellipsis) and Heroicons' `chevron-up-down`, 4pt padding and gap, 6pt
//! corners. At rest it has no fill; hovered, the tab `×`'s hover fill;
//! pressed or while its menu is open, `surface/depth-20` (a gray pill). It
//! takes keyboard focus (Space or Return opens the menu) and draws the app's
//! focus ring. Below [`NARROW_W`] the name goes (the tooltip still says it).
//!
//! **When it shows** (plan 3.4) is app-wide: in every window while the
//! app's machine registry holds a remote, or the window is on one
//! ([`MachineSwitcher::slide`] is told which). It never hides while its menu
//! shows: the hide waits for the menu to close. It slides in and out (the
//! tabs move by its width) on the motion curve over [`motion::TAB_MORPH`],
//! at once under Reduce Motion. While it's hidden nothing of it is drawn,
//! so the bar is as it was before the switcher.
//!
//! **The menu** hangs 4pt under the button, left edges aligned: a "Local"
//! header and This Mac's row, a rule, "Remote machines" and one row per
//! remote ([`rows`]: newest first, held ones never dropped), a rule, and
//! Connect to remote. Each machine row is its dot (green connected or This
//! Mac, yellow connecting, red can't connect, a hollow ring for a recent
//! machine not connected), its name, "Offline" when Tailscale says it is
//! (since when is the row's tooltip), and a check on the window's machine.
//! ↑/↓ move over the rows and Connect to remote (wrapping), Return picks,
//! Esc closes it and gives focus back, and a letter jumps to the next
//! machine whose name starts with it. A right-click on a row opens its menu
//! ([`RowAction`]): Open in New Window, then Disconnect (a held remote) or
//! Remove from Recents (one that isn't).
//!
//! What a pick does (plan 3.2) is the window's: see
//! `ShelbiWindow::pick_machine`.

use std::cell::Cell;
use std::rc::Rc;
use std::time::Instant;

use gpui::{
    canvas, deferred, div, prelude::*, px, AnyElement, Bounds, Context, Div, FocusHandle, Hsla, MouseButton,
    MouseDownEvent, Role, SharedString, Size, Stateful,
};
use chrono::{DateTime, Utc};
use shelbi_app::launch::machine_rows::OFFLINE_WORD;
use shelbi_app::launch::machines::{Dot, MachineId, MachineNames, MachineStatus};
use shelbi_app::launch::recent::RecentMachine;
use shelbi_state::tailnet::Offline;

use super::sidebar::{SidebarEvent, SidebarHost};
use crate::assets::{heroicon, icons, ICON_SIZE_MENU};
use crate::elements::placed::placed;
use crate::theme::motion;
use crate::theme::style::{self, Anchor, Type, Typography};
use crate::theme::Theme;

/// The button's height.
pub const BUTTON_H: f32 = 28.0;
/// The button's padding and the gap between its pieces.
const BUTTON_PAD: f32 = 4.0;
/// The button's corners.
const BUTTON_RADIUS: f32 = 6.0;
/// The slot a dot or the chevron sits in.
const ICON_SLOT: f32 = 20.0;
/// The widest the button's name grows before it truncates.
pub const NAME_MAX_W: f32 = 160.0;
/// The room after the button, before the first tab's slot: the button is as
/// far from the first pill as the pills are from each other.
pub const TRAIL: f32 = crate::views::tab_bar::SLOT_PAD;
/// Below this window width the button drops its name: dot and chevron.
pub const NARROW_W: f32 = 480.0;
/// The button's width before it has painted (`mac1`, near enough for a
/// frame of the slide).
const SLOT_W_GUESS: f32 = 94.0;

/// The menu's width, and the widest it grows for a long name.
pub const MENU_W: f32 = 236.0;
const MENU_MAX_W: f32 = 320.0;
const MENU_RADIUS: f32 = 12.0;
/// The menu's vertical padding.
const MENU_PAD_Y: f32 = 8.0;
/// A machine row's height and side padding.
pub const ROW_H: f32 = 36.0;
const ROW_PAD_X: f32 = 16.0;
/// A row's gap between its dot, name and check.
const ROW_GAP: f32 = 8.0;
/// A row's menu's width.
const ROW_MENU_W: f32 = 200.0;

/// The menu's headers.
pub const LOCAL_HEADER: &str = "Local";
pub const REMOTE_HEADER: &str = "Remote machines";
/// The menu's last row.
pub const CONNECT_LABEL: &str = "Connect to remote";

/// One machine in the menu: This Mac or a remote, its name, and whether the
/// window is on it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MachineRow {
    pub id: MachineId,
    pub name: String,
    pub current: bool,
}

/// The menu's machines: This Mac first (named `local`), then the remotes,
/// newest first. `recents` is the store's order (plan 2.6: by recency,
/// never by status, so rows don't jump); a `held` machine the store doesn't
/// list yet (its connect is being remembered off the UI thread) is newer
/// than any of them, so it goes first among the remotes. A remote the window
/// is on but that is neither (its connect not yet asked) is listed too, so
/// the window's machine always has its row. `current` is the window's.
pub fn rows(current: &MachineId, local: &str, held: &[String], recents: &[RecentMachine]) -> Vec<MachineRow> {
    let mut hosts: Vec<&str> = Vec::new();
    let recent: Vec<&str> = recents.iter().map(|m| m.host.as_str()).collect();
    for host in held.iter().map(String::as_str).filter(|h| !recent.contains(h)) {
        if !hosts.contains(&host) {
            hosts.push(host);
        }
    }
    if let MachineId::Host(host) = current {
        if !hosts.contains(&host.as_str()) && !recent.contains(&host.as_str()) {
            hosts.insert(0, host);
        }
    }
    for host in recent {
        if !hosts.contains(&host) {
            hosts.push(host);
        }
    }
    let names = MachineNames::new(local, hosts.iter().copied());
    std::iter::once(MachineId::Local)
        .chain(hosts.iter().map(|h| MachineId::Host(h.to_string())))
        .map(|id| MachineRow {
            name: names.name(&id),
            current: &id == current,
            id,
        })
        .collect()
}

/// What the keyboard can be on in the menu: a machine's row (its index in
/// the rows) or Connect to remote. Headers and rules are skipped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuItem {
    Machine(usize),
    Connect,
}

/// A machine row's context menu's rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowAction {
    /// Open a new window on the machine (connecting it if it needs to).
    OpenInNewWindow,
    /// Let the machine go (plan 3.3): every window on it goes home.
    Disconnect,
    /// Forget a recent machine, and its sessions with it.
    RemoveFromRecents,
}

impl RowAction {
    pub fn label(self) -> &'static str {
        match self {
            RowAction::OpenInNewWindow => "Open in New Window",
            RowAction::Disconnect => "Disconnect",
            RowAction::RemoveFromRecents => "Remove from Recents",
        }
    }

    pub fn selector(self) -> &'static str {
        match self {
            RowAction::OpenInNewWindow => "machine-row-menu-new-window",
            RowAction::Disconnect => "machine-row-menu-disconnect",
            RowAction::RemoveFromRecents => "machine-row-menu-forget",
        }
    }
}

/// What a machine's row menu offers: Open in New Window, then Disconnect
/// for a remote that is `held`, Remove from Recents for one that isn't
/// (never for This Mac).
pub fn row_actions(id: &MachineId, held: bool) -> Vec<RowAction> {
    match id {
        MachineId::Local => vec![RowAction::OpenInNewWindow],
        MachineId::Host(_) if held => vec![RowAction::OpenInNewWindow, RowAction::Disconnect],
        MachineId::Host(_) => vec![RowAction::OpenInNewWindow, RowAction::RemoveFromRecents],
    }
}

/// What a dot looks like: the Heroicons drawing and its color.
pub fn dot_drawing(dot: Dot, theme: &Theme) -> (crate::assets::Icon, Hsla) {
    match dot {
        Dot::Green => (icons::CIRCLE_SOLID_MENU, theme.icon_green),
        Dot::Yellow => (icons::CIRCLE_SOLID_MENU, theme.icon_yellow),
        Dot::Red => (icons::CIRCLE_SOLID_MENU, theme.icon_red),
        Dot::Hollow => (icons::CIRCLE_MENU, theme.gray),
    }
}

/// How a machine's state reads aloud and in the tooltip: "connected",
/// "connecting", "can't connect", "not connected", "offline, last seen 2h
/// ago"; This Mac is "this Mac". `offline` is what Tailscale says about a
/// machine that isn't held.
pub fn spoken(id: &MachineId, status: &MachineStatus, offline: Option<Offline>, now: DateTime<Utc>) -> String {
    match id {
        MachineId::Local => "this Mac".into(),
        MachineId::Host(_) => status.spoken_at(offline, now),
    }
}

/// What an offline machine's row says when the pointer rests on it.
pub fn offline_tooltip(offline: Offline, now: DateTime<Utc>) -> String {
    match offline.last_seen {
        _ if offline.expired => "Its Tailscale key has expired".into(),
        Some(seen) => format!("Last seen {} on Tailscale", shelbi_state::tailnet::ago(seen, now)),
        None => "Tailscale says it’s offline".into(),
    }
}

/// The button's accessibility label (plan 7.4):
/// "Machine: devbox, reconnecting. Switch machine".
pub fn button_label(name: &str, said: &str) -> String {
    format!("Machine: {name}, {said}. Switch machine")
}

/// The button's tooltip: the machine and its state, "devbox (connected)".
/// On a remote whose user is known it names who and where,
/// "jlong@devbox (connected)": the one place the far user shows in the
/// window (the sidebar's old `user@host` badge is gone, plan open
/// question 10).
pub fn tooltip_text(name: &str, address: Option<&str>, said: &str) -> String {
    format!("{} ({said})", address.unwrap_or(name))
}

/// A row's accessibility label: "devbox, can't connect", and
/// "mac1, this Mac, current" for the window's machine.
pub fn row_label(row: &MachineRow, said: &str) -> String {
    if row.current {
        format!("{}, {said}, current", row.name)
    } else {
        format!("{}, {said}", row.name)
    }
}

/// A machine row's context menu, while it shows.
#[derive(Debug, Clone)]
struct RowMenu {
    machine: MachineId,
    actions: Vec<RowAction>,
    highlight: Option<usize>,
}

/// The switcher's state, owned by the window: its menu (open or closed and
/// when that last changed, its rows as they were when it opened, the
/// keyboard's row), a row's context menu, its slide in and out of the bar,
/// and where focus was before the menu took it.
pub struct MachineSwitcher {
    open: bool,
    changed: Option<Instant>,
    rows: Vec<MachineRow>,
    highlight: Option<MenuItem>,
    row_menu: Option<RowMenu>,
    /// Where the button painted: the menu's anchor.
    pub anchor: Anchor,
    /// Where the pointer was when a row was right-clicked.
    pub row_menu_anchor: Anchor,
    /// Shown in the bar (`None` before the first frame decides, so a window
    /// opening with it shown doesn't slide it in).
    shown: Option<bool>,
    slid: Option<Instant>,
    /// The slot's width as it last painted (the slide's full width).
    width: Rc<Cell<Option<f32>>>,
    /// The focus the menu took, given back when it closes without a pick.
    pub focus_before: Option<FocusHandle>,
}

impl Default for MachineSwitcher {
    fn default() -> Self {
        Self::new()
    }
}

impl MachineSwitcher {
    pub fn new() -> MachineSwitcher {
        MachineSwitcher {
            open: false,
            changed: None,
            rows: Vec::new(),
            highlight: None,
            row_menu: None,
            anchor: Anchor::default(),
            row_menu_anchor: Anchor::default(),
            shown: None,
            slid: None,
            width: Rc::new(Cell::new(None)),
            focus_before: None,
        }
    }

    pub fn is_open(&self) -> bool {
        self.open
    }

    /// The rows the menu opened with.
    pub fn rows(&self) -> &[MachineRow] {
        &self.rows
    }

    pub fn highlight(&self) -> Option<MenuItem> {
        self.highlight
    }

    /// Open the menu on `rows`. `keyboard`: the keys opened it, so the
    /// window's machine is lit; a click lights nothing.
    pub fn open(&mut self, rows: Vec<MachineRow>, keyboard: bool, now: Instant) {
        if !self.open {
            self.changed = Some(now);
        }
        self.highlight = keyboard
            .then(|| rows.iter().position(|r| r.current).map(MenuItem::Machine))
            .flatten();
        self.rows = rows;
        self.open = true;
        self.row_menu = None;
    }

    /// Close the menu (and a row's menu with it). Its rows stay while it
    /// fades.
    pub fn close(&mut self, now: Instant) {
        if self.open {
            self.open = false;
            self.changed = Some(now);
        }
        self.row_menu = None;
        self.highlight = None;
    }

    /// The menu's items in keyboard order: each machine, then Connect.
    fn items(&self) -> Vec<MenuItem> {
        (0..self.rows.len())
            .map(MenuItem::Machine)
            .chain(std::iter::once(MenuItem::Connect))
            .collect()
    }

    /// Move the keyboard's row by `delta`, wrapping; from none, ↓ lands on
    /// the first row and ↑ on the last.
    pub fn step(&mut self, delta: isize) {
        let items = self.items();
        let n = items.len() as isize;
        let at = match self.highlight.and_then(|h| items.iter().position(|i| *i == h)) {
            Some(ix) => (ix as isize + delta).rem_euclid(n),
            None if delta < 0 => n - 1,
            None => 0,
        };
        self.highlight = Some(items[at as usize]);
    }

    /// Type-ahead: light the next machine (after the lit one, wrapping)
    /// whose name starts with `ch`, ignoring case. `false` when none does.
    pub fn type_ahead(&mut self, ch: char) -> bool {
        let n = self.rows.len();
        if n == 0 {
            return false;
        }
        let from = match self.highlight {
            Some(MenuItem::Machine(ix)) => ix + 1,
            _ => 0,
        };
        let lower: String = ch.to_lowercase().collect();
        for k in 0..n {
            let ix = (from + k) % n;
            if self.rows[ix].name.to_lowercase().starts_with(&lower) {
                self.highlight = Some(MenuItem::Machine(ix));
                return true;
            }
        }
        false
    }

    /// Light `item` (the pointer moved onto it).
    pub fn light(&mut self, item: MenuItem) {
        self.highlight = Some(item);
    }

    /// The row `item` names, when it's a machine's.
    pub fn row(&self, item: MenuItem) -> Option<&MachineRow> {
        match item {
            MenuItem::Machine(ix) => self.rows.get(ix),
            MenuItem::Connect => None,
        }
    }

    // ----- a row's menu -----

    /// Open `machine`'s row menu with `actions` (a right-click, its anchor
    /// already set; or the keys, at the lit row).
    pub fn open_row_menu(&mut self, machine: MachineId, actions: Vec<RowAction>, keyboard: bool) {
        self.row_menu = Some(RowMenu {
            machine,
            highlight: keyboard.then_some(0),
            actions,
        });
    }

    pub fn close_row_menu(&mut self) {
        self.row_menu = None;
    }

    pub fn row_menu_open(&self) -> bool {
        self.row_menu.is_some()
    }

    /// The machine whose row menu shows.
    pub fn row_menu_machine(&self) -> Option<&MachineId> {
        self.row_menu.as_ref().map(|m| &m.machine)
    }

    /// The row menu's lit action.
    pub fn row_menu_action(&self) -> Option<RowAction> {
        let menu = self.row_menu.as_ref()?;
        menu.actions.get(menu.highlight?).copied()
    }

    /// Move the row menu's keyboard row by `delta`, wrapping.
    pub fn step_row_menu(&mut self, delta: isize) {
        let Some(menu) = self.row_menu.as_mut() else {
            return;
        };
        let n = menu.actions.len() as isize;
        if n == 0 {
            return;
        }
        let at = match menu.highlight {
            Some(ix) => (ix as isize + delta).rem_euclid(n),
            None if delta < 0 => n - 1,
            None => 0,
        };
        menu.highlight = Some(at as usize);
    }

    // ----- motion -----

    /// How shown the menu is at `now` (0..=1), `None` once a closed one has
    /// finished fading.
    pub fn phase(&self, now: Instant, reduce_motion: bool) -> Option<f32> {
        let t = match self.changed {
            Some(at) if !reduce_motion => now.saturating_duration_since(at).as_secs_f32() / motion::MENU_IN.as_secs_f32(),
            _ => 1.0,
        };
        let eased = motion::ease_out_expo(t.min(1.0));
        if self.open {
            Some(eased)
        } else if t < 1.0 {
            Some(1.0 - eased)
        } else {
            None
        }
    }

    /// Whether the menu is mid-transition at `now`.
    pub fn animating(&self, now: Instant, reduce_motion: bool) -> bool {
        !reduce_motion && self.changed.is_some_and(|at| now.saturating_duration_since(at) < motion::MENU_IN)
    }

    /// Whether the menu still draws at `now` (open, or fading out): the
    /// switcher doesn't hide while it does.
    pub fn menu_showing(&self, now: Instant, reduce_motion: bool) -> bool {
        self.open || self.phase(now, reduce_motion).is_some()
    }

    /// Tell the switcher whether the app `wants` it in the bar now (plan
    /// 3.4), and get how far in it is: 0 (gone: nothing drawn) to 1. It
    /// doesn't leave while its menu still shows. The first answer is taken
    /// as it is (a window opening with it shown draws it in place).
    pub fn slide(&mut self, wants: bool, now: Instant, reduce_motion: bool) -> f32 {
        let wants = wants || self.menu_showing(now, reduce_motion);
        match self.shown {
            None => self.shown = Some(wants),
            Some(shown) if shown != wants => {
                self.shown = Some(wants);
                self.slid = Some(now);
            }
            Some(_) => {}
        }
        let end = if wants { 1.0 } else { 0.0 };
        let t = match self.slid {
            Some(at) if !reduce_motion => now.saturating_duration_since(at).as_secs_f32() / motion::TAB_MORPH.as_secs_f32(),
            _ => 1.0,
        };
        if t >= 1.0 {
            return end;
        }
        let eased = motion::ease_out_expo(t);
        if wants {
            eased
        } else {
            1.0 - eased
        }
    }

    /// Whether the slide is mid-way at `now`: draw another frame.
    pub fn sliding(&self, now: Instant, reduce_motion: bool) -> bool {
        !reduce_motion && self.slid.is_some_and(|at| now.saturating_duration_since(at) < motion::TAB_MORPH)
    }
}

/// One machine row as a frame draws it: the row, its dot, what it says aloud,
/// and the tooltip of one that is offline.
pub struct RowLook<'a> {
    pub row: &'a MachineRow,
    pub dot: Dot,
    pub said: String,
    pub offline: Option<String>,
}

/// The menu, as one frame draws it.
pub struct MenuProps<'a> {
    pub rows: Vec<RowLook<'a>>,
    pub highlight: Option<MenuItem>,
    /// 0 (hidden) to 1, eased.
    pub phase: f32,
    /// Open, not fading: only an open menu takes the window's presses.
    pub open: bool,
    /// A row's context menu: its machine, actions and lit one.
    pub row_menu: Option<(MachineId, Vec<RowAction>, Option<RowAction>)>,
    /// Where a right-click on a row lands (the row menu's anchor).
    pub row_menu_anchor: Anchor,
}

/// The switcher, as one frame of the tab bar draws it.
pub struct SwitcherProps<'a> {
    pub switcher: &'a MachineSwitcher,
    /// The button's keyboard focus (the window's).
    pub focus: &'a FocusHandle,
    /// The window's machine's name, dot and state said aloud.
    pub name: String,
    /// Who and where on a remote whose listing named its user
    /// (`jlong@devbox`), for the tooltip; `None` on this Mac.
    pub address: Option<String>,
    pub dot: Dot,
    pub said: String,
    /// How far into the bar it is ([`MachineSwitcher::slide`]).
    pub phase: f32,
    /// The window is narrow: no name.
    pub narrow: bool,
    /// The button has keyboard focus.
    pub focused: bool,
    pub menu: Option<MenuProps<'a>>,
}

/// The switcher's slot in the bar (the button and the room after it),
/// clipped to its share while it slides. `None` when it's out.
pub fn render_slot<H: SidebarHost>(props: &SwitcherProps<'_>, theme: &Theme, cx: &mut Context<H>) -> Option<AnyElement> {
    if props.phase <= 0.0 {
        return None;
    }
    let width = props.switcher.width.clone();
    let measure = canvas(move |b, _, _| width.set(Some(b.size.width.as_f32())), |_, _, _, _| {})
        .absolute()
        .top_0()
        .left_0()
        .size_full();
    let inner = div()
        .relative()
        .flex()
        .flex_row()
        .flex_none()
        .items_center()
        .h(px(crate::views::tab_bar::TAB_BAR_H))
        .pt(px(crate::views::sidebar::TITLEBAR_TOP))
        .pr(px(TRAIL))
        .child(render_button(props, theme, cx))
        .child(measure);
    let full = props.switcher.width.get().unwrap_or(SLOT_W_GUESS);
    Some(
        div()
            .debug_selector(|| "machine-switcher-slot".into())
            .flex()
            .flex_none()
            .h(px(crate::views::tab_bar::TAB_BAR_H))
            .overflow_hidden()
            .when(props.phase < 1.0, |d| d.w(px(full * props.phase)).opacity(props.phase))
            .child(inner)
            .into_any_element(),
    )
}

/// The button: dot, name, chevron.
fn render_button<H: SidebarHost>(props: &SwitcherProps<'_>, theme: &Theme, cx: &mut Context<H>) -> Stateful<Div> {
    let (icon, color) = dot_drawing(props.dot, theme);
    let open = props.menu.as_ref().is_some_and(|m| m.open);
    let hover = theme.background_hover;
    let pressed = theme.surface_depth_20;
    let label = button_label(&props.name, &props.said);
    let tooltip = tooltip_text(&props.name, props.address.as_deref(), &props.said);
    let anchor = style::anchor_probe(&props.switcher.anchor);
    // The app's focus ring, inside the button's edge (the slot clips
    // whatever lies outside it while it slides).
    let ring = props.focused.then(|| {
        div()
            .debug_selector(|| "machine-switcher-focus".into())
            .absolute()
            .inset_0()
            .rounded(px(BUTTON_RADIUS))
            .border_1()
            .border_color(theme.focus_ring)
    });
    div()
        .id("machine-switcher")
        .debug_selector(|| "machine-switcher".into())
        .role(Role::Button)
        .aria_label(SharedString::from(label))
        .track_focus(props.focus)
        .relative()
        .flex()
        .flex_row()
        .flex_none()
        .items_center()
        .gap(px(BUTTON_PAD))
        .h(px(BUTTON_H))
        .p(px(BUTTON_PAD))
        .rounded(px(BUTTON_RADIUS))
        .cursor_pointer()
        .when(open, |d| d.bg(pressed))
        .when(!open, |d| d.hover(move |s| s.bg(hover)).active(move |s| s.bg(pressed)))
        .tooltip(style::tooltip(tooltip))
        .child(
            div()
                .debug_selector(|| "machine-switcher-dot".into())
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .size(px(ICON_SLOT))
                .child(heroicon(icon).flex_none().text_color(color)),
        )
        .when(!props.narrow, |d| {
            d.child(
                div()
                    .debug_selector(|| "machine-switcher-name".into())
                    .flex_none()
                    .max_w(px(NAME_MAX_W))
                    .truncate()
                    .type_style(Type::BaseMedium)
                    .text_color(theme.foreground)
                    .child(props.name.clone()),
            )
        })
        .child(
            heroicon(icons::CHEVRON_UP_DOWN)
                .flex_none()
                .size(px(ICON_SLOT))
                .text_color(theme.icon),
        )
        .children(ring)
        .child(anchor)
        .on_key_down(cx.listener(|this, e: &gpui::KeyDownEvent, window, cx| {
            let key = e.keystroke.key.as_str();
            let bare = !e.keystroke.modifiers.modified();
            if bare && matches!(key, "space" | "enter") {
                cx.stop_propagation();
                this.sidebar_event(SidebarEvent::OpenMachineMenuKeys, window, cx);
            }
        }))
        .on_click(cx.listener(|this, _, window, cx| {
            this.sidebar_event(SidebarEvent::ToggleMachineMenu, window, cx)
        }))
}

/// The menu and a row's menu, placed under the button, over everything.
pub fn render_menu_layer<H: SidebarHost>(props: &SwitcherProps<'_>, theme: &Theme, cx: &mut Context<H>) -> Option<AnyElement> {
    let menu = props.menu.as_ref()?;
    let body = div()
        .relative()
        .top(px((1.0 - menu.phase) * motion::SLIDE_PX))
        .opacity(menu.phase)
        .flex()
        .flex_col()
        .min_h_0()
        .child(render_menu(menu, theme, cx));
    let placed_menu = placed(&props.switcher.anchor, body).gap(4.0);
    let placed_menu = if menu.open {
        placed_menu.on_dismiss(cx.listener(|this, _: &MouseDownEvent, window, cx| {
            this.sidebar_event(SidebarEvent::CloseMachineMenu, window, cx)
        }))
    } else {
        placed_menu
    };
    let row_menu = menu
        .row_menu
        .as_ref()
        .filter(|_| menu.open)
        .map(|(machine, actions, lit)| {
            let rows = actions.iter().map(|action| {
                let action = *action;
                let id = SharedString::from(action.selector());
                let machine = machine.clone();
                super::project_menu::text_row(id.clone(), id, action.label(), *lit == Some(action), theme).on_click(
                    cx.listener(move |this, _, window, cx| {
                        this.sidebar_event(SidebarEvent::MachineRowAction(machine.clone(), action), window, cx)
                    }),
                )
            });
            let body = div()
                .id("machine-row-menu")
                .debug_selector(|| "machine-row-menu".into())
                .flex()
                .flex_col()
                .w(px(ROW_MENU_W))
                .px_1()
                .py_1()
                .rounded(px(style::NAV_RADIUS))
                .bg(theme.raised.blend(theme.search))
                .text_color(theme.foreground)
                .occlude()
                .children(rows);
            deferred(
                placed(&props.switcher.row_menu_anchor, body)
                    .gap(super::tab_bar::CONTEXT_GAP)
                    .on_dismiss(cx.listener(|this, _: &MouseDownEvent, window, cx| {
                        this.sidebar_event(SidebarEvent::CloseMachineRowMenu, window, cx)
                    })),
            )
            .with_priority(2)
            .into_any_element()
        });
    Some(
        div()
            .absolute()
            .child(deferred(placed_menu).with_priority(1))
            .children(row_menu)
            .into_any_element(),
    )
}

/// The menu: Local and This Mac, Remote machines and each remote, Connect
/// to remote.
fn render_menu<H: SidebarHost>(menu: &MenuProps<'_>, theme: &Theme, cx: &mut Context<H>) -> Stateful<Div> {
    let header = |id: &'static str, text: &'static str| {
        div()
            .debug_selector(move || id.into())
            .flex_none()
            .py(px(4.0))
            .px(px(ROW_PAD_X))
            .type_style(Type::BaseMedium)
            .text_color(theme.muted)
            .child(text)
    };
    let mut children: Vec<AnyElement> = vec![header("machine-menu-local", LOCAL_HEADER).into_any_element()];
    for (ix, look) in menu.rows.iter().enumerate() {
        if ix == 1 {
            children.push(style::menu_divider(theme).into_any_element());
            children.push(header("machine-menu-remotes", REMOTE_HEADER).into_any_element());
        }
        let lit = menu.highlight == Some(MenuItem::Machine(ix));
        children.push(render_row(ix, look, lit, &menu.row_menu_anchor, theme, cx).into_any_element());
    }
    // With no remote yet, the Remote machines header isn't drawn: it would
    // head nothing.
    children.push(style::menu_divider(theme).into_any_element());
    let lit = menu.highlight == Some(MenuItem::Connect);
    children.push(
        menu_row("machine-menu-connect", lit, theme)
            .role(Role::Button)
            .aria_label(SharedString::from(CONNECT_LABEL))
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .size(px(ICON_SLOT))
                    .child(heroicon(icons::PLUS).size(px(ICON_SLOT)).text_color(theme.icon)),
            )
            .child(div().flex_1().min_w_0().truncate().child(CONNECT_LABEL))
            .on_hover(cx.listener(|this, hovered: &bool, window, cx| {
                if *hovered {
                    this.sidebar_event(SidebarEvent::LightMachineItem(MenuItem::Connect), window, cx)
                }
            }))
            .on_click(cx.listener(|this, _, window, cx| {
                this.sidebar_event(SidebarEvent::ConnectFromSwitcher, window, cx)
            }))
            .into_any_element(),
    );
    div()
        .id("machine-menu")
        .debug_selector(|| "machine-menu".into())
        .flex()
        .flex_col()
        .min_w(px(MENU_W))
        .max_w(px(MENU_MAX_W))
        .py(px(MENU_PAD_Y))
        .rounded(px(MENU_RADIUS))
        .border_1()
        .border_color(theme.input_border)
        .bg(theme.canvas)
        .text_color(theme.foreground)
        .occlude()
        .children(children)
}

/// A menu row's frame: 36pt, 16pt sides, lit by the keys or the pointer.
fn menu_row(id: impl Into<SharedString>, lit: bool, theme: &Theme) -> Stateful<Div> {
    let id: SharedString = id.into();
    let selector = id.clone();
    let hover = theme.background;
    div()
        .id(id)
        .debug_selector(move || selector.to_string())
        .flex()
        .flex_row()
        .flex_none()
        .items_center()
        .gap(px(ROW_GAP))
        .h(px(ROW_H))
        .px(px(ROW_PAD_X))
        .cursor_pointer()
        .type_style(Type::Base)
        .text_color(theme.foreground)
        .when(lit, |d| d.bg(hover))
        .hover(move |s| s.bg(hover))
}

/// One machine's row: dot, name, "Offline", the check on the window's machine.
fn render_row<H: SidebarHost>(
    ix: usize,
    look: &RowLook<'_>,
    lit: bool,
    row_menu_anchor: &Anchor,
    theme: &Theme,
    cx: &mut Context<H>,
) -> Stateful<Div> {
    let (icon, color) = dot_drawing(look.dot, theme);
    let row_menu_anchor = row_menu_anchor.clone();
    let id = look.row.id.clone();
    let menu_id = look.row.id.clone();
    let selector = format!("machine-row-{ix}");
    menu_row(selector.clone(), lit, theme)
        .role(Role::Button)
        .aria_label(SharedString::from(row_label(look.row, &look.said)))
        .child(
            div()
                .debug_selector({
                    let dot = format!("{selector}-dot");
                    move || dot
                })
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .size(px(ICON_SLOT))
                .child(heroicon(icon).flex_none().text_color(color)),
        )
        .child(div().flex_1().min_w_0().truncate().child(look.row.name.clone()))
        .children(look.offline.is_some().then(|| {
            div()
                .debug_selector({
                    let word = format!("{selector}-offline");
                    move || word
                })
                .flex_none()
                .text_color(theme.muted)
                .child(OFFLINE_WORD)
        }))
        .when_some(look.offline.clone(), |d, offline| d.tooltip(style::tooltip(offline)))
        .children(look.row.current.then(|| {
            div()
                .debug_selector({
                    let check = format!("{selector}-check");
                    move || check
                })
                .flex_none()
                .size(ICON_SIZE_MENU)
                .child(heroicon(icons::CHECK_MENU).text_color(theme.icon))
        }))
        .on_hover(cx.listener(move |this, hovered: &bool, window, cx| {
            if *hovered {
                this.sidebar_event(SidebarEvent::LightMachineItem(MenuItem::Machine(ix)), window, cx)
            }
        }))
        .on_click(cx.listener(move |this, _, window, cx| {
            this.sidebar_event(SidebarEvent::PickMachine(id.clone()), window, cx)
        }))
        .on_mouse_down(
            MouseButton::Right,
            cx.listener(move |this, ev: &MouseDownEvent, window, cx| {
                cx.stop_propagation();
                row_menu_anchor.set(Some(Bounds::new(ev.position, Size::default())));
                this.sidebar_event(SidebarEvent::OpenMachineRowMenu(menu_id.clone()), window, cx)
            }),
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn recent(host: &str, minute: u32) -> RecentMachine {
        RecentMachine {
            host: host.into(),
            last_connected: Utc.with_ymd_and_hms(2026, 12, 12, 9, minute, 0).unwrap(),
        }
    }

    fn host(h: &str) -> MachineId {
        MachineId::Host(h.into())
    }

    fn names(rows: &[MachineRow]) -> Vec<&str> {
        rows.iter().map(|r| r.name.as_str()).collect()
    }

    #[test]
    fn this_mac_comes_first_then_the_remotes_newest_first() {
        let recents = [recent("devbox", 9), recent("jlong@mac2", 8), recent("win1", 7)];
        let rows = rows(&MachineId::Local, "mac1", &["win1".into()], &recents);
        assert_eq!(names(&rows), ["mac1", "devbox", "mac2", "win1"], "by recency, never by status");
        assert!(rows[0].current && rows[0].id == MachineId::Local);
        assert!(rows[1..].iter().all(|r| !r.current));
    }

    #[test]
    fn a_held_machine_not_yet_remembered_is_the_newest() {
        let recents = [recent("devbox", 9)];
        let rows = rows(&host("build1"), "mac1", &["build1".into(), "devbox".into()], &recents);
        assert_eq!(names(&rows), ["mac1", "build1", "devbox"]);
        assert!(rows[1].current, "the window's machine has its check");
    }

    #[test]
    fn the_windows_machine_always_has_a_row() {
        let rows = rows(&host("gone"), "mac1", &[], &[recent("devbox", 9)]);
        assert_eq!(names(&rows), ["mac1", "gone", "devbox"]);
        assert!(rows[1].current);
    }

    #[test]
    fn two_users_on_one_box_are_named_in_full() {
        let rows = rows(&MachineId::Local, "mac1", &[], &[recent("jlong@devbox", 9), recent("root@devbox", 8)]);
        assert_eq!(names(&rows), ["mac1", "jlong@devbox", "root@devbox"]);
    }

    #[test]
    fn the_keys_step_over_machines_and_connect_wrapping() {
        let mut s = MachineSwitcher::new();
        let now = Instant::now();
        let list = rows(&MachineId::Local, "mac1", &[], &[recent("devbox", 9), recent("win1", 8)]);
        s.open(list.clone(), false, now);
        assert_eq!(s.highlight(), None, "a click lights nothing");
        s.step(1);
        assert_eq!(s.highlight(), Some(MenuItem::Machine(0)));
        s.step(1);
        s.step(1);
        s.step(1);
        assert_eq!(s.highlight(), Some(MenuItem::Connect), "headers and rules are skipped");
        s.step(1);
        assert_eq!(s.highlight(), Some(MenuItem::Machine(0)), "wraps");
        s.step(-1);
        assert_eq!(s.highlight(), Some(MenuItem::Connect), "and back");
        s.close(now);
        s.open(list, true, now);
        assert_eq!(s.highlight(), Some(MenuItem::Machine(0)), "the keys light the window's machine");
    }

    #[test]
    fn a_letter_jumps_to_the_next_machine_starting_with_it() {
        let mut s = MachineSwitcher::new();
        let list = rows(&MachineId::Local, "mac1", &[], &[recent("devbox", 9), recent("mac2", 8), recent("dev2", 7)]);
        s.open(list, false, Instant::now());
        assert!(s.type_ahead('d'));
        assert_eq!(s.highlight(), Some(MenuItem::Machine(1)));
        assert!(s.type_ahead('D'), "any case");
        assert_eq!(s.highlight(), Some(MenuItem::Machine(3)));
        assert!(s.type_ahead('d'));
        assert_eq!(s.highlight(), Some(MenuItem::Machine(1)), "wraps");
        assert!(s.type_ahead('m'));
        assert_eq!(s.highlight(), Some(MenuItem::Machine(2)), "the next after the lit one");
        assert!(!s.type_ahead('z'));
        assert_eq!(s.highlight(), Some(MenuItem::Machine(2)), "no match moves nothing");
    }

    #[test]
    fn a_rows_menu_offers_what_fits_the_machine() {
        assert_eq!(row_actions(&MachineId::Local, false), [RowAction::OpenInNewWindow]);
        assert_eq!(row_actions(&host("devbox"), true), [RowAction::OpenInNewWindow, RowAction::Disconnect]);
        assert_eq!(row_actions(&host("win1"), false), [RowAction::OpenInNewWindow, RowAction::RemoveFromRecents]);
        let mut s = MachineSwitcher::new();
        s.open_row_menu(host("devbox"), row_actions(&host("devbox"), true), true);
        assert_eq!(s.row_menu_action(), Some(RowAction::OpenInNewWindow));
        s.step_row_menu(1);
        assert_eq!(s.row_menu_action(), Some(RowAction::Disconnect));
        s.step_row_menu(1);
        assert_eq!(s.row_menu_action(), Some(RowAction::OpenInNewWindow), "wraps");
    }

    #[test]
    fn the_switcher_slides_and_waits_for_its_menu() {
        let mut s = MachineSwitcher::new();
        let t0 = Instant::now();
        assert_eq!(s.slide(false, t0, false), 0.0, "first frame: as it is, no slide");
        assert_eq!(s.slide(true, t0, false), 0.0, "starts sliding in");
        assert!(s.sliding(t0, false));
        let mid = t0 + motion::TAB_MORPH / 2;
        assert!((s.slide(true, mid, false) - motion::ease_out_expo(0.5)).abs() < 1e-4);
        let t1 = t0 + motion::TAB_MORPH;
        assert_eq!(s.slide(true, t1, false), 1.0);
        // Its menu is open: the app stops wanting it, but it stays.
        s.open(Vec::new(), false, t1);
        assert_eq!(s.slide(false, t1, false), 1.0, "waits for its menu");
        s.close(t1);
        assert_eq!(s.slide(false, t1, false), 1.0, "and for the menu's fade");
        let t2 = t1 + motion::MENU_IN;
        assert_eq!(s.slide(false, t2, false), 1.0, "starts leaving once the menu is gone");
        assert_eq!(s.slide(false, t2 + motion::TAB_MORPH, false), 0.0);
        // Reduce Motion: at once both ways.
        assert_eq!(s.slide(true, t2, true), 1.0);
        assert_eq!(s.slide(false, t2, true), 0.0);
    }

    #[test]
    fn the_labels_say_the_machine_and_its_state() {
        assert_eq!(button_label("devbox", "reconnecting"), "Machine: devbox, reconnecting. Switch machine");
        let here = MachineRow { id: MachineId::Local, name: "mac1".into(), current: true };
        let now = Utc.with_ymd_and_hms(2026, 12, 12, 9, 0, 0).unwrap();
        let said = |id: &MachineId, status: &MachineStatus, offline| spoken(id, status, offline, now);
        assert_eq!(row_label(&here, &said(&here.id, &MachineStatus::Recent, None)), "mac1, this Mac, current");
        let far = MachineRow { id: host("devbox"), name: "devbox".into(), current: false };
        let red = MachineStatus::Error(shelbi_app::launch::machines::MachineError::HostKey);
        assert_eq!(row_label(&far, &said(&far.id, &red, None)), "devbox, can't connect");
        let offline = Offline { last_seen: Some(now - chrono::TimeDelta::hours(2)), expired: false };
        assert_eq!(
            row_label(&far, &said(&far.id, &MachineStatus::Recent, Some(offline))),
            "devbox, offline, last seen 2h ago"
        );
        assert_eq!(offline_tooltip(offline, now), "Last seen 2h ago on Tailscale");
        let expired = Offline { expired: true, ..offline };
        assert_eq!(offline_tooltip(expired, now), "Its Tailscale key has expired");
    }

    #[test]
    fn the_tooltip_names_the_far_user_when_it_is_known() {
        assert_eq!(tooltip_text("devbox", Some("jlong@devbox"), "connected"), "jlong@devbox (connected)");
        assert_eq!(tooltip_text("devbox", None, "connecting"), "devbox (connecting)");
        assert_eq!(tooltip_text("mac1", None, "this Mac"), "mac1 (this Mac)");
    }

    #[test]
    fn each_dot_has_its_drawing() {
        for theme in [
            Theme::resolve(shelbi_state::ThemePreference::Dark, gpui::WindowAppearance::Dark),
            Theme::resolve(shelbi_state::ThemePreference::Light, gpui::WindowAppearance::Light),
        ] {
            assert_eq!(dot_drawing(Dot::Green, &theme), (icons::CIRCLE_SOLID_MENU, theme.icon_green));
            assert_eq!(dot_drawing(Dot::Yellow, &theme), (icons::CIRCLE_SOLID_MENU, theme.icon_yellow));
            assert_eq!(dot_drawing(Dot::Red, &theme), (icons::CIRCLE_SOLID_MENU, theme.icon_red));
            assert_eq!(dot_drawing(Dot::Hollow, &theme), (icons::CIRCLE_MENU, theme.gray));
        }
    }
}
