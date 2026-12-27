//! The Select: one component for every pick-from-a-list
//! (`Plans/desktop-settings-redesign.md`, Control set).
//!
//! ```text
//!  [ ◧ Zed                    ⇅ ]   ← trigger: 32 tall, the Default button fill
//!  ┌────────────────────────────┐   ← 4 below, at least the trigger's width
//!  │ ⌕ Search                   │   ← only past 12 options (or always: fonts)
//!  │ Default (nvim)          ✓  │   ← rows 28 tall, Small, a check on the current
//!  │ Applications               │   ← group heading, X-Small Medium, muted
//!  │ ◧ Zed                      │
//!  │ ────────────────────────── │   ← a group's rule
//!  │ Browse…                    │
//!  └────────────────────────────┘
//! ```
//!
//! The trigger is the Default button's fill (`background`, fading to
//! `background_hover`), 6pt corners and no border, the value in Base
//! `form_text` (an optional 16pt leading icon before it) and the 16pt
//! `CHEVRON_UP_DOWN` in `icon` at its right; a pending pick shows a 12pt
//! spinner there instead. Open (or focused), it wears the focus ring. The
//! menu is the raised surface (8pt corners, a 1px `ring`, the menu's drop),
//! at most 420 tall, scrolling, placed by [`placed`] (flipped above where
//! the window is short of room below).
//!
//! Keys: Return, Space, ↓ or ↑ open it; ↑ / ↓ move the keyboard's row,
//! Return (or Space) picks it, Escape closes. Typing jumps to the next
//! option starting with what was typed, or, with a search row, filters.
//! A pick is announced ([`SelectEvent::Picked`], with the option's index
//! among all of them); the owner decides what's current
//! ([`Select::set_selected`]), so an action row (Browse…) never becomes
//! the value.
//!
//! The **quiet** variant ([`Select::set_quiet`]) is for table cells: no
//! fill at rest and the chevron hidden, both showing while the pointer is
//! over the control or its row (a gpui group), and the full control with
//! its ring while focused or open.
//!
//! The **header** variant ([`Select::set_header`]) is for a pane's header: the
//! trigger is the header's own dropdown button (28 tall, the down chevron, the
//! Select style while open), as wide as its value and cut short in a narrow
//! pane. [`Select::set_home`] says what has the keyboard when the menu closes,
//! and [`Select::set_typed`] lets a search pick what was typed itself.

use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{
    deferred, div, img, point, prelude::*, px, AnyElement, App, BoxShadow, Context, Div, Entity, EventEmitter,
    FocusHandle, Focusable, Image, KeyDownEvent, SharedString, Subscription, Window,
};
use gpui_kit::component::input::{Enter, Escape, Input, InputEvent, InputState, MoveDown, MoveUp};

use crate::assets::{heroicon, icons, Icon};
use crate::elements::placed::{placed, MenuScroll};
use crate::elements::spinner::spinner_sized;
use crate::theme::motion::fill_layer;
use crate::theme::style::{self, focus_bands, focus_bands_in, Anchor, FocusColors, Type, Typography};
use crate::theme::Theme;

/// The trigger's height (every control in a settings row is 32).
pub const SELECT_H: f32 = 32.0;
/// The trigger's width unless set: an inline row's Select.
pub const SELECT_W: f32 = 220.0;
/// A menu row's height.
pub const ROW_H: f32 = 28.0;
/// The menu's tallest before it scrolls (less where the window is short of
/// room: [`placed`]).
pub const MENU_MAX_H: f32 = 420.0;
/// The menu's gap under the trigger.
pub const MENU_GAP: f32 = 4.0;
/// A list longer than this gets a search row ([`Search::Auto`]).
pub const SEARCH_PAST: usize = 12;
/// A leading icon's side, on the trigger and in a row.
pub const LEADING: f32 = 16.0;
/// The chevron's side (and the pending spinner's box).
const CHEVRON: f32 = 16.0;
/// The pending spinner.
const SPINNER: f32 = 12.0;
/// The menu's corners.
const MENU_RADIUS: f32 = 8.0;
/// How long typed letters keep adding to one jump.
const TYPEAHEAD: Duration = Duration::from_millis(1000);

/// What sits before an option's label.
#[derive(Clone)]
pub enum Leading {
    /// One of the app's icons, at 16pt in `icon`.
    #[cfg_attr(not(feature = "visual-check"), allow(dead_code))]
    Icon(Icon),
    /// A picture (an app's icon, as Finder shows it).
    Image(Arc<Image>),
    /// The room for a picture still being read: an empty 16pt box.
    Loading,
    /// Anything else, drawn in the theme (a status glyph, a swatch).
    #[allow(dead_code)] // Built ahead of the Settings pages that use it.
    Custom(Rc<dyn Fn(&Theme) -> AnyElement>),
}

impl std::fmt::Debug for Leading {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Leading::Icon(_) => "Icon",
            Leading::Image(_) => "Image",
            Leading::Loading => "Loading",
            Leading::Custom(_) => "Custom",
        })
    }
}

/// One choice.
#[derive(Debug, Clone)]
pub struct SelectOption {
    pub label: SharedString,
    /// What it is, after the label in a row (`nvim`, `from $EDITOR`).
    pub detail: Option<SharedString>,
    pub leading: Option<Leading>,
    /// The face its label is drawn in (a font's own), on the trigger too.
    pub family: Option<SharedString>,
}

impl SelectOption {
    pub fn new(label: impl Into<SharedString>) -> Self {
        Self {
            label: label.into(),
            detail: None,
            leading: None,
            family: None,
        }
    }

    pub fn detail(mut self, detail: impl Into<SharedString>) -> Self {
        self.detail = Some(detail.into());
        self
    }

    pub fn leading(mut self, leading: Leading) -> Self {
        self.leading = Some(leading);
        self
    }

    pub fn family(mut self, family: impl Into<SharedString>) -> Self {
        self.family = Some(family.into());
        self
    }
}

/// A run of options, with an optional heading over it and an optional rule
/// before it.
#[derive(Debug, Clone, Default)]
pub struct SelectGroup {
    pub heading: Option<SharedString>,
    /// A rule between this group and the one before it.
    pub rule_before: bool,
    /// Shown whatever the search (Browse…, Other command…).
    pub pinned: bool,
    pub options: Vec<SelectOption>,
}

impl SelectGroup {
    pub fn new(options: Vec<SelectOption>) -> Self {
        Self {
            options,
            ..Self::default()
        }
    }

    pub fn heading(mut self, heading: impl Into<SharedString>) -> Self {
        self.heading = Some(heading.into());
        self
    }

    pub fn rule_before(mut self) -> Self {
        self.rule_before = true;
        self
    }

    pub fn pinned(mut self) -> Self {
        self.pinned = true;
        self
    }
}

/// Whether the menu has a search row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Search {
    /// When there are more than [`SEARCH_PAST`] options.
    Auto,
    Always,
    #[allow(dead_code)] // Built ahead of the Settings pages that use it.
    Never,
}

/// How wide the trigger is.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SelectWidth {
    Fixed(f32),
    /// Its parent's width (a stacked row, a table cell).
    #[cfg_attr(not(feature = "visual-check"), allow(dead_code))]
    Full,
}

/// What a Select tells its owner.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SelectEvent {
    /// The option at this index (among every group's, in order) was picked.
    Picked(usize),
    /// The menu opened (`true`) or closed.
    OpenChanged(bool),
}

/// What was typed was picked itself, not an option ([`Select::set_typed`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TypedPick(pub String);

/// A line of the open menu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MenuLine {
    Heading(SharedString),
    Rule,
    /// "No matches": the search left none of the unpinned options.
    Note(SharedString),
    /// The option at this index among all of them.
    Option(usize),
}

/// The menu's lines for `query`: each group with any option left (a pinned
/// group keeps all of its own), its rule only after a group that drew, and
/// a note where the search matched nothing else. A query keeps the options
/// whose label contains it, ignoring case.
pub fn menu_lines(groups: &[SelectGroup], query: &str, empty: &SharedString) -> Vec<MenuLine> {
    let query = query.trim().to_lowercase();
    let mut lines = Vec::new();
    let mut first = 0;
    let mut drew = false;
    let mut matched = false;
    for group in groups {
        let shown: Vec<usize> = group
            .options
            .iter()
            .enumerate()
            .filter(|(_, o)| group.pinned || query.is_empty() || o.label.to_lowercase().contains(&query))
            .map(|(ix, _)| first + ix)
            .collect();
        first += group.options.len();
        if shown.is_empty() {
            continue;
        }
        if group.pinned && !matched && !query.is_empty() {
            lines.push(MenuLine::Note(empty.clone()));
            matched = true;
        }
        if group.rule_before && drew {
            lines.push(MenuLine::Rule);
        }
        if let Some(heading) = &group.heading {
            lines.push(MenuLine::Heading(heading.clone()));
        }
        matched |= !group.pinned;
        lines.extend(shown.into_iter().map(MenuLine::Option));
        drew = true;
    }
    if !matched && !query.is_empty() {
        lines.push(MenuLine::Note(empty.clone()));
    }
    lines
}

/// The options among `lines`, in order (the rows the keyboard moves
/// through).
pub fn options_in(lines: &[MenuLine]) -> Vec<usize> {
    lines
        .iter()
        .filter_map(|l| match l {
            MenuLine::Option(ix) => Some(*ix),
            _ => None,
        })
        .collect()
}

/// The next option (among `labels`, from `from`) whose label starts with
/// `typed`, ignoring case. A single letter looks past `from` first, so
/// pressing it again steps through the options starting with it.
pub fn typeahead(labels: &[&str], from: usize, typed: &str) -> Option<usize> {
    if labels.is_empty() || typed.is_empty() {
        return None;
    }
    let typed = typed.to_lowercase();
    let start = if typed.chars().count() == 1 { from + 1 } else { from };
    (0..labels.len())
        .map(|i| (start + i) % labels.len())
        .find(|&i| labels[i].to_lowercase().starts_with(&typed))
}

/// Makes the row for what was typed ([`Select::set_typed`]).
type TypedRow = Rc<dyn Fn(&str) -> SelectOption>;

/// A Select. Its parts are `{id}-button`, `{id}-menu`, `{id}-option-{ix}`
/// (by index among all options), `{id}-search`, `{id}-pending` and
/// `{id}-invalid` (the error edge) to a
/// test.
pub struct Select {
    id: SharedString,
    groups: Vec<SelectGroup>,
    /// The current option's index, if any.
    selected: Option<usize>,
    /// What the trigger shows in place of the current option (a value that
    /// is none of them).
    value: Option<SelectOption>,
    placeholder: SharedString,
    width: SelectWidth,
    /// The menu's least width (it is never narrower than the trigger).
    menu_width: f32,
    /// The table row group whose hover shows a quiet Select's fill; `Some`
    /// makes it quiet.
    quiet: Option<SharedString>,
    /// A pane header's button, no narrower than this ([`Self::set_header`]).
    header: Option<f32>,
    /// What has the keyboard once the menu closes, if not the trigger.
    home: Option<FocusHandle>,
    enabled: bool,
    pending: bool,
    /// The spinner shows, and a pick is still taken ([`Self::set_busy`]).
    busy: bool,
    invalid: bool,
    tooltip: Option<SharedString>,
    search: Search,
    search_placeholder: SharedString,
    /// A line after the options (a list still being read).
    note: Option<SharedString>,
    /// What a search that matches nothing says.
    empty: SharedString,
    /// The row for a search that names no option, if that can be picked.
    typed_row: Option<TypedRow>,
    open: bool,
    /// The keyboard's row, among the shown options.
    highlight: usize,
    query: Option<Entity<InputState>>,
    typed: String,
    typed_at: Option<Instant>,
    focus: FocusHandle,
    scroll: MenuScroll,
    /// Where the trigger last painted.
    trigger: Anchor,
    _query_changed: Option<Subscription>,
}

impl EventEmitter<SelectEvent> for Select {}
impl EventEmitter<TypedPick> for Select {}

impl Focusable for Select {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Select {
    pub fn new(id: impl Into<SharedString>, cx: &mut Context<Self>) -> Self {
        Select {
            id: id.into(),
            groups: Vec::new(),
            selected: None,
            value: None,
            placeholder: "Choose…".into(),
            width: SelectWidth::Fixed(SELECT_W),
            menu_width: 0.0,
            quiet: None,
            header: None,
            home: None,
            enabled: true,
            pending: false,
            busy: false,
            invalid: false,
            tooltip: None,
            search: Search::Auto,
            search_placeholder: "Search".into(),
            note: None,
            empty: "No matches".into(),
            typed_row: None,
            open: false,
            highlight: 0,
            query: None,
            typed: String::new(),
            typed_at: None,
            focus: cx.focus_handle().tab_stop(true),
            scroll: MenuScroll::default(),
            trigger: Anchor::default(),
            _query_changed: None,
        }
    }

    /// The options, in groups. In an open menu the keyboard's row stays on
    /// its option wherever that moved to, or on the one the search names.
    pub fn set_groups(&mut self, groups: Vec<SelectGroup>, cx: &mut Context<Self>) {
        let label = |this: &Self, row: usize| this.row(row, cx).map(|o| o.label);
        let was = if self.open { label(self, self.highlight) } else { None };
        self.groups = groups;
        let count = self.shown(cx).len();
        if was.is_some() && label(self, self.highlight) != was {
            let moved = (0..count).find(|&row| label(self, row) == was);
            self.highlight = moved.or_else(|| self.named_row(cx)).unwrap_or(self.highlight);
        }
        self.highlight = self.highlight.min(count.saturating_sub(1));
        cx.notify();
    }

    /// The current option (`None`: the placeholder, or [`Self::set_value`]).
    pub fn set_selected(&mut self, selected: Option<usize>, cx: &mut Context<Self>) {
        if self.selected != selected {
            self.selected = selected;
            cx.notify();
        }
    }

    /// Show `value` on the trigger in place of the current option's.
    pub fn set_value(&mut self, value: Option<SelectOption>, cx: &mut Context<Self>) {
        self.value = value;
        cx.notify();
    }

    #[cfg_attr(not(feature = "visual-check"), allow(dead_code))]
    pub fn set_placeholder(&mut self, placeholder: impl Into<SharedString>, cx: &mut Context<Self>) {
        self.placeholder = placeholder.into();
        cx.notify();
    }

    #[cfg_attr(not(feature = "visual-check"), allow(dead_code))]
    pub fn set_width(&mut self, width: SelectWidth, cx: &mut Context<Self>) {
        self.width = width;
        cx.notify();
    }

    /// The menu's least width (it is never narrower than the trigger).
    pub fn set_menu_width(&mut self, width: f32, cx: &mut Context<Self>) {
        self.menu_width = width;
        cx.notify();
    }

    /// Quiet in a table row: `group` names the row's hover group.
    #[cfg_attr(not(feature = "visual-check"), allow(dead_code))]
    pub fn set_quiet(&mut self, group: Option<SharedString>, cx: &mut Context<Self>) {
        self.quiet = group;
        cx.notify();
    }

    /// Draw the trigger as a dropdown in a pane's header: as wide as its
    /// value, shortened to no less than `min` where the header is narrow (as
    /// [`crate::panes::header::gives_way`] has it).
    pub fn set_header(&mut self, min: f32, cx: &mut Context<Self>) {
        self.header = Some(min);
        cx.notify();
    }

    /// Give the keyboard to `home` when the menu closes, however it does. The
    /// trigger then never holds it, and Tab passes it by.
    pub fn set_home(&mut self, home: FocusHandle, cx: &mut Context<Self>) {
        self.focus = self.focus.clone().tab_stop(false);
        self.home = Some(home);
        cx.notify();
    }

    /// Whether it takes a pick. Disabled, it draws at 40% and closes. (A
    /// disabled setting row already dims and covers its control: a Select
    /// in one needs only that.)
    pub fn set_enabled(&mut self, enabled: bool, cx: &mut Context<Self>) {
        if self.enabled != enabled {
            self.enabled = enabled;
            if !enabled {
                self.close(cx);
            }
            cx.notify();
        }
    }

    /// A pick on its way to disk: the spinner in the chevron's place, and no
    /// new pick until it lands.
    #[cfg_attr(not(feature = "visual-check"), allow(dead_code))]
    pub fn set_pending(&mut self, pending: bool, cx: &mut Context<Self>) {
        if self.pending != pending {
            self.pending = pending;
            if pending {
                self.close(cx);
            }
            cx.notify();
        }
    }

    /// What was picked is being read: the spinner in the chevron's place.
    /// Another pick is still taken, unlike [`Self::set_pending`].
    pub fn set_busy(&mut self, busy: bool, cx: &mut Context<Self>) {
        if self.busy != busy {
            self.busy = busy;
            cx.notify();
        }
    }

    /// The `error` edge (the row says why).
    pub fn set_invalid(&mut self, invalid: bool, cx: &mut Context<Self>) {
        if self.invalid != invalid {
            self.invalid = invalid;
            cx.notify();
        }
    }

    pub fn set_tooltip(&mut self, tooltip: Option<SharedString>, cx: &mut Context<Self>) {
        self.tooltip = tooltip;
        cx.notify();
    }

    /// Whether the menu has a search row, and its placeholder.
    pub fn set_search(&mut self, search: Search, placeholder: impl Into<SharedString>, cx: &mut Context<Self>) {
        self.search = search;
        self.search_placeholder = placeholder.into();
        cx.notify();
    }

    /// A line after the options (`None` clears it).
    pub fn set_note(&mut self, note: Option<SharedString>, cx: &mut Context<Self>) {
        if self.note != note {
            self.note = note;
            cx.notify();
        }
    }

    /// What a search that matches nothing says.
    pub fn set_empty(&mut self, empty: impl Into<SharedString>, cx: &mut Context<Self>) {
        self.empty = empty.into();
        cx.notify();
    }

    /// Let a search that is no option's label be picked itself, as the last
    /// row, which `row` draws from what was typed ([`TypedPick`]).
    pub fn set_typed(&mut self, row: impl Fn(&str) -> SelectOption + 'static, cx: &mut Context<Self>) {
        self.typed_row = Some(Rc::new(row));
        cx.notify();
    }

    /// What the search holds, trimmed.
    fn typed_text(&self, cx: &App) -> String {
        self.query_text(cx).trim().to_string()
    }

    pub fn is_open(&self) -> bool {
        self.open
    }

    /// Whether the keyboard is in the menu's search, or on the trigger.
    pub fn has_keys(&self, window: &Window, cx: &App) -> bool {
        self.focus.is_focused(window)
            || self.query.as_ref().is_some_and(|q| q.read(cx).focus_handle(cx).is_focused(window))
    }

    /// What the open menu lists, for tests.
    #[cfg(test)]
    pub fn shown_options(&self, cx: &App) -> Vec<SelectOption> {
        (0..self.shown(cx).len()).filter_map(|row| self.row(row, cx)).collect()
    }

    #[cfg(test)]
    pub fn note_text(&self) -> Option<String> {
        self.note.as_ref().map(|n| n.to_string())
    }

    #[cfg(test)]
    pub fn label_text(&self) -> String {
        self.shown_value().map_or_else(|| self.placeholder.to_string(), |v| v.label.to_string())
    }

    #[cfg(test)]
    pub fn selected_index(&self) -> Option<usize> {
        self.selected
    }

    /// The option at `ix` among all of them.
    fn option(&self, ix: usize) -> Option<&SelectOption> {
        self.groups.iter().flat_map(|g| &g.options).nth(ix)
    }

    fn count(&self) -> usize {
        self.groups.iter().map(|g| g.options.len()).sum()
    }

    fn searchable(&self) -> bool {
        match self.search {
            Search::Auto => self.count() > SEARCH_PAST,
            Search::Always => true,
            Search::Never => false,
        }
    }

    fn query_text(&self, cx: &App) -> String {
        self.query.as_ref().map(|q| q.read(cx).value().to_string()).unwrap_or_default()
    }

    /// The menu's lines for the current search. The row for what was typed is
    /// the option one past the last, and stands in for "No matches".
    pub fn lines(&self, cx: &App) -> Vec<MenuLine> {
        let mut lines = menu_lines(&self.groups, &self.query_text(cx), &self.empty);
        if self.typed_option(cx).is_some() {
            lines.retain(|l| !matches!(l, MenuLine::Note(_)));
            lines.push(MenuLine::Option(self.count()));
        }
        lines
    }

    /// The row for what was typed, unless that is an option's label.
    fn typed_option(&self, cx: &App) -> Option<SelectOption> {
        let row = self.typed_row.as_ref()?;
        let typed = self.typed_text(cx);
        let listed = self.groups.iter().flat_map(|g| &g.options).any(|o| o.label.as_ref() == typed);
        (!typed.is_empty() && !listed).then(|| row(&typed))
    }

    /// The row whose option the search names in full, if one does.
    fn named_row(&self, cx: &App) -> Option<usize> {
        let typed = self.typed_text(cx);
        self.shown(cx).iter().position(|&ix| self.option(ix).is_some_and(|o| o.label.as_ref() == typed))
    }

    /// What the menu's row `row` draws, for the current search.
    fn row(&self, row: usize, cx: &App) -> Option<SelectOption> {
        let ix = *self.shown(cx).get(row)?;
        if ix < self.count() {
            self.option(ix).cloned()
        } else {
            self.typed_option(cx)
        }
    }

    /// The options shown for the current search, in order.
    pub fn shown(&self, cx: &App) -> Vec<usize> {
        options_in(&self.lines(cx))
    }

    /// The trigger is interactive: enabled, and no pick pending.
    fn takes_input(&self) -> bool {
        self.enabled && !self.pending
    }

    /// Open the menu, the current option as the keyboard's row (the search
    /// cleared and focused, where there is one).
    pub fn open(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.open || !self.takes_input() {
            return;
        }
        self.open = true;
        self.typed.clear();
        if self.searchable() {
            let query = self.query(window, cx);
            query.update(cx, |q, cx| q.set_value("", window, cx));
            let focus = query.read(cx).focus_handle(cx);
            window.focus(&focus, cx);
        } else {
            window.focus(&self.focus, cx);
        }
        self.light_selected(cx);
        cx.emit(SelectEvent::OpenChanged(true));
    }

    /// Put the keyboard's row on the current option: where opening starts it,
    /// for an owner that fills the menu as it opens.
    pub fn light_selected(&mut self, cx: &mut Context<Self>) {
        let shown = self.shown(cx);
        self.highlight = self.selected.and_then(|s| shown.iter().position(|&ix| ix == s)).unwrap_or(0);
        cx.notify();
    }

    /// The search field, made the first time the menu needs it.
    fn query(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Entity<InputState> {
        if let Some(query) = &self.query {
            return query.clone();
        }
        let placeholder = self.search_placeholder.clone();
        let query = cx.new(|cx| InputState::new(window, cx).placeholder(placeholder));
        self._query_changed = Some(cx.subscribe(&query, |this, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                // The option it names in full, else the first.
                this.highlight = this.named_row(cx).unwrap_or(0);
                this.scroll.handle().scroll_to_item(0);
                cx.notify();
            }
        }));
        self.query = Some(query.clone());
        query
    }

    /// Close the menu.
    pub fn close(&mut self, cx: &mut Context<Self>) {
        if self.open {
            self.open = false;
            cx.emit(SelectEvent::OpenChanged(false));
            cx.notify();
        }
    }

    /// Close the menu, the trigger (or [`Self::set_home`]'s place) taking the
    /// keyboard back from the search field.
    pub fn dismiss(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.open {
            self.close(cx);
            window.focus(self.home.as_ref().unwrap_or(&self.focus), cx);
        }
    }

    fn toggle(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.open {
            self.dismiss(window, cx);
        } else {
            self.open(window, cx);
        }
    }

    /// Move the keyboard's row by `delta`, stopping at the ends.
    fn step(&mut self, delta: isize, cx: &mut Context<Self>) {
        let count = self.shown(cx).len();
        if count == 0 {
            return;
        }
        self.highlight = (self.highlight as isize + delta).clamp(0, count as isize - 1) as usize;
        cx.notify();
    }

    /// Pick the option `ix` (among all of them, then the row for what was
    /// typed): announced, and the menu closed.
    fn pick(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.dismiss(window, cx);
        if ix < self.count() {
            cx.emit(SelectEvent::Picked(ix));
        } else {
            cx.emit(TypedPick(self.typed_text(cx)));
        }
    }

    /// Pick the keyboard's row.
    fn pick_highlighted(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(&ix) = self.shown(cx).get(self.highlight) {
            self.pick(ix, window, cx);
        }
    }

    /// Typing on the open menu (no search row): jump to the next option
    /// starting with the letters typed within the last second.
    fn type_ahead(&mut self, ch: &str, cx: &mut Context<Self>) {
        let now = Instant::now();
        if self.typed_at.is_none_or(|at| now.duration_since(at) > TYPEAHEAD) {
            self.typed.clear();
        }
        self.typed_at = Some(now);
        self.typed.push_str(ch);
        let shown = self.shown(cx);
        let labels: Vec<&str> = shown.iter().filter_map(|&ix| self.option(ix)).map(|o| o.label.as_ref()).collect();
        if let Some(row) = typeahead(&labels, self.highlight, &self.typed) {
            self.highlight = row;
            cx.notify();
        }
    }

    /// Whether letters typed within the last second are still adding up
    /// (a space then types, rather than picking).
    fn typing(&self) -> bool {
        !self.typed.is_empty() && self.typed_at.is_some_and(|at| at.elapsed() <= TYPEAHEAD)
    }

    fn key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let key = event.keystroke.key.as_str();
        if !self.open {
            if self.takes_input() && matches!(key, "enter" | "space" | "down" | "up") {
                self.open(window, cx);
                cx.stop_propagation();
            }
            return;
        }
        match key {
            "up" => self.step(-1, cx),
            "down" => self.step(1, cx),
            "enter" => self.pick_highlighted(window, cx),
            "space" if !self.typing() => self.pick_highlighted(window, cx),
            "escape" => self.dismiss(window, cx),
            _ => {
                let m = event.keystroke.modifiers;
                let typed = event.keystroke.key_char.as_deref().filter(|c| !c.trim().is_empty() || *c == " ");
                match typed {
                    Some(ch) if !(m.platform || m.control || m.alt) => self.type_ahead(ch, cx),
                    _ => return,
                }
            }
        }
        cx.stop_propagation();
    }

    /// The trigger's content: the current option's (or the value shown in
    /// its place), else the placeholder.
    fn shown_value(&self) -> Option<SelectOption> {
        self.value.clone().or_else(|| self.selected.and_then(|ix| self.option(ix).cloned()))
    }

    /// What stands in the chevron's place while a pick is on its way.
    fn spinner(&self, theme: &Theme) -> Option<impl IntoElement> {
        let id = format!("{}-pending", self.id);
        (self.pending || self.busy).then(|| {
            let selector = id.clone();
            div()
                .debug_selector(move || selector)
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .size(px(CHEVRON))
                .child(spinner_sized(SharedString::from(id), theme.icon, SPINNER))
        })
    }

    /// The trigger in a pane's header: the dropdown button the other headers
    /// have ([`style::filter_chip`]), with this Select's value.
    fn render_header_trigger(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = Theme::of(cx);
        let id = SharedString::from(format!("{}-button", self.id));
        let label = self.shown_value().map_or_else(|| self.placeholder.clone(), |v| v.label);
        let end = match self.spinner(&theme) {
            Some(spinner) => style::ChipEnd::Other(spinner.into_any_element()),
            None => style::ChipEnd::Chevron,
        };
        style::dropdown_chip(id, label, end, style::filter_chip_kind(false, self.open), &theme)
            .min_w_0()
            .flex_shrink(1.0)
            .when(!self.enabled, |d| d.opacity(0.4))
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::key))
            .when(self.takes_input(), |d| d.on_click(cx.listener(|this, _, window, cx| this.toggle(window, cx))))
            .child(style::anchor_probe(&self.trigger))
            .when_some(self.tooltip.clone(), |d, t| d.tooltip(style::tooltip(t)))
            .into_any_element()
    }

    fn render_trigger(&self, focused: bool, cx: &mut Context<Self>) -> AnyElement {
        let theme = Theme::of(cx);
        let id = SharedString::from(format!("{}-button", self.id));
        let selector = id.clone();
        let interactive = self.takes_input();
        let active = interactive && (focused || self.open);
        let quiet = self.quiet.clone().filter(|_| !active);
        let group = quiet.clone().unwrap_or_else(|| id.clone());
        let value = self.shown_value();

        let d = div()
            .id(id.clone())
            .debug_selector(move || selector.to_string())
            .group(id.clone())
            .relative()
            .flex()
            .flex_row()
            .flex_none()
            .items_center()
            .gap(px(8.0))
            .h(px(SELECT_H))
            .pl(px(12.0))
            .pr(px(8.0))
            .rounded(px(6.0))
            .type_style(Type::Base)
            .text_color(theme.form_text)
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::key));
        let d = match self.width {
            SelectWidth::Fixed(w) => d.w(px(w)),
            SelectWidth::Full => d.w_full(),
        };
        let clear = theme.background.opacity(0.0);
        let d = if !interactive {
            let d = d.when(quiet.is_none(), |d| d.bg(theme.background));
            d.when(!self.enabled, |d| d.opacity(0.4))
        } else {
            let rest = if quiet.is_some() { clear } else { theme.background };
            let hover = if quiet.is_some() { theme.background } else { theme.background_hover };
            let pressed = if quiet.is_some() { theme.background_hover } else { theme.background_active };
            fill_layer(d, id.clone(), px(6.0), [rest, hover, pressed])
                .cursor_pointer()
                .on_click(cx.listener(|this, _, window, cx| this.toggle(window, cx)))
        };
        // A quiet Select shows its fill while the pointer is on its row.
        let d = d.when_some(quiet.clone().filter(|_| interactive), |d, row| {
            d.child(
                div()
                    .absolute()
                    .top_0()
                    .left_0()
                    .size_full()
                    .rounded(px(6.0))
                    .group_hover(row, |s| s.bg(theme.background)),
            )
        });

        let leading = value.as_ref().and_then(|v| v.leading.clone());
        let label = match &value {
            Some(v) => div()
                .flex_1()
                .min_w_0()
                .truncate()
                .when_some(v.family.clone(), |d, f| d.font_family(f))
                .child(v.label.clone()),
            None => div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_color(theme.form_hint)
                .child(self.placeholder.clone()),
        };
        let end = if let Some(spinner) = self.spinner(&theme) {
            spinner.into_any_element()
        } else {
            let chevron_id = format!("{}-chevron", self.id);
            div()
                .debug_selector(move || chevron_id)
                .flex_none()
                .when(quiet.is_some(), |d| d.opacity(0.0).group_hover(group, |s| s.opacity(1.0)))
                .child(heroicon(icons::CHEVRON_UP_DOWN).size(px(CHEVRON)).text_color(theme.icon))
                .into_any_element()
        };
        let d = d
            .children(leading.map(|l| leading_element(&l, &theme)))
            .child(label)
            .child(end)
            .child(style::anchor_probe(&self.trigger))
            .when_some(self.tooltip.clone(), |d, t| d.tooltip(style::tooltip(t)));
        let d = if self.invalid {
            let invalid = format!("{}-invalid", self.id);
            d.child(
                div()
                    .debug_selector(move || invalid)
                    .absolute()
                    .top_0()
                    .left_0()
                    .size_full()
                    .rounded(px(6.0))
                    .border_1()
                    .border_color(theme.error),
            )
            .when(active, |d| {
                d.children(focus_bands_in(
                    6.0,
                    0.0,
                    FocusColors {
                        ring: theme.error,
                        glow: theme.error.opacity(0.3),
                    },
                ))
            })
        } else {
            d.when(active, |d| d.children(focus_bands(6.0, &theme)))
        };
        d.into_any_element()
    }

    fn render_menu(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = Theme::of(cx);
        let opaque = theme.opaque();
        let prefix = self.id.clone();
        let lines = self.lines(cx);
        let shown = options_in(&lines);
        let highlighted = shown.get(self.highlight).copied();
        // The keyboard's row stays in view (it is scrolled to on opening).
        let child = lines.iter().position(|l| matches!(l, MenuLine::Option(ix) if Some(*ix) == highlighted));
        self.scroll.follow(child);

        let mut rows: Vec<AnyElement> = Vec::with_capacity(lines.len() + 1);
        for line in &lines {
            rows.push(match line {
                MenuLine::Heading(text) => div()
                    .flex_none()
                    .px(px(8.0))
                    .pt(px(8.0))
                    .pb(px(4.0))
                    .type_style(Type::XSmallMedium)
                    .text_color(theme.muted)
                    .child(text.clone())
                    .into_any_element(),
                MenuLine::Rule => div()
                    .flex_none()
                    .h(px(1.0))
                    .mx(px(8.0))
                    .my(px(4.0))
                    .bg(theme.divider)
                    .into_any_element(),
                MenuLine::Note(text) => note(text.clone(), &theme),
                MenuLine::Option(ix) => {
                    let ix = *ix;
                    let option = if ix < self.count() { self.option(ix).cloned() } else { self.typed_option(cx) };
                    let Some(option) = option else { continue };
                    style::select_row(
                        SharedString::from(format!("{prefix}-option-{ix}")),
                        Some(ix) == highlighted,
                        &opaque,
                    )
                    .children(option.leading.as_ref().map(|l| leading_element(l, &theme)))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .when_some(option.family.clone(), |d, f| d.font_family(f))
                            .child(option.label.clone()),
                    )
                    .children(option.detail.clone().map(|d| {
                        div()
                            .flex_none()
                            .max_w(px(180.0))
                            .truncate()
                            .text_color(theme.muted)
                            .child(d)
                    }))
                    .child(div().flex_none().size(px(LEADING)).when(Some(ix) == self.selected, |d| {
                        d.child(heroicon(icons::CHECK_MENU).size(px(LEADING)).text_color(theme.accent))
                    }))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        cx.stop_propagation();
                        this.pick(ix, window, cx)
                    }))
                    .into_any_element()
                }
            });
        }
        rows.extend(self.note.clone().map(|n| note(n, &theme)));

        let trigger_w = self.trigger.get().map(|b| b.size.width.as_f32()).unwrap_or(match self.width {
            SelectWidth::Fixed(w) => w,
            SelectWidth::Full => SELECT_W,
        });
        let menu_id = SharedString::from(format!("{prefix}-menu"));
        let selector = menu_id.clone();
        let mut shadow = style::menu_shadow();
        shadow.push(BoxShadow {
            color: theme.ring,
            offset: point(px(0.0), px(0.0)),
            blur_radius: px(0.0),
            spread_radius: px(1.0),
            inset: false,
        });
        let menu = div()
            .id(menu_id)
            .debug_selector(move || selector.to_string())
            .flex()
            .flex_col()
            .min_h_0()
            .w(px(trigger_w.max(self.menu_width)))
            .max_h(px(MENU_MAX_H))
            .bg(opaque.raised)
            .rounded(px(MENU_RADIUS))
            .shadow(shadow)
            .type_style(Type::Small)
            .text_color(opaque.foreground)
            .occlude();
        let list = |d: gpui::Stateful<Div>| d.flex().flex_col().overflow_y_scroll().track_scroll(self.scroll.handle()).p(px(4.0));
        let menu = match self.query.clone().filter(|_| self.searchable()) {
            Some(query) => {
                let search_id = format!("{prefix}-search");
                menu.capture_action(cx.listener(|this, _: &MoveUp, _, cx| {
                    this.step(-1, cx);
                    cx.stop_propagation();
                }))
                .capture_action(cx.listener(|this, _: &MoveDown, _, cx| {
                    this.step(1, cx);
                    cx.stop_propagation();
                }))
                .capture_action(cx.listener(|this, _: &Enter, window, cx| {
                    this.pick_highlighted(window, cx);
                    cx.stop_propagation();
                }))
                .capture_action(cx.listener(|this, _: &Escape, window, cx| {
                    this.dismiss(window, cx);
                    cx.stop_propagation();
                }))
                .child(
                    div()
                        .debug_selector(move || search_id)
                        .flex()
                        .flex_row()
                        .flex_none()
                        .items_center()
                        .gap(px(8.0))
                        .h(px(SELECT_H))
                        .px(px(12.0))
                        .border_b_1()
                        .border_color(theme.divider)
                        .child(heroicon(icons::MAGNIFYING_GLASS).size(px(LEADING)).text_color(theme.icon))
                        .child(
                            Input::new(&query)
                                .appearance(false)
                                .h_full()
                                .px_0()
                                .type_style(Type::Small),
                        ),
                )
                .child(list(div().id(SharedString::from(format!("{prefix}-list"))).flex_1().min_h_0()).children(rows))
            }
            None => list(menu).children(rows),
        };
        deferred(
            placed(&self.trigger, menu)
                .gap(MENU_GAP)
                // A press outside the menu, the trigger included, closes it.
                .on_dismiss(cx.listener(|this, _: &gpui::MouseDownEvent, window, cx| match this.home {
                    Some(_) => this.dismiss(window, cx),
                    None => this.close(cx),
                })),
        )
        .with_priority(1)
        .into_any_element()
    }
}

/// A line in the menu that isn't an option (still reading, no matches, why a
/// list couldn't be read). A long one wraps.
fn note(text: SharedString, theme: &Theme) -> AnyElement {
    div()
        .flex()
        .flex_none()
        .items_center()
        .min_h(px(ROW_H))
        .px(px(8.0))
        .py(px(5.0))
        .text_color(theme.muted)
        .child(div().flex_1().min_w_0().child(text))
        .into_any_element()
}

/// `leading` at 16pt.
fn leading_element(leading: &Leading, theme: &Theme) -> AnyElement {
    let d = div().flex().flex_none().items_center().justify_center().size(px(LEADING));
    match leading {
        Leading::Icon(icon) => d.child(heroicon(*icon).size(px(LEADING)).text_color(theme.icon)),
        Leading::Image(image) => d.child(img(image.clone()).size(px(LEADING))),
        Leading::Loading => d.rounded(px(4.0)).bg(theme.divider),
        Leading::Custom(draw) => d.child(draw(theme)),
    }
    .into_any_element()
}

impl Render for Select {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let focused = self.focus.is_focused(window);
        let trigger = match self.header {
            Some(_) => self.render_header_trigger(cx),
            None => self.render_trigger(focused, cx),
        };
        if !self.open {
            self.scroll.follow(None);
        }
        let menu = self.open.then(|| self.render_menu(cx));
        div()
            .relative()
            .map(|d| match self.header {
                Some(min) => d.flex().min_w(px(min)).flex_shrink(1.0),
                None => d.flex_none().when(self.width == SelectWidth::Full, |d| d.w_full()),
            })
            .child(trigger)
            .children(menu)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{TestAppContext, VisualTestContext, WindowAppearance};
    use shelbi_app::theme::ThemePreference;
    use std::cell::RefCell;

    fn groups(n: usize) -> Vec<SelectGroup> {
        let names = ["Alpha", "Beta", "Gamma", "Delta", "Epsilon", "Zeta", "Eta", "Theta"];
        vec![
            SelectGroup::new((0..n).map(|i| SelectOption::new(names[i % names.len()])).collect()),
            SelectGroup::new(vec![SelectOption::new("Browse…")]).rule_before().pinned(),
        ]
    }

    #[test]
    fn a_search_keeps_matches_pinned_groups_and_says_when_nothing_matched() {
        let empty: SharedString = "No matches".into();
        let all = groups(3);
        assert_eq!(
            menu_lines(&all, "", &empty),
            [MenuLine::Option(0), MenuLine::Option(1), MenuLine::Option(2), MenuLine::Rule, MenuLine::Option(3)]
        );
        assert_eq!(menu_lines(&all, "et", &empty), [MenuLine::Option(1), MenuLine::Rule, MenuLine::Option(3)]);
        // Nothing but the pinned group: the note, then it, with no rule
        // (no group drew before it).
        assert_eq!(menu_lines(&all, "zz", &empty), [MenuLine::Note(empty.clone()), MenuLine::Option(3)]);
        let headed = vec![SelectGroup::new(vec![SelectOption::new("Zed")]).heading("Applications")];
        assert_eq!(menu_lines(&headed, "zz", &empty), [MenuLine::Note(empty)]);
    }

    #[test]
    fn typing_jumps_to_the_next_match() {
        let labels = ["Alpha", "Beta", "Bravo", "Charlie"];
        assert_eq!(typeahead(&labels, 0, "b"), Some(1));
        assert_eq!(typeahead(&labels, 1, "b"), Some(2), "the same letter again steps on");
        assert_eq!(typeahead(&labels, 2, "b"), Some(1), "and wraps");
        assert_eq!(typeahead(&labels, 1, "br"), Some(2), "more letters narrow from here");
        assert_eq!(typeahead(&labels, 0, "x"), None);
    }

    fn select(cx: &mut TestAppContext, n: usize) -> (Entity<Select>, VisualTestContext, Rc<RefCell<Vec<usize>>>) {
        cx.update(|cx| {
            cx.set_global(Theme::resolve(ThemePreference::Dark, WindowAppearance::Dark));
            gpui_kit::init(cx);
        });
        let window = cx.add_window(|_, cx| {
            let mut s = Select::new("settings-test-select", cx);
            s.set_groups(groups(n), cx);
            s.set_selected(Some(0), cx);
            s
        });
        let select = window.root(cx).unwrap();
        let picked = Rc::new(RefCell::new(Vec::new()));
        let sink = picked.clone();
        cx.update(|cx| {
            cx.subscribe(&select, move |_, event: &SelectEvent, _| {
                if let SelectEvent::Picked(ix) = event {
                    sink.borrow_mut().push(*ix)
                }
            })
            .detach()
        });
        let vcx = VisualTestContext::from_window(window.into(), cx);
        vcx.simulate_resize(gpui::size(px(600.0), px(700.0)));
        vcx.run_until_parked();
        (select, vcx, picked)
    }

    #[gpui::test]
    fn return_opens_the_arrows_move_and_return_picks(cx: &mut TestAppContext) {
        let (select, mut cx, picked) = select(cx, 4);
        let trigger = cx.debug_bounds("settings-test-select-button").unwrap();
        assert_eq!(trigger.size.height, px(SELECT_H));
        assert_eq!(trigger.size.width, px(SELECT_W));
        select.update_in(&mut cx, |s, window, cx| window.focus(&s.focus, cx));
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        let menu = cx.debug_bounds("settings-test-select-menu").expect("the menu opens");
        assert_eq!(menu.top(), trigger.bottom() + px(MENU_GAP), "4 under the trigger");
        assert!(menu.size.width >= trigger.size.width, "at least the trigger's width");
        assert!(cx.debug_bounds("settings-test-select-search").is_none(), "no search under 12 options");
        let row = cx.debug_bounds("settings-test-select-option-1").unwrap();
        assert_eq!(row.size.height, px(ROW_H));
        cx.simulate_keystrokes("down down enter");
        cx.run_until_parked();
        assert_eq!(*picked.borrow(), [2]);
        assert!(!select.read_with(&cx, |s, _| s.is_open()));
        // Escape closes without a pick; a click on a row picks it.
        cx.simulate_keystrokes("space escape");
        cx.run_until_parked();
        assert_eq!(picked.borrow().len(), 1);
        cx.simulate_keystrokes("down");
        cx.run_until_parked();
        let browse = cx.debug_bounds("settings-test-select-option-4").unwrap();
        cx.simulate_click(browse.center(), gpui::Modifiers::none());
        cx.run_until_parked();
        assert_eq!(*picked.borrow(), [2, 4]);
    }

    #[gpui::test]
    fn typing_on_the_open_menu_moves_to_a_match(cx: &mut TestAppContext) {
        let (select, mut cx, picked) = select(cx, 4);
        select.update_in(&mut cx, |s, window, cx| s.open(window, cx));
        cx.run_until_parked();
        cx.simulate_keystrokes("d enter");
        cx.run_until_parked();
        assert_eq!(*picked.borrow(), [3], "Delta");
    }

    #[gpui::test]
    fn past_twelve_options_a_search_row_filters(cx: &mut TestAppContext) {
        let (select, mut cx, picked) = select(cx, 13);
        select.update_in(&mut cx, |s, window, cx| s.open(window, cx));
        cx.run_until_parked();
        assert!(cx.debug_bounds("settings-test-select-search").is_some());
        cx.simulate_input("bet");
        cx.run_until_parked();
        select.read_with(&cx, |s, cx| assert_eq!(s.shown(cx), [1, 9, 13], "the Betas, then Browse…"));
        cx.simulate_keystrokes("down enter");
        cx.run_until_parked();
        assert_eq!(*picked.borrow(), [9]);
    }

    #[gpui::test]
    fn a_search_starts_on_the_option_it_names_and_can_pick_what_was_typed(cx: &mut TestAppContext) {
        let (select, mut cx, picked) = select(cx, 0);
        let typed = Rc::new(RefCell::new(Vec::new()));
        let sink = typed.clone();
        cx.update(|_, cx| cx.subscribe(&select, move |_, TypedPick(t): &TypedPick, _| sink.borrow_mut().push(t.clone())).detach());
        let options = |labels: &[&'static str]| vec![SelectGroup::new(labels.iter().map(|l| SelectOption::new(*l)).collect())];
        select.update_in(&mut cx, |s, window, cx| {
            s.set_search(Search::Always, "Search", cx);
            s.set_groups(options(&["old/main", "main"]), cx);
            s.set_typed(|t| SelectOption::new(format!("Use {t}")), cx);
            s.open(window, cx);
        });
        cx.run_until_parked();
        // Both have it in them; Return is for the one that is it.
        cx.simulate_input("main");
        cx.simulate_keystrokes("enter");
        assert_eq!(*picked.borrow(), [1]);
        // What was typed comes after what it matches, and alone otherwise.
        select.update_in(&mut cx, |s, window, cx| s.open(window, cx));
        cx.simulate_input("mai");
        let rows = |cx: &VisualTestContext| {
            select.read_with(cx, |s, cx| s.shown_options(cx).iter().map(|o| o.label.to_string()).collect::<Vec<_>>())
        };
        assert_eq!(rows(&cx), ["old/main", "main", "Use mai"]);
        cx.simulate_input("x");
        assert_eq!(rows(&cx), ["Use maix"], "in place of No matches");
        cx.simulate_keystrokes("enter");
        assert_eq!(*typed.borrow(), ["maix"]);
        assert_eq!(picked.borrow().len(), 1);
    }

    #[gpui::test]
    fn options_that_arrive_leave_the_keyboard_on_its_row(cx: &mut TestAppContext) {
        let (select, mut cx, picked) = select(cx, 0);
        let options = |labels: &[&'static str]| vec![SelectGroup::new(labels.iter().map(|l| SelectOption::new(*l)).collect())];
        select.update_in(&mut cx, |s, window, cx| {
            s.set_groups(options(&["Alpha", "Zeta"]), cx);
            s.set_selected(Some(1), cx);
            s.open(window, cx);
            s.set_groups(options(&["Alpha", "Beta", "Gamma", "Zeta"]), cx);
        });
        cx.run_until_parked();
        cx.simulate_keystrokes("enter");
        assert_eq!(*picked.borrow(), [3], "still Zeta");
    }

    #[gpui::test]
    fn a_disabled_or_pending_select_doesnt_open(cx: &mut TestAppContext) {
        let (select, mut cx, _) = select(cx, 3);
        select.update_in(&mut cx, |s, window, cx| {
            s.set_pending(true, cx);
            s.open(window, cx);
        });
        cx.run_until_parked();
        assert!(!select.read_with(&cx, |s, _| s.is_open()));
        assert!(cx.debug_bounds("settings-test-select-pending").is_some(), "the spinner stands in");
        select.update_in(&mut cx, |s, window, cx| {
            s.set_pending(false, cx);
            s.set_enabled(false, cx);
            s.open(window, cx);
        });
        assert!(!select.read_with(&cx, |s, _| s.is_open()));
    }
}
