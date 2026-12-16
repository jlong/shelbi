//! The Settings table (`docs:Plans/desktop-settings-redesign.md`, "Table
//! component"): the one table every Settings page draws, in place of the
//! three kits before it.
//!
//! A page keeps a [`TableState`] entity for the visit (its sort, the
//! keyboard's row, the probed width) and observes it, and each render hands
//! a [`Table`] its columns and rows. The table sorts the rows for display
//! (`shelbi_app::settings::table`, never a write), draws them, and reports
//! what the user did through the state's [`TableEvent`]s: a row opened, a
//! row action clicked, delete or the ⋮ menu asked for from the keyboard, a
//! row dropped on another, the empty state's action, Retry.
//!
//! - **Frame**: 1px `divider`, 10 corners, no fill. gpui clips to a
//!   rectangle, so the last row rounds its own hover fill instead.
//! - **Header**: 32 tall, headings in `XSmallMedium` `muted`, 16 in from the
//!   sides like the cells, a `divider` under it. A sortable heading is a
//!   button: hover turns it loud and shows `CHEVRON_UP_DOWN`; the sorted
//!   column shows its up or down chevron. Click (or Space / Return on a
//!   focused heading) cycles ascending, descending, default.
//! - **Rows**: one height per table (56 with a secondary line, else 44),
//!   16 apart, rules inset 16 between them. Hover fades in the `toolbar`
//!   fill and the row's actions; the keyboard's row takes a tint of
//!   `selection` and a focus ring inset 2; a press shows `background`.
//! - **Cells**: [`Cell`], one type per column. Every cell is one line: a
//!   multi-line text (a workflow's `description: |`) has its line breaks
//!   and runs of whitespace made single spaces as the rows come in
//!   ([`Table::rows`]), then truncates with "…" like any long line, its
//!   whole text in the tooltip.
//! - **Actions**: the right-most 64, two 24pt icon buttons 8 apart, shown on
//!   hover or selection (and while the row's menu is open), each with a
//!   tooltip and an accessible label naming the row.
//! - **Keyboard**: Tab reaches the headings, then the rows (focus enters on
//!   the first). ↑↓ move, Return opens, ⌘⌫ (Ctrl+Backspace off the Mac)
//!   asks to delete, ⇧F10 or the menu key opens ⋮, Esc hands focus back to
//!   the page, a letter jumps to the next row whose name starts with it.
//! - **Narrow**: under 640 the table keeps its name and action columns; the
//!   other columns wrap under the name as `Small` `muted` "Runner: Claude
//!   Code" lines (a column marked `wraps_as_control`, as its heading and
//!   the control itself, so it stays usable). It never scrolls sideways.
//! - **States**: loading (three skeleton rows, after 150ms), empty (icon,
//!   line, hint, action), failed (a callout with Retry).
//! - **Reorder** (Statuses): a `BARS_2` handle on hover at the far left; the
//!   row a drag would drop on shows a 2px `accent` line at its top.
//! - **Draft** (New agent, Duplicate, New workflow, New status): a row at the
//!   top holding a 280 field, ↵ and esc keycaps at its trailing edge, its
//!   error as the secondary line.

use std::cell::Cell as StdCell;
use std::f32::consts::PI;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Instant;

use gpui::{
    canvas, div, prelude::*, px, radians, AnimationExt, AnyElement, App, ClickEvent, Context, Corners, Div, Focusable,
    Entity, EventEmitter, FocusHandle, Font, FontFeatures, FontStyle, Hsla, KeyDownEvent, Role, SharedString,
    SpringAnimation, Stateful, Transformation, Window,
};
use gpui_kit::component::input::{Input, InputState};
use shelbi_app::settings::table::{self as model, Sort, SortDir, SortKey, SortValue};
use shelbi_core::StatusCategory;

use super::{callout, empty_state, CalloutTone, CARD_RADIUS, PAGE_MAX_W, ROW_PAD_X, ROW_PAD_Y, RULE_INSET, SKELETON_DELAY};
use crate::assets::{heroicon, icons, Icon};
use crate::elements::terminal::metrics::PRIMARY_FAMILY;
use crate::theme::motion::{fill_layer_corners, is_hovered, FADE_SPRING};
use crate::theme::style::{self, ButtonKind, IconButtonSize, Type, Typography, UI_FAMILY};
use crate::theme::Theme;

/// The header row's height.
pub const HEADER_H: f32 = 32.0;
/// A row with a secondary line (a name over its description).
pub const ROW_H_TWO_LINE: f32 = 56.0;
/// A row of single lines.
pub const ROW_H_ONE_LINE: f32 = 44.0;
/// Between columns.
pub const COLUMN_GAP: f32 = 16.0;
/// The least the `Name` column shrinks to beside the others.
pub const NAME_MIN_W: f32 = 200.0;
/// The row actions' column: two 24pt buttons (`IconButtonSize::Small`) 8
/// apart, right-aligned.
pub const ACTIONS_W: f32 = 64.0;
pub const ACTION_GAP: f32 = 8.0;
/// Under this width the table keeps only its name and action columns.
pub const NARROW_W: f32 = 640.0;
/// A sort chevron.
pub const SORT_CHEVRON: f32 = 12.0;
/// A sortable heading's label to its chevron.
const CHEVRON_GAP: f32 = 4.0;
/// The reorder handle's column.
pub const HANDLE_W: f32 = 16.0;
/// The drop target's line along its top edge.
pub const DROP_LINE: f32 = 2.0;
/// The draft row's field.
pub const DRAFT_FIELD_W: f32 = 280.0;
/// A skeleton bar's height and corners (the scaffold's `skeleton()`'s), and
/// its three bars' shares of the row.
pub const SKELETON_BAR_H: f32 = 12.0;
const SKELETON_BAR_RADIUS: f32 = 4.0;
pub const SKELETON_BARS: [f32; 3] = [0.40, 0.25, 0.15];
/// Pills: 20 tall, 6 across, 6 corners; 4 apart in a `Pills` cell.
pub const PILL_H: f32 = 20.0;
pub const PILL_PAD_X: f32 = 6.0;
pub const PILL_RADIUS: f32 = 6.0;
pub const PILLS_GAP: f32 = 4.0;
/// A `StatusGlyphs` cell's entries, and a glyph to its name.
pub const GLYPHS_GAP: f32 = 12.0;
const GLYPH_LABEL_GAP: f32 = 4.0;
/// A `Name` cell's badge after the name; the customized dot before it.
const BADGE_GAP: f32 = 6.0;
const DOT_GAP: f32 = 8.0;
/// A `Status` cell's dot (and the customized dot).
pub const STATUS_DOT: f32 = 6.0;
/// A keycap: 24 tall, at least 32 wide, 4 apart.
pub const KEYCAP_H: f32 = 24.0;
pub const KEYCAP_MIN_W: f32 = 32.0;
const KEYCAP_GAP: f32 = 4.0;
/// A wrapped control's heading to the control, and half of it above the
/// line.
const WRAPPED_CONTROL_GAP: f32 = 8.0;
/// How much of `selection` the keyboard's row fills with: 22% slate in
/// Dark, 16% in Light, against the hover's 10% and 8%.
const SELECTED_TINT: f32 = 0.4;
/// The keyboard's row's ring, inside the row.
const SELECTED_RING_INSET: f32 = 2.0;
/// The table's width before it has painted once.
const FIRST_WIDTH: f32 = PAGE_MAX_W;
/// What an empty cell says (one word for absence, everywhere).
pub const NONE: &str = "None";

/// Where a column's content sits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Align {
    Left,
    Right,
}

/// How wide a column is.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Width {
    /// What the fixed columns leave (the `Name` column), at least
    /// [`NAME_MIN_W`].
    Grow,
    Fixed(f32),
}

/// A column: its key (for sorting, and the `<table>-heading-<key>` debug
/// selector), its heading, width and alignment, and whether it sorts.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Column {
    pub key: SortKey,
    pub heading: &'static str,
    pub width: Width,
    pub align: Align,
    pub sortable: bool,
    /// Narrow, its cells (controls) wrap under the name as themselves
    /// rather than as a line of text ([`Column::wraps_as_control`]).
    pub control: bool,
}

impl Column {
    /// The `Name` column: grows, left.
    pub fn name(key: &'static str, heading: &'static str) -> Column {
        Column { key: SortKey(key), heading, width: Width::Grow, align: Align::Left, sortable: false, control: false }
    }

    /// A fixed column, left.
    pub fn fixed(key: &'static str, heading: &'static str, width: f32) -> Column {
        Column {
            key: SortKey(key),
            heading,
            width: Width::Fixed(width),
            align: Align::Left,
            sortable: false,
            control: false,
        }
    }

    /// Right-aligned (`Number`, `Keys`).
    pub fn right(self) -> Column {
        Column { align: Align::Right, ..self }
    }

    /// Its heading sorts the table.
    pub fn sortable(self) -> Column {
        Column { sortable: true, ..self }
    }

    /// Its cells are controls (`Cell::Element`: keycaps, a quiet Select):
    /// under [`NARROW_W`] they wrap under the name as the control itself,
    /// so it stays usable, not as a line of text.
    pub fn wraps_as_control(self) -> Column {
        Column { control: true, ..self }
    }
}

/// A pill's (or a badge's) tone: its chip tint and its text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(not(any(test, feature = "visual-check")), allow(dead_code))]
pub enum Tone {
    Neutral,
    Success,
    Warning,
    Error,
    Accent,
}

impl Tone {
    /// (text, fill).
    fn colors(self, theme: &Theme) -> (Hsla, Hsla) {
        match self {
            Tone::Neutral => (theme.form_text, theme.background),
            Tone::Success => (theme.success, theme.green_tint),
            Tone::Warning => (theme.warning, theme.yellow_tint),
            Tone::Error => (theme.error, theme.red_tint),
            // No accent tint role: the accent at the chip tints' opacity
            // (the neutral pill's `background`).
            Tone::Accent => (theme.accent, theme.accent.opacity(theme.background.a)),
        }
    }
}

/// A `Status` cell's dot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(not(feature = "visual-check"), allow(dead_code))]
pub enum StatusTone {
    /// Local, Reachable.
    Ok,
    /// Checking.
    Checking,
    /// Unreachable, failed.
    Failed,
}

impl StatusTone {
    fn color(self, theme: &Theme) -> Hsla {
        match self {
            StatusTone::Ok => theme.icon_green,
            StatusTone::Checking => theme.warning,
            StatusTone::Failed => theme.error,
        }
    }
}

/// A pill: a label in a tone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pill {
    pub label: SharedString,
    pub tone: Tone,
}

impl Pill {
    pub fn new(label: impl Into<SharedString>, tone: Tone) -> Pill {
        Pill { label: label.into(), tone }
    }

    pub fn neutral(label: impl Into<SharedString>) -> Pill {
        Pill::new(label, Tone::Neutral)
    }
}

/// A `Name` cell: the name, up to one badge after it, an optional secondary
/// line (an error when the row can't be read), and the customized dot.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Name {
    pub name: SharedString,
    pub badge: Option<SharedString>,
    pub secondary: Option<SharedString>,
    /// The secondary line is the row's error (`error`, not `muted`).
    pub error: bool,
    /// A 6pt `accent` dot before the name (a customized keybinding).
    pub dot: bool,
}

impl Name {
    pub fn new(name: impl Into<SharedString>) -> Name {
        Name { name: name.into(), ..Name::default() }
    }

    pub fn badge(self, badge: impl Into<SharedString>) -> Name {
        Name { badge: Some(badge.into()), ..self }
    }

    pub fn secondary(self, line: impl Into<SharedString>) -> Name {
        Name { secondary: Some(line.into()), ..self }
    }

    /// `message` as the row's error line.
    pub fn error(self, message: impl Into<SharedString>) -> Name {
        Name { secondary: Some(message.into()), error: true, ..self }
    }

    pub fn dot(self, dot: bool) -> Name {
        Name { dot, ..self }
    }
}

/// One cell: the column's type decides how it draws.
pub enum Cell {
    Name(Name),
    /// `Base` `foreground`, an optional `Small` `muted` line under it.
    Text { text: SharedString, secondary: Option<SharedString> },
    /// The terminal face at 13/18: IDs, branches, hosts, hex.
    Mono(SharedString),
    /// `Small`, middle-truncated to the first segment and the last two.
    #[cfg_attr(not(feature = "visual-check"), allow(dead_code))]
    Path(SharedString),
    /// `Base`, tabular figures, right-aligned.
    Number(i64),
    #[cfg_attr(not(feature = "visual-check"), allow(dead_code))]
    Status { tone: StatusTone, label: SharedString },
    #[cfg_attr(not(any(test, feature = "visual-check")), allow(dead_code))]
    Pill(Pill),
    /// Pills 4 apart; past the column's width a `+N` pill listing the rest.
    Pills(Vec<Pill>),
    /// The board's status glyphs with their names, 12 apart, `+N` past the
    /// width.
    #[cfg_attr(not(any(test, feature = "visual-check")), allow(dead_code))]
    StatusGlyphs(Vec<(StatusCategory, SharedString)>),
    /// Keycaps, one per chord, right-aligned.
    Keys(Vec<SharedString>),
    /// "None" in `muted`.
    Empty,
    /// A control (a quiet Select or text field, keycaps), with the text it
    /// sorts by and wraps as when narrow (or, in a column marked
    /// `wraps_as_control`, the control itself).
    Element { element: AnyElement, text: SharedString },
}

impl Cell {
    pub fn text(text: impl Into<SharedString>) -> Cell {
        Cell::Text { text: text.into(), secondary: None }
    }

    pub fn text_over(text: impl Into<SharedString>, secondary: impl Into<SharedString>) -> Cell {
        Cell::Text { text: text.into(), secondary: Some(secondary.into()) }
    }

    /// What the column sorts by.
    pub fn sort_value(&self) -> SortValue {
        match self {
            Cell::Name(n) => n.name.to_string().into(),
            Cell::Text { text, .. } | Cell::Mono(text) | Cell::Path(text) => text.to_string().into(),
            Cell::Number(n) => SortValue::Number(*n),
            Cell::Status { label, .. } => label.to_string().into(),
            Cell::Pill(p) => p.label.to_string().into(),
            Cell::Pills(p) => p.first().map(|p| p.label.to_string()).into(),
            Cell::StatusGlyphs(g) => g.first().map(|(_, n)| n.to_string()).into(),
            Cell::Keys(k) => k.first().map(|k| k.to_string()).into(),
            Cell::Empty => SortValue::Missing,
            Cell::Element { text, .. } => text.to_string().into(),
        }
    }

    /// The cell as one line of text (a narrow table's wrapped columns).
    pub fn summary(&self) -> String {
        let join = |items: Vec<String>| if items.is_empty() { NONE.to_string() } else { items.join(", ") };
        match self {
            Cell::Name(n) => n.name.to_string(),
            Cell::Text { text, .. } | Cell::Mono(text) | Cell::Path(text) => text.to_string(),
            Cell::Number(n) => n.to_string(),
            Cell::Status { label, .. } => label.to_string(),
            Cell::Pill(p) => p.label.to_string(),
            Cell::Pills(p) => join(p.iter().map(|p| p.label.to_string()).collect()),
            Cell::StatusGlyphs(g) => join(g.iter().map(|(_, n)| n.to_string()).collect()),
            Cell::Keys(k) => join(k.iter().map(|k| k.to_string()).collect()),
            Cell::Empty => NONE.to_string(),
            Cell::Element { text, .. } => text.to_string(),
        }
    }

    /// The cell with its text made one line (`model::one_line`): every
    /// cell draws on single lines, and gpui's line shaper can't take a
    /// newline.
    fn one_line(self) -> Cell {
        let name = |n: Name| Name {
            name: line(n.name),
            badge: n.badge.map(line),
            secondary: n.secondary.map(line),
            ..n
        };
        let pill = |p: Pill| Pill { label: line(p.label), ..p };
        match self {
            Cell::Name(n) => Cell::Name(name(n)),
            Cell::Text { text, secondary } => Cell::Text { text: line(text), secondary: secondary.map(line) },
            Cell::Mono(text) => Cell::Mono(line(text)),
            Cell::Path(text) => Cell::Path(line(text)),
            Cell::Status { tone, label } => Cell::Status { tone, label: line(label) },
            Cell::Pill(p) => Cell::Pill(pill(p)),
            Cell::Pills(p) => Cell::Pills(p.into_iter().map(pill).collect()),
            Cell::StatusGlyphs(g) => Cell::StatusGlyphs(g.into_iter().map(|(c, n)| (c, line(n))).collect()),
            Cell::Keys(k) => Cell::Keys(k.into_iter().map(line).collect()),
            Cell::Element { element, text } => Cell::Element { element, text: line(text) },
            cell @ (Cell::Number(_) | Cell::Empty) => cell,
        }
    }

    /// Whether the cell draws a line under its first (and so wants a
    /// two-line row).
    fn two_line(&self) -> bool {
        matches!(self, Cell::Name(Name { secondary: Some(_), .. }) | Cell::Text { secondary: Some(_), .. })
    }
}

/// `text` as one line, kept as it is (no copy) when it already is one.
fn line(text: SharedString) -> SharedString {
    match model::one_line(&text) {
        std::borrow::Cow::Borrowed(_) => text,
        std::borrow::Cow::Owned(line) => line.into(),
    }
}

/// A row action: a 24pt icon button with a tooltip ("Edit agent") and an
/// accessible label naming the row ("Edit developer").
#[derive(Clone)]
pub struct RowAction {
    /// Reported in [`TableEvent::Action`], and the button's debug selector
    /// `<table>-<id>-<row>`.
    pub id: &'static str,
    pub icon: Icon,
    pub tooltip: SharedString,
    pub label: SharedString,
    /// Its menu is open: the button stays shown and held.
    pub open: bool,
    /// Where it paints, for a menu to hang from.
    pub anchor: Option<style::Anchor>,
    /// Why it can't be used: it stays shown at 40%, this as its tooltip,
    /// and a click does nothing (Delete status, for a status in use).
    pub disabled: Option<SharedString>,
}

impl RowAction {
    pub fn new(id: &'static str, icon: Icon, tooltip: impl Into<SharedString>, label: impl Into<SharedString>) -> Self {
        RowAction { id, icon, tooltip: tooltip.into(), label: label.into(), open: false, anchor: None, disabled: None }
    }

    /// Dimmed, `why` as its tooltip; a click does nothing.
    pub fn disabled(self, why: impl Into<SharedString>) -> Self {
        RowAction { disabled: Some(why.into()), ..self }
    }

    pub fn open(self, open: bool) -> Self {
        RowAction { open, ..self }
    }

    pub fn anchor(self, anchor: &style::Anchor) -> Self {
        RowAction { anchor: Some(anchor.clone()), ..self }
    }
}

/// The accessible label for row action `verb` on row `name`: "Edit
/// developer".
pub fn action_label(verb: &str, name: &str) -> String {
    format!("{verb} {name}")
}

/// A row: its id (stable across sorts: the keyboard's row and the debug
/// selectors `<table>-row-<id>` key on it), one cell per column, its
/// actions, and what its keys do.
pub struct Row {
    pub id: SharedString,
    pub cells: Vec<Cell>,
    pub actions: Vec<RowAction>,
    /// A click (or Return) opens it ([`TableEvent::Open`]).
    pub opens: bool,
    /// ⌘⌫ asks to delete it ([`TableEvent::Delete`]).
    pub deletes: bool,
    /// ⇧F10 opens its ⋮ menu ([`TableEvent::Menu`]).
    pub menu: bool,
}

impl Row {
    pub fn new(id: impl Into<SharedString>, cells: Vec<Cell>) -> Row {
        Row { id: id.into(), cells, actions: Vec::new(), opens: true, deletes: false, menu: false }
    }

    pub fn actions(self, actions: Vec<RowAction>) -> Row {
        Row { actions, ..self }
    }

    /// A row whose cells are controls: clicking it does nothing.
    pub fn inert(self) -> Row {
        Row { opens: false, ..self }
    }

    pub fn deletes(self, deletes: bool) -> Row {
        Row { deletes, ..self }
    }

    pub fn menu(self, menu: bool) -> Row {
        Row { menu, ..self }
    }

    /// The name the keyboard's type-to-jump matches (the first `Name`
    /// cell's).
    fn name(&self) -> String {
        self.cells
            .iter()
            .find_map(|c| match c {
                Cell::Name(n) => Some(n.name.to_string()),
                _ => None,
            })
            .unwrap_or_default()
    }
}

/// The empty state: an icon, what's missing, how to add it, and the action.
#[derive(Debug, Clone, PartialEq)]
pub struct Empty {
    pub icon: Icon,
    pub title: SharedString,
    pub hint: SharedString,
    /// The action's label; a click is [`TableEvent::EmptyAction`].
    pub action: Option<(Icon, SharedString)>,
}

/// A table that couldn't be read: "Couldn't read workspaces." and the
/// error; Retry is [`TableEvent::Retry`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Failure {
    pub message: SharedString,
    pub detail: SharedString,
}

/// What the table's body shows.
#[derive(Debug, Clone, PartialEq)]
pub enum Body {
    Rows,
    Loading,
    Empty(Empty),
    Failed(Failure),
}

/// The inline draft row: the page's field, its placeholder and error.
pub struct Draft {
    pub input: Entity<InputState>,
    pub placeholder: SharedString,
    pub error: Option<SharedString>,
}

/// What the user did, reported through the [`TableState`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TableEvent {
    /// Row clicked, or Return on it.
    Open(SharedString),
    /// Row action `action` clicked on `row`.
    Action { row: SharedString, action: &'static str },
    /// ⌘⌫ on a row that deletes.
    Delete(SharedString),
    /// ⇧F10 or the menu key on a row with a ⋮ menu.
    Menu(SharedString),
    /// A heading changed the sort.
    Sorted(Sort),
    /// Row `dragged` dropped on row `onto` (reorder tables).
    Reordered { dragged: SharedString, onto: SharedString },
    /// The empty state's action.
    EmptyAction,
    /// The failure callout's Retry.
    Retry,
    /// Esc: the page takes focus back.
    Escape,
}

/// A table's state for the page's visit: its sort, the keyboard's row, and
/// what the last render laid out. Sorting is a view: it lives here, not in
/// any file.
pub struct TableState {
    id: SharedString,
    sort: Sort,
    /// The keyboard's row, by id, so it stays on its row through a sort.
    selected: Option<SharedString>,
    body: FocusHandle,
    headings: Vec<(SortKey, FocusHandle)>,
    /// The last render's rows, in display order: (id, name, opens, deletes,
    /// menu), for the keys.
    shown: Vec<ShownRow>,
    /// The frame's width as last painted.
    width: Rc<StdCell<Option<f32>>>,
    /// When the body went to Loading (skeletons show 150ms after).
    loading_since: Option<Instant>,
    /// Draw row `id`'s drop line without a drag (the visual frames).
    #[cfg(any(test, feature = "visual-check"))]
    drop_preview: Option<SharedString>,
}

#[derive(Debug, Clone)]
struct ShownRow {
    id: SharedString,
    name: String,
    opens: bool,
    deletes: bool,
    menu: bool,
}

impl EventEmitter<TableEvent> for TableState {}

impl TableState {
    /// A table named `id`: its debug selectors are `<id>-…`
    /// (`settings-agents-row-developer`).
    pub fn new(id: impl Into<SharedString>, cx: &mut Context<Self>) -> Self {
        TableState {
            id: id.into(),
            sort: Sort::Default,
            selected: None,
            body: cx.focus_handle().tab_stop(true),
            headings: Vec::new(),
            shown: Vec::new(),
            width: Rc::new(StdCell::new(None)),
            loading_since: None,
            #[cfg(any(test, feature = "visual-check"))]
            drop_preview: None,
        }
    }

    #[cfg(test)]
    pub fn sort(&self) -> Sort {
        self.sort
    }

    pub fn set_sort(&mut self, sort: Sort, cx: &mut Context<Self>) {
        if self.sort != sort {
            self.sort = sort;
            cx.emit(TableEvent::Sorted(sort));
            cx.notify();
        }
    }

    /// A click on (or Space / Return at) column `key`'s heading.
    pub fn cycle(&mut self, key: SortKey, cx: &mut Context<Self>) {
        self.set_sort(self.sort.cycle(key), cx);
    }

    /// The keyboard's row.
    #[cfg(test)]
    pub fn selected(&self) -> Option<&SharedString> {
        self.selected.as_ref()
    }

    pub fn select(&mut self, id: Option<SharedString>, cx: &mut Context<Self>) {
        if self.selected != id {
            self.selected = id;
            cx.notify();
        }
    }

    /// The rows' focus (Tab from the last heading lands here).
    #[cfg(test)]
    pub fn focus_handle(&self) -> &FocusHandle {
        &self.body
    }

    /// Put the keyboard in the rows, on the first row if none is selected.
    pub fn focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.body, cx);
        if self.selected.is_none() {
            self.selected = self.shown.first().map(|r| r.id.clone());
        }
        cx.notify();
    }

    /// Column `key`'s heading's focus.
    pub fn heading_focus(&mut self, key: SortKey, cx: &mut App) -> FocusHandle {
        if let Some((_, h)) = self.headings.iter().find(|(k, _)| *k == key) {
            return h.clone();
        }
        let handle = cx.focus_handle().tab_stop(true);
        self.headings.push((key, handle.clone()));
        handle
    }

    /// Draw row `id`'s drop line as if a drag were over it.
    #[cfg(any(test, feature = "visual-check"))]
    #[cfg_attr(not(feature = "visual-check"), allow(dead_code))]
    pub fn preview_drop(&mut self, id: Option<SharedString>) {
        self.drop_preview = id;
    }

    /// Show the skeletons now rather than after their delay.
    #[cfg(any(test, feature = "visual-check"))]
    #[cfg_attr(not(feature = "visual-check"), allow(dead_code))]
    pub fn skip_skeleton_delay(&mut self) {
        self.loading_since = Some(Instant::now() - SKELETON_DELAY);
    }

    /// Note the body is loading; redraw once the skeletons are due.
    fn loading(&mut self, cx: &mut Context<Self>) {
        if self.loading_since.is_some() {
            return;
        }
        self.loading_since = Some(Instant::now());
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SKELETON_DELAY).await;
            this.update(cx, |_, cx| cx.notify()).ok();
        })
        .detach();
    }

    fn skeleton_due(&self) -> bool {
        self.loading_since.is_some_and(|t| t.elapsed() >= SKELETON_DELAY)
    }

    fn selected_ix(&self) -> Option<usize> {
        let id = self.selected.as_ref()?;
        self.shown.iter().position(|r| &r.id == id)
    }

    /// The rows' keys: only while the rows hold the focus themselves, not a
    /// control inside them (a draft row's field, a quiet name field or
    /// Select), whose Return and typing are its own.
    fn key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if !self.body.is_focused(window) {
            return;
        }
        let stroke = &event.keystroke;
        let m = stroke.modifiers;
        let row = self.selected_ix().and_then(|i| self.shown.get(i).cloned());
        let platform = if cfg!(target_os = "macos") { m.platform } else { m.control };
        match stroke.key.as_str() {
            "up" | "down" if !m.modified() => {
                let delta = if stroke.key == "up" { -1 } else { 1 };
                let next = model::step(self.shown.len(), self.selected_ix(), delta);
                self.select(next.map(|i| self.shown[i].id.clone()), cx);
            }
            "enter" if !m.modified() => match row {
                Some(r) if r.opens => cx.emit(TableEvent::Open(r.id)),
                _ => return,
            },
            "backspace" if platform => match row {
                Some(r) if r.deletes => cx.emit(TableEvent::Delete(r.id)),
                _ => return,
            },
            "f10" if m.shift => match row {
                Some(r) if r.menu => cx.emit(TableEvent::Menu(r.id)),
                _ => return,
            },
            "menu" => match row {
                Some(r) if r.menu => cx.emit(TableEvent::Menu(r.id)),
                _ => return,
            },
            "escape" => {
                window.blur(cx);
                cx.emit(TableEvent::Escape);
                cx.notify();
            }
            "tab" => {
                if m.shift {
                    window.focus_prev(cx);
                } else {
                    window.focus_next(cx);
                }
            }
            _ => {
                let letter = stroke
                    .key_char
                    .as_deref()
                    .filter(|_| !m.control && !m.platform && !m.alt)
                    .and_then(|s| {
                        let mut chars = s.chars();
                        chars.next().filter(|c| c.is_alphanumeric() && chars.next().is_none())
                    });
                let Some(letter) = letter else {
                    return;
                };
                let names: Vec<&str> = self.shown.iter().map(|r| r.name.as_str()).collect();
                match model::jump(&names, self.selected_ix(), letter) {
                    Some(i) => self.select(Some(self.shown[i].id.clone()), cx),
                    None => return,
                }
            }
        }
        cx.stop_propagation();
    }

    /// A sortable heading's keys: Space or Return cycles, Tab moves on.
    fn heading_key(&mut self, key: SortKey, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let m = event.keystroke.modifiers;
        match event.keystroke.key.as_str() {
            "space" | "enter" if !m.modified() => self.cycle(key, cx),
            "tab" if m.shift => window.focus_prev(cx),
            "tab" => window.focus_next(cx),
            _ => return,
        }
        cx.stop_propagation();
    }
}

/// A row being dragged by its handle.
#[derive(Debug, Clone)]
pub struct RowDrag {
    table: SharedString,
    id: SharedString,
    name: SharedString,
}

/// The row that follows the pointer (a reorderable list outside a table,
/// Settings ▸ Navigation's, draws the same one).
pub struct RowGhost(pub SharedString);

impl Render for RowGhost {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *cx.global::<Theme>();
        style::popover(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .px(px(12.0))
                .h(px(32.0))
                .type_style(Type::Base)
                .text_color(theme.text_loud),
            &theme,
        )
        .child(heroicon(icons::BARS_2).size(px(HANDLE_W)).text_color(theme.icon))
        .child(self.0.clone())
    }
}

/// A table for one render: built by the page, drawn over its
/// [`TableState`].
#[derive(IntoElement)]
pub struct Table {
    state: Entity<TableState>,
    columns: Vec<Column>,
    rows: Vec<Row>,
    body: Body,
    draft: Option<Draft>,
    reorder: bool,
    keep_columns: bool,
    two_line: bool,
}

impl Table {
    pub fn new(state: &Entity<TableState>, columns: Vec<Column>) -> Table {
        Table {
            state: state.clone(),
            columns,
            rows: Vec::new(),
            body: Body::Rows,
            draft: None,
            reorder: false,
            keep_columns: false,
            two_line: false,
        }
    }

    /// The rows, each cell's text made one line here, once, so every
    /// page's tables draw (and measure, sort and wrap) single lines.
    pub fn rows(self, rows: Vec<Row>) -> Table {
        let rows = rows
            .into_iter()
            .map(|row| Row { cells: row.cells.into_iter().map(Cell::one_line).collect(), ..row })
            .collect();
        Table { rows, ..self }
    }

    pub fn body(self, body: Body) -> Table {
        Table { body, ..self }
    }

    pub fn draft(self, draft: Option<Draft>) -> Table {
        Table { draft, ..self }
    }

    /// The rows reorder by drag (their order is the user's data): a handle
    /// on hover, the drop line, [`TableEvent::Reordered`].
    pub fn reorder(self, reorder: bool) -> Table {
        Table { reorder, ..self }
    }

    /// Never wrap the columns under the name when narrow: for a table whose
    /// columns are controls that fit a narrow column as they are (Terminal's
    /// ANSI colors), which would otherwise wrap to text no one can edit.
    pub fn keep_columns(self) -> Table {
        Table { keep_columns: true, ..self }
    }

    /// Two-line rows (56) though no `Name` or `Text` cell has a second line:
    /// for a table whose name column is a control cell that draws its own
    /// (the workflow editor's statuses, a glyph and a name over its
    /// category).
    pub fn two_line(self) -> Table {
        Table { two_line: true, ..self }
    }
}

/// The columns' widths in a table `width` wide (its frame included): the
/// fixed ones as declared, the growing one what they leave, at least
/// [`NAME_MIN_W`].
pub fn column_widths(columns: &[&Column], width: f32, handle: bool, actions: bool) -> Vec<f32> {
    let mut inner = width - 2.0 - 2.0 * ROW_PAD_X;
    let mut parts = columns.len();
    if handle {
        inner -= HANDLE_W;
        parts += 1;
    }
    if actions {
        inner -= ACTIONS_W;
        parts += 1;
    }
    inner -= COLUMN_GAP * parts.saturating_sub(1) as f32;
    let fixed: f32 = columns
        .iter()
        .map(|c| match c.width {
            Width::Fixed(w) => w,
            Width::Grow => 0.0,
        })
        .sum();
    let growers = columns.iter().filter(|c| c.width == Width::Grow).count().max(1) as f32;
    let grow = ((inner - fixed) / growers).max(NAME_MIN_W);
    columns
        .iter()
        .map(|c| match c.width {
            Width::Fixed(w) => w,
            Width::Grow => grow,
        })
        .collect()
}

/// How the table lays out this render.
struct Layout<'a> {
    id: SharedString,
    theme: Theme,
    /// The columns shown in their own place (narrow: the name only), with
    /// their indices into the rows' cells.
    shown: Vec<(usize, &'a Column)>,
    /// The columns wrapped under the name (narrow only).
    wrapped: Vec<(usize, &'a Column)>,
    widths: Vec<f32>,
    narrow: bool,
    row_h: f32,
    actions: bool,
    reorder: bool,
    focused: bool,
}

impl RenderOnce for Table {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = *cx.global::<Theme>();
        let Table { state, columns, rows, body, draft, reorder, keep_columns, two_line } = self;
        let (id, sort, width_cell) = {
            let s = state.read(cx);
            (s.id.clone(), s.sort, s.width.clone())
        };
        let width = width_cell.get().unwrap_or(FIRST_WIDTH);
        let narrow = width < NARROW_W && !keep_columns;
        let focused = state.read(cx).body.is_focused(window);

        let order = model::order(&rows, sort, |row, key| {
            columns
                .iter()
                .position(|c| c.key == key)
                .and_then(|i| row.cells.get(i))
                .map_or(SortValue::Missing, Cell::sort_value)
        });
        let actions = rows.iter().any(|r| !r.actions.is_empty());
        let name_ix = columns.iter().position(|c| c.width == Width::Grow).unwrap_or(0);
        let (shown, wrapped): (Vec<_>, Vec<_>) = if narrow {
            columns.iter().enumerate().partition(|(i, _)| *i == name_ix)
        } else {
            (columns.iter().enumerate().collect(), Vec::new())
        };
        let shown_cols: Vec<&Column> = shown.iter().map(|(_, c)| *c).collect();
        let widths = column_widths(&shown_cols, width, reorder, actions);
        let two_line = two_line
            || rows.iter().any(|r| r.cells.iter().any(Cell::two_line))
            || draft.as_ref().is_some_and(|d| d.error.is_some());
        let layout = Layout {
            id: id.clone(),
            theme,
            shown,
            wrapped,
            widths,
            narrow,
            row_h: if two_line { ROW_H_TWO_LINE } else { ROW_H_ONE_LINE },
            actions,
            reorder,
            focused,
        };

        // What the keys act on, in display order; focus entering the rows
        // lands on the first.
        let shown_rows: Vec<ShownRow> = order
            .iter()
            .map(|&i| {
                let r = &rows[i];
                ShownRow { id: r.id.clone(), name: r.name(), opens: r.opens, deletes: r.deletes, menu: r.menu }
            })
            .collect();
        let loading = body == Body::Loading;
        let selected = state.update(cx, |s, cx| {
            s.shown = shown_rows;
            let gone = s.selected.as_ref().is_some_and(|id| !s.shown.iter().any(|r| &r.id == id));
            if gone || (focused && s.selected.is_none()) {
                s.selected = if focused { s.shown.first().map(|r| r.id.clone()) } else { None };
            }
            if loading {
                s.loading(cx);
            } else {
                s.loading_since = None;
            }
            s.selected.clone()
        });

        // The frame records its width each paint; a change redraws, so the
        // columns (and the narrow wrap) follow the page's width.
        let probe = {
            let width_cell = width_cell.clone();
            canvas(
                move |bounds, _, _| f32::from(bounds.size.width),
                move |_, w, window, cx| {
                    let before = width_cell.replace(Some(w));
                    // A refresh while the frame draws is dropped: ask for
                    // the next one once this one is done.
                    if before.is_none_or(|b| (b - w).abs() > 0.5) {
                        window.defer(cx, |window, _| window.refresh());
                    }
                },
            )
            .absolute()
            .top_0()
            .left_0()
            .size_full()
        };

        let frame = div()
            .debug_selector({
                let id = id.clone();
                move || format!("{id}-table")
            })
            .relative()
            .flex()
            .flex_col()
            .w_full()
            .rounded(px(CARD_RADIUS))
            .border_1()
            .border_color(theme.divider)
            .child(probe);

        match body {
            Body::Empty(empty) => frame.child(render_empty(&id, empty, &state, &theme)).into_any_element(),
            Body::Failed(failure) => frame.child(render_failed(&id, failure, &state, &theme)).into_any_element(),
            Body::Loading => {
                let due = state.read(cx).skeleton_due();
                frame
                    .child(render_header(&layout, sort, &state, window, cx))
                    .child(render_skeletons(&layout, due))
                    .into_any_element()
            }
            Body::Rows => {
                let mut list: Vec<AnyElement> = Vec::new();
                let total = order.len() + usize::from(draft.is_some());
                let mut slot = 0;
                if let Some(draft) = draft {
                    list.push(render_draft(&layout, draft, window, cx));
                    slot += 1;
                }
                let mut rows: Vec<Option<Row>> = rows.into_iter().map(Some).collect();
                let preview = state.read(cx).preview_target();
                for i in order {
                    let Some(row) = rows[i].take() else { continue };
                    if slot > 0 {
                        list.push(rule(&theme));
                    }
                    let is_selected = selected.as_ref() == Some(&row.id);
                    let last = slot + 1 == total;
                    let drop_here = preview.as_ref() == Some(&row.id);
                    list.push(render_row(&layout, &state, row, is_selected, last, drop_here, window));
                    slot += 1;
                }
                let body = state.read(cx).body.clone();
                let rows_el = div()
                    .id(SharedString::from(format!("{id}-rows")))
                    .debug_selector({
                        let id = id.clone();
                        move || format!("{id}-rows")
                    })
                    .track_focus(&body)
                    .role(Role::Table)
                    .flex()
                    .flex_col()
                    .on_key_down({
                        let state = state.clone();
                        move |event: &KeyDownEvent, window, cx| {
                            state.update(cx, |s, cx| s.key(event, window, cx));
                        }
                    })
                    .children(list);
                frame
                    .child(render_header(&layout, sort, &state, window, cx))
                    .child(rows_el)
                    .into_any_element()
            }
        }
    }
}

impl TableState {
    #[cfg(any(test, feature = "visual-check"))]
    fn preview_target(&self) -> Option<SharedString> {
        self.drop_preview.clone()
    }

    #[cfg(not(any(test, feature = "visual-check")))]
    fn preview_target(&self) -> Option<SharedString> {
        None
    }
}

/// A 1px `divider` rule between rows, inset 16 from both edges.
fn rule(theme: &Theme) -> AnyElement {
    div().flex_none().h(px(1.0)).mx(px(RULE_INSET)).bg(theme.divider).into_any_element()
}

/// A column's slot: its width, its alignment.
fn slot(width: f32, column: &Column) -> Div {
    let d = div().flex().flex_row().flex_none().items_center().min_w_0().w(px(width));
    match column.align {
        Align::Left => d,
        Align::Right => d.justify_end(),
    }
}

/// The header row: 32 tall, headings `XSmallMedium` `muted`, a rule under.
fn render_header(
    layout: &Layout,
    sort: Sort,
    state: &Entity<TableState>,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let theme = &layout.theme;
    let mut row = div()
        .flex()
        .flex_row()
        .flex_none()
        .items_center()
        .gap(px(COLUMN_GAP))
        .h(px(HEADER_H))
        .px(px(ROW_PAD_X))
        .type_style(Type::XSmallMedium)
        .text_color(theme.muted);
    if layout.reorder {
        row = row.child(div().flex_none().w(px(HANDLE_W)));
    }
    for ((_, column), width) in layout.shown.iter().zip(&layout.widths) {
        let heading = if column.sortable {
            sort_heading(layout, column, sort.dir(column.key), state, window, cx).into_any_element()
        } else {
            div().truncate().child(column.heading).into_any_element()
        };
        row = row.child(slot(*width, column).child(heading));
    }
    if layout.actions {
        row = row.child(div().flex_none().w(px(ACTIONS_W)));
    }
    div()
        .flex()
        .flex_col()
        .child(row)
        .child(div().h(px(1.0)).bg(theme.divider))
        .into_any_element()
}

/// The up chevron: `CHEVRON_DOWN_SMALL` turned over (its up twin isn't
/// vendored yet).
fn chevron_up() -> gpui::Svg {
    heroicon(icons::CHEVRON_DOWN_SMALL)
        .size(px(SORT_CHEVRON))
        .with_transformation(Transformation::rotate(radians(PI)))
}

/// A sortable heading: a button. Hover (or focus) turns it loud and shows
/// the up-down chevron; the sorted column shows its direction.
fn sort_heading(
    layout: &Layout,
    column: &Column,
    dir: Option<SortDir>,
    state: &Entity<TableState>,
    window: &mut Window,
    cx: &mut App,
) -> Stateful<Div> {
    let theme = &layout.theme;
    let key = column.key;
    let focus = state.update(cx, |s, cx| s.heading_focus(key, cx));
    let focused = focus.is_focused(window);
    let id = SharedString::from(format!("{}-heading-{}", layout.id, key.0));
    let group = id.clone();
    let loud = theme.text_loud;
    let chevron = match dir {
        Some(SortDir::Asc) => chevron_up().text_color(loud).into_any_element(),
        Some(SortDir::Desc) => heroicon(icons::CHEVRON_DOWN_SMALL)
            .size(px(SORT_CHEVRON))
            .text_color(loud)
            .into_any_element(),
        None => {
            let d = div().flex_none().child(heroicon(icons::CHEVRON_UP_DOWN).size(px(SORT_CHEVRON)).text_color(theme.icon));
            if focused {
                d.into_any_element()
            } else {
                d.invisible().group_hover(group.clone(), |s| s.visible()).into_any_element()
            }
        }
    };
    // A right-aligned column's label sits flush with its values: the
    // chevron hangs past it, into the 16 between columns (12 + its 4 gap).
    let chevron = match column.align {
        Align::Left => chevron,
        Align::Right => div()
            .absolute()
            .top_0()
            .bottom_0()
            .left(gpui::relative(1.0))
            .pl(px(CHEVRON_GAP))
            .flex()
            .items_center()
            .child(chevron)
            .into_any_element(),
    };
    let selector = id.clone();
    let label = match dir {
        Some(SortDir::Asc) => format!("{}, sorted ascending", column.heading),
        Some(SortDir::Desc) => format!("{}, sorted descending", column.heading),
        None => format!("Sort by {}", column.heading),
    };
    div()
        .id(id.clone())
        .debug_selector(move || selector.to_string())
        .group(group)
        .track_focus(&focus)
        .role(Role::Button)
        .aria_label(label)
        .relative()
        .flex()
        .flex_row()
        .flex_none()
        .min_w_0()
        .items_center()
        .gap(px(CHEVRON_GAP))
        .rounded(px(4.0))
        .cursor_pointer()
        .text_color(if dir.is_some() || focused { loud } else { theme.muted })
        .hover(move |s| s.text_color(loud))
        .child(div().truncate().child(column.heading))
        .child(chevron)
        .when(focused, |d| d.children(style::focus_bands(4.0, theme)))
        .on_click({
            let state = state.clone();
            move |_: &ClickEvent, _, cx| state.update(cx, |s, cx| s.cycle(key, cx))
        })
        .on_key_down({
            let state = state.clone();
            move |event: &KeyDownEvent, window, cx| state.update(cx, |s, cx| s.heading_key(key, event, window, cx))
        })
}

/// Row `row`'s key for its fill fade (and so its hover).
fn row_key(table: &str, row: &str) -> SharedString {
    SharedString::from(format!("{table}-row-{row}"))
}

/// One row: its cells, its actions, its fill.
fn render_row(
    layout: &Layout,
    state: &Entity<TableState>,
    row: Row,
    selected: bool,
    last: bool,
    drop_here: bool,
    window: &mut Window,
) -> AnyElement {
    let theme = &layout.theme;
    let key = row_key(&layout.id, &row.id);
    let hovered = is_hovered(&key);
    let menu_open = row.actions.iter().any(|a| a.open);
    let selected = selected && layout.focused;
    let reveal = hovered || selected || menu_open;
    let inner = CARD_RADIUS - 1.0;
    let corners = if last {
        Corners { top_left: px(0.0), top_right: px(0.0), bottom_left: px(inner), bottom_right: px(inner) }
    } else {
        Corners::all(px(0.0))
    };
    // The keyboard's row: a tint of `selection` (its full strength is a slab
    // in Dark) under the inset ring, quieter than a dialog's surface but
    // clearly past the hover's `toolbar`.
    let tint = theme.selection.opacity(SELECTED_TINT);
    let rest = if selected { tint } else { tint.opacity(0.0) };
    let hover = if selected { tint } else { theme.toolbar };
    let selector = key.clone();
    let name = row.name();
    let group = key.clone();
    let mut el = div()
        .id(key.clone())
        .debug_selector(move || selector.to_string())
        .group(group.clone())
        .flex()
        .flex_row()
        .flex_none()
        .items_center()
        .gap(px(COLUMN_GAP))
        .px(px(ROW_PAD_X))
        .role(Role::Row)
        .aria_label(SharedString::from(name.clone()))
        .aria_selected(selected);
    el = if layout.narrow {
        el.min_h(px(layout.row_h)).py(px(ROW_PAD_Y))
    } else {
        el.h(px(layout.row_h))
    };
    if row.opens {
        let state = state.clone();
        let id = row.id.clone();
        el = el.cursor_pointer().on_click(move |_: &ClickEvent, _, cx| {
            state.update(cx, |s, cx| {
                s.select(Some(id.clone()), cx);
                cx.emit(TableEvent::Open(id.clone()));
            })
        });
    }
    let mut el = fill_layer_corners(el, key.clone(), corners, [rest, hover, theme.background]);

    if layout.reorder {
        let drag = RowDrag { table: layout.id.clone(), id: row.id.clone(), name: name.clone().into() };
        let handle_id = SharedString::from(format!("{}-handle-{}", layout.id, row.id));
        let selector = handle_id.clone();
        el = el.child(
            div()
                .id(handle_id)
                .debug_selector(move || selector.to_string())
                .flex()
                .flex_none()
                .items_center()
                .w(px(HANDLE_W))
                .cursor_grab()
                .child(heroicon(icons::BARS_2).size(px(HANDLE_W)).text_color(theme.icon))
                .when(!hovered, |d| d.invisible())
                .on_drag(drag, |drag: &RowDrag, _, _, cx: &mut App| {
                    let name = drag.name.clone();
                    cx.new(|_| RowGhost(name))
                }),
        );
        let table = layout.id.clone();
        let onto = row.id.clone();
        let state = state.clone();
        el = el
            .on_drop(move |drag: &RowDrag, _, cx| {
                if drag.table == table && drag.id != onto {
                    let event = TableEvent::Reordered { dragged: drag.id.clone(), onto: onto.clone() };
                    state.update(cx, |_, cx| cx.emit(event));
                }
            })
            .child(drop_line(theme, &group, drop_here));
    }

    let mut cells: Vec<Option<Cell>> = row.cells.into_iter().map(Some).collect();
    for ((ix, column), width) in layout.shown.iter().zip(&layout.widths) {
        let cell = cells.get_mut(*ix).and_then(Option::take).unwrap_or(Cell::Empty);
        let content = if layout.narrow {
            // A control column's cell (a quiet Select, the keycaps) wraps
            // as itself, so it stays usable; every other cell as a line of
            // text.
            let lines: Vec<AnyElement> = layout
                .wrapped
                .iter()
                .filter_map(|(i, c)| {
                    let wrapped = cells.get_mut(*i)?;
                    match wrapped.take() {
                        Some(Cell::Element { element, .. }) if c.control => Some(wrapped_control(c, element, theme)),
                        // A blank cell needs no heading here.
                        Some(Cell::Text { text, .. }) if text.is_empty() => None,
                        other => {
                            *wrapped = other;
                            wrapped.as_ref().map(|cell| wrapped_line(c, cell, theme))
                        }
                    }
                })
                .collect();
            div()
                .flex()
                .flex_col()
                .min_w_0()
                .w_full()
                .child(render_cell(cell, *width, &layout.id, &row.id, column, theme, window))
                .children(lines)
                .into_any_element()
        } else {
            render_cell(cell, *width, &layout.id, &row.id, column, theme, window)
        };
        el = el.child(slot(*width, column).child(content));
    }
    if layout.actions {
        el = el.child(render_actions(layout, state, &row.id, row.actions, reveal, theme));
    }
    if selected {
        el = el.child(
            div()
                .absolute()
                .top(px(SELECTED_RING_INSET))
                .left(px(SELECTED_RING_INSET))
                .right(px(SELECTED_RING_INSET))
                .bottom(px(SELECTED_RING_INSET))
                .rounded(px(CARD_RADIUS - SELECTED_RING_INSET))
                .border_1()
                .border_color(theme.focus_ring),
        );
    }
    el.into_any_element()
}

/// The 2px `accent` line along a drop target's top edge: shown while a row
/// drag is over the row (or `preview`).
fn drop_line(theme: &Theme, group: &SharedString, preview: bool) -> Div {
    let line = div().absolute().top_0().left_0().right_0().h(px(DROP_LINE)).bg(theme.accent);
    if preview {
        line
    } else {
        line.invisible().group_drag_over::<RowDrag>(group.clone(), |s| s.visible())
    }
}

/// A wrapped column's line under the name: "Runner: Claude Code".
fn wrapped_line(column: &Column, cell: &Cell, theme: &Theme) -> AnyElement {
    let text = cell.summary();
    let line = if column.heading.is_empty() { text } else { format!("{}: {text}", column.heading) };
    div()
        .type_style(Type::Small)
        .text_color(theme.muted)
        .truncate()
        .child(line)
        .into_any_element()
}

/// A wrapped control column's cell (`Cell::Element`): its heading, as a
/// wrapped line's, then the control itself rather than its text, so a quiet
/// Select or a keycap still takes a click under the name.
fn wrapped_control(column: &Column, element: AnyElement, theme: &Theme) -> AnyElement {
    div()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(WRAPPED_CONTROL_GAP))
        .mt(px(WRAPPED_CONTROL_GAP / 2.0))
        .min_w_0()
        .when(!column.heading.is_empty(), |d| {
            d.child(
                div()
                    .flex_none()
                    .type_style(Type::Small)
                    .text_color(theme.muted)
                    .child(format!("{}:", column.heading)),
            )
        })
        .child(div().flex().flex_row().min_w_0().child(element))
        .into_any_element()
}

/// The row's actions: shown with the hover fade while the row is hovered or
/// selected (or its menu open), right-aligned in the 64 column.
fn render_actions(
    layout: &Layout,
    state: &Entity<TableState>,
    row: &SharedString,
    actions: Vec<RowAction>,
    reveal: bool,
    theme: &Theme,
) -> AnyElement {
    let buttons = actions.into_iter().map(|action| {
        let id = format!("{}-{}-{}", layout.id, action.id, row);
        let state = state.clone();
        let row = row.clone();
        let which = action.id;
        let button = style::icon_button(id, action.icon, IconButtonSize::Small, action.open, theme)
            .role(Role::Button)
            .aria_label(action.label.clone())
            .when_some(action.anchor.as_ref(), |d, anchor| d.child(style::anchor_probe(anchor)));
        match action.disabled {
            Some(why) => button
                .opacity(super::DISABLED_OPACITY)
                .cursor_default()
                .tooltip(style::tooltip(why))
                .on_click(|_: &ClickEvent, _, cx| cx.stop_propagation()),
            None => button.tooltip(style::tooltip(action.tooltip.clone())).on_click(move |_: &ClickEvent, _, cx| {
                cx.stop_propagation();
                let event = TableEvent::Action { row: row.clone(), action: which };
                state.update(cx, |_, cx| cx.emit(event));
            }),
        }
    });
    let key = SharedString::from(format!("{}-actions-{}", layout.id, row));
    let selector = key.clone();
    div()
        .debug_selector(move || selector.to_string())
        .relative()
        .flex()
        .flex_row()
        .flex_none()
        .items_center()
        .justify_end()
        .gap(px(ACTION_GAP))
        .w(px(ACTIONS_W))
        .children(buttons)
        // Whether the actions are shown, to a test (they fade, so they're
        // drawn either way).
        .when(reveal, |d| {
            let selector = format!("{}-actions-shown-{}", layout.id, row);
            d.child(div().absolute().size_0().debug_selector(move || selector))
        })
        .with_spring(
            key,
            SpringAnimation::new(FADE_SPRING).to(if reveal { 1.0 } else { 0.0 }).with_epsilon(0.01),
            |d, v: f32| d.opacity(v.clamp(0.0, 1.0)),
        )
        .into_any_element()
}

/// `text` shaped in `ty` (the UI face, or `family`), for fitting a cell.
/// Measured as one line (`model::one_line`), as a cell draws it: gpui's
/// line shaper panics on a newline, so nothing reaches it with one.
pub(crate) fn text_width(text: &str, ty: Type, family: &'static str, window: &Window) -> f32 {
    let text = model::one_line(text);
    let font = Font {
        family: family.into(),
        features: FontFeatures::default(),
        fallbacks: None,
        weight: ty.weight(),
        style: FontStyle::Normal,
    };
    let run = gpui::TextRun {
        len: text.len(),
        font,
        color: Hsla::default(),
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    let line = window.text_system().shape_line(SharedString::from(text.to_string()), px(ty.size()), &[run], None);
    f32::from(line.width)
}

/// `text` in `ty`, cut at the end to the column, its whole text as a tooltip
/// when it doesn't fit.
fn fitted_line(id: String, text: SharedString, ty: Type, color: Hsla, width: f32, window: &Window) -> AnyElement {
    let cut = text_width(&text, ty, UI_FAMILY, window) > width + 0.5;
    let selector = id.clone();
    let line = div()
        .id(SharedString::from(id))
        .debug_selector(move || selector)
        .min_w_0()
        .truncate()
        .type_style(ty)
        .text_color(color)
        .child(text.clone());
    if cut {
        line.tooltip(style::tooltip(text)).into_any_element()
    } else {
        line.into_any_element()
    }
}

/// A pill: 20 tall, 6 across, 6 corners, `XSmallMedium` in its tone.
pub fn pill(pill: &Pill, theme: &Theme) -> Div {
    let (text, fill) = pill.tone.colors(theme);
    div()
        .flex()
        .flex_none()
        .items_center()
        .h(px(PILL_H))
        .px(px(PILL_PAD_X))
        .rounded(px(PILL_RADIUS))
        .bg(fill)
        .type_style(Type::XSmallMedium)
        .text_color(text)
        .whitespace_nowrap()
        .child(pill.label.clone())
}

/// The `+N` pill after the pills that fit: neutral, its tooltip listing the
/// rest.
fn overflow_pill(id: String, rest: Vec<String>, theme: &Theme) -> AnyElement {
    let label = format!("+{}", rest.len());
    let tip = rest.join(", ");
    let selector = id.clone();
    div()
        .id(SharedString::from(id))
        .debug_selector(move || selector)
        .child(pill(&Pill::neutral(label), theme))
        .tooltip(style::tooltip(tip))
        .into_any_element()
}

/// A pill's width, for fitting.
fn pill_width(label: &str, window: &Window) -> f32 {
    text_width(label, Type::XSmallMedium, UI_FAMILY, window) + 2.0 * PILL_PAD_X
}

/// A keycap: 24 tall, at least 32 wide, the chord in `XSmallMedium`.
pub fn keycap(chord: impl Into<SharedString>, theme: &Theme) -> Div {
    div()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .h(px(KEYCAP_H))
        .min_w(px(KEYCAP_MIN_W))
        .px(px(PILL_PAD_X))
        .rounded(px(4.0))
        .bg(theme.keycap)
        .shadow(vec![gpui::BoxShadow {
            color: theme.button_keycap_edge,
            offset: gpui::point(px(0.0), px(1.0)),
            blur_radius: px(0.0),
            spread_radius: px(0.0),
            inset: false,
        }])
        .type_style(Type::XSmallMedium)
        .text_color(theme.muted)
        .child(chord.into())
}

/// One cell, `width` wide.
fn render_cell(
    cell: Cell,
    width: f32,
    table: &str,
    row: &str,
    column: &Column,
    theme: &Theme,
    window: &Window,
) -> AnyElement {
    let cell_id = |part: &str| format!("{table}-cell-{row}-{}{part}", column.key.0);
    match cell {
        Cell::Name(name) => {
            let badge = name.badge.as_ref().map(|b| pill(&Pill::neutral(b.clone()), theme));
            let badge_w = name.badge.as_ref().map_or(0.0, |b| pill_width(b, window) + BADGE_GAP);
            let dot_w = if name.dot { STATUS_DOT + DOT_GAP } else { 0.0 };
            let name_room = (width - badge_w - dot_w).max(0.0);
            let top = div()
                .flex()
                .flex_row()
                .items_center()
                .min_w_0()
                .when(name.dot, |d| {
                    d.child(
                        div()
                            .flex_none()
                            .mr(px(DOT_GAP))
                            .size(px(STATUS_DOT))
                            .rounded_full()
                            .bg(theme.accent),
                    )
                })
                .child(fitted_line(cell_id("-name"), name.name.clone(), Type::BaseMedium, theme.text_loud, name_room, window))
                .children(badge.map(|b| b.ml(px(BADGE_GAP))));
            let color = if name.error { theme.error } else { theme.muted };
            div()
                .flex()
                .flex_col()
                .min_w_0()
                .child(top)
                .children(name.secondary.map(|s| fitted_line(cell_id("-secondary"), s, Type::Small, color, width, window)))
                .into_any_element()
        }
        Cell::Text { text, secondary } => div()
            .flex()
            .flex_col()
            .min_w_0()
            .child(fitted_line(cell_id(""), text, Type::Base, theme.foreground, width, window))
            .children(secondary.map(|s| fitted_line(cell_id("-secondary"), s, Type::Small, theme.muted, width, window)))
            .into_any_element(),
        Cell::Mono(text) => div()
            .min_w_0()
            .truncate()
            .font_family(PRIMARY_FAMILY)
            .text_size(px(13.0))
            .line_height(px(18.0))
            .text_color(theme.form_text)
            .child(text)
            .into_any_element(),
        Cell::Path(path) => {
            let shortenings = model::path_shortenings(&path);
            let fits = shortenings
                .iter()
                .find(|s| text_width(s, Type::Small, UI_FAMILY, window) <= width + 0.5)
                .or(shortenings.last())
                .cloned()
                .unwrap_or_else(|| path.to_string());
            div()
                .id(SharedString::from(cell_id("")))
                .debug_selector({
                    let id = cell_id("");
                    move || id
                })
                .min_w_0()
                .truncate()
                .type_style(Type::Small)
                .text_color(theme.foreground)
                .child(fits)
                .tooltip(style::tooltip(path))
                .into_any_element()
        }
        Cell::Number(n) => div()
            .type_style(Type::Base)
            .font_features(FontFeatures(Arc::new(vec![("tnum".into(), 1)])))
            .text_color(theme.foreground)
            .child(n.to_string())
            .into_any_element(),
        Cell::Status { tone, label } => div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.0))
            .min_w_0()
            .child(div().flex_none().size(px(STATUS_DOT)).rounded_full().bg(tone.color(theme)))
            .child(div().min_w_0().truncate().type_style(Type::Small).text_color(theme.foreground).child(label))
            .into_any_element(),
        Cell::Pill(p) => pill(&p, theme).into_any_element(),
        Cell::Pills(pills) if pills.is_empty() => none(theme),
        Cell::Pills(pills) => {
            let widths: Vec<f32> = pills.iter().map(|p| pill_width(&p.label, window)).collect();
            let fit = model::fit_count(&widths, PILLS_GAP, width, |n| pill_width(&format!("+{n}"), window));
            let rest: Vec<String> = pills[fit..].iter().map(|p| p.label.to_string()).collect();
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(PILLS_GAP))
                .min_w_0()
                .overflow_hidden()
                .children(pills[..fit].iter().map(|p| pill(p, theme)))
                .when(!rest.is_empty(), |d| d.child(overflow_pill(cell_id("-more"), rest, theme)))
                .into_any_element()
        }
        Cell::StatusGlyphs(glyphs) if glyphs.is_empty() => none(theme),
        Cell::StatusGlyphs(glyphs) => {
            let item_w = |name: &str| 16.0 + GLYPH_LABEL_GAP + text_width(name, Type::Small, UI_FAMILY, window);
            let widths: Vec<f32> = glyphs.iter().map(|(_, n)| item_w(n)).collect();
            let fit = model::fit_count(&widths, GLYPHS_GAP, width, |n| pill_width(&format!("+{n}"), window));
            let rest: Vec<String> = glyphs[fit..].iter().map(|(_, n)| n.to_string()).collect();
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(GLYPHS_GAP))
                .min_w_0()
                .overflow_hidden()
                .children(glyphs[..fit].iter().map(|(category, name)| {
                    div()
                        .flex()
                        .flex_row()
                        .flex_none()
                        .items_center()
                        .gap(px(GLYPH_LABEL_GAP))
                        .child(style::status_icon(*category, theme))
                        .child(
                            div()
                                .type_style(Type::Small)
                                .text_color(theme.foreground)
                                .whitespace_nowrap()
                                .child(name.clone()),
                        )
                }))
                .when(!rest.is_empty(), |d| d.child(overflow_pill(cell_id("-more"), rest, theme)))
                .into_any_element()
        }
        Cell::Keys(keys) if keys.is_empty() => none(theme),
        Cell::Keys(keys) => div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(KEYCAP_GAP))
            .children(keys.into_iter().map(|k| keycap(k, theme)))
            .into_any_element(),
        Cell::Empty => none(theme),
        Cell::Element { element, .. } => element,
    }
}

/// An empty cell: "None" in `muted`.
fn none(theme: &Theme) -> AnyElement {
    div().type_style(Type::Base).text_color(theme.muted).child(NONE).into_any_element()
}

/// Three skeleton rows (bars at 40%, 25% and 15% of the row), once
/// [`SKELETON_DELAY`] has passed; until then the rows' room, empty.
fn render_skeletons(layout: &Layout, due: bool) -> AnyElement {
    let theme = &layout.theme;
    let selector = format!("{}-skeleton", layout.id);
    let mut list = div().debug_selector(move || selector).flex().flex_col();
    for i in 0..3 {
        if i > 0 {
            list = list.child(rule(theme));
        }
        let row = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(COLUMN_GAP))
            .h(px(layout.row_h))
            .px(px(ROW_PAD_X))
            .when(due, |d| {
                d.children(SKELETON_BARS.iter().enumerate().map(|(b, share)| {
                    let selector = format!("{}-skeleton-bar-{i}-{b}", layout.id);
                    div()
                        .debug_selector(move || selector)
                        .flex_none()
                        .h(px(SKELETON_BAR_H))
                        .w(gpui::relative(*share))
                        .rounded(px(SKELETON_BAR_RADIUS))
                        .bg(theme.toolbar)
                }))
            });
        list = list.child(row);
    }
    list.into_any_element()
}

/// The empty state (the scaffold's), centered in the frame.
fn render_empty(id: &SharedString, empty: Empty, state: &Entity<TableState>, theme: &Theme) -> AnyElement {
    let action = empty.action.map(|(icon, label)| {
        let state = state.clone();
        style::small_icon_button(format!("{id}-empty-action"), icon, label, ButtonKind::Secondary, false, theme)
            .on_click(move |_: &ClickEvent, _, cx| state.update(cx, |_, cx| cx.emit(TableEvent::EmptyAction)))
            .into_any_element()
    });
    empty_state(format!("{id}-empty"), empty.icon, empty.title, empty.hint, action, theme).into_any_element()
}

/// The failure: the scaffold's error callout inside the frame, Retry on its
/// right.
fn render_failed(id: &SharedString, failure: Failure, state: &Entity<TableState>, theme: &Theme) -> AnyElement {
    let retry = {
        let state = state.clone();
        style::button(format!("{id}-retry"), "Retry", ButtonKind::Secondary, style::ButtonSize::Small, false, theme)
            .flex_none()
            .on_click(move |_: &ClickEvent, _, cx| state.update(cx, |_, cx| cx.emit(TableEvent::Retry)))
    };
    div()
        .p(px(ROW_PAD_X))
        .child(
            callout(format!("{id}-failed"), CalloutTone::Error, failure.message, theme)
                .detail(failure.detail)
                .action(retry),
        )
        .into_any_element()
}

/// The draft row at the top: the 280 field (the field treatment: `toolbar`
/// fill, a 1px `input_border` edge, 6 corners, the focus ring), ↵ and esc
/// keycaps at its trailing edge, its error under it.
fn render_draft(layout: &Layout, draft: Draft, window: &mut Window, cx: &mut App) -> AnyElement {
    let theme = &layout.theme;
    let focused = draft.input.read(cx).focus_handle(cx).is_focused(window);
    let empty = draft.input.read(cx).value().is_empty();
    let hint = |key: &'static str| {
        div()
            .flex()
            .flex_none()
            .items_center()
            .h(px(16.0))
            .px(px(4.0))
            .rounded(px(4.0))
            .bg(theme.keycap)
            .type_style(Type::XSmall)
            .text_color(theme.muted)
            .child(key)
    };
    let field = div()
        .relative()
        .flex()
        .flex_row()
        .flex_none()
        .items_center()
        .gap(px(8.0))
        .w(px(DRAFT_FIELD_W))
        .h(px(32.0))
        .px(px(8.0))
        .rounded(px(6.0))
        .border_1()
        .border_color(if focused { theme.focus_ring } else { theme.input_border })
        .bg(theme.toolbar)
        .child(
            div()
                .relative()
                .flex()
                .flex_1()
                .min_w_0()
                .h_full()
                .items_center()
                .child(
                    Input::new(&draft.input)
                        .appearance(false)
                        .h_full()
                        .px_0()
                        .type_style(Type::Base)
                        .text_color(theme.form_text),
                )
                .when(empty, |d| {
                    d.child(
                        div()
                            .absolute()
                            .left_0()
                            .top_0()
                            .h_full()
                            .flex()
                            .items_center()
                            .type_style(Type::Base)
                            .text_color(theme.form_hint)
                            .child(draft.placeholder.clone()),
                    )
                }),
        )
        .child(div().flex().flex_row().flex_none().gap(px(4.0)).child(hint("↵")).child(hint("esc")))
        .when(focused, |d| d.children(style::focus_bands_past(6.0, 1.0, theme)));
    let selector = format!("{}-draft", layout.id);
    div()
        .debug_selector(move || selector)
        .flex()
        .flex_col()
        .justify_center()
        .gap(px(2.0))
        .min_h(px(layout.row_h))
        .py(px(ROW_PAD_Y))
        .px(px(ROW_PAD_X))
        .child(field)
        .children(draft.error.map(|e| {
            let selector = format!("{}-draft-error", layout.id);
            div()
                .debug_selector(move || selector)
                .type_style(Type::Small)
                .text_color(theme.error)
                .child(e)
        }))
        .into_any_element()
}

/// The visual frames' sheets (`state-settings-table`,
/// `state-settings-table-variants`): every cell type, a sorted column, a
/// hovered and a selected row, and every state; then the narrow wrap, the
/// drag reorder variant and the draft row. Built over the real component
/// with made-up rows.
#[cfg(any(test, feature = "visual-check"))]
pub mod gallery {
    // The tests borrow only the agent and shortcut rows.
    #![cfg_attr(not(feature = "visual-check"), allow(dead_code))]
    use super::*;
    use gpui::{AppContext, Subscription};

    /// Which sheet.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum Sheet {
        /// Every cell type, sorting, hover, selection; empty, loading,
        /// failed.
        Cells,
        /// The narrow wrap, the reorder variant, the draft row.
        Variants,
    }

    pub const SHEET_W: f32 = 1440.0;
    pub const SHEET_H: f32 = 1024.0;
    const WIDE_W: f32 = 800.0;
    const SIDE_W: f32 = 520.0;

    pub const AGENTS: &str = "settings-table-agents";
    pub const MACHINES: &str = "settings-table-machines";
    pub const SHORTCUTS: &str = "settings-table-shortcuts";
    pub const EMPTY: &str = "settings-table-empty";
    pub const LOADING: &str = "settings-table-loading";
    pub const FAILED: &str = "settings-table-failed";
    pub const STATUSES: &str = "settings-table-statuses";
    pub const DRAFT: &str = "settings-table-draft";
    pub const NARROW: &str = "settings-table-narrow";

    pub fn agent_columns() -> Vec<Column> {
        vec![
            Column::name("agent", "Agent").sortable(),
            Column::fixed("runner", "Runner", 132.0).sortable(),
            Column::fixed("statuses", "Statuses", 228.0),
            Column::fixed("skills", "Skills", 48.0).right().sortable(),
        ]
    }

    /// Four agents, in the shipped order.
    pub fn agent_rows(open_menu: Option<&str>) -> Vec<Row> {
        let row = |id: &str, name: Name, runner: Cell, statuses: Vec<(StatusCategory, &str)>, skills: i64| {
            let display = name.name.to_string().to_lowercase();
            let more = RowAction::new("more", icons::ELLIPSIS_VERTICAL_BUTTON, "More", action_label("More for", &display))
                .open(open_menu == Some(id));
            let statuses = if statuses.is_empty() {
                Cell::Empty
            } else {
                Cell::StatusGlyphs(statuses.into_iter().map(|(c, n)| (c, SharedString::from(n.to_string()))).collect())
            };
            Row::new(id.to_string(), vec![Cell::Name(name), runner, statuses, Cell::Number(skills)])
                .actions(vec![
                    RowAction::new("edit", icons::PENCIL_BUTTON, "Edit agent", action_label("Edit", &display)),
                    more,
                ])
                .deletes(id != "orchestrator")
                .menu(true)
        };
        vec![
            row(
                "orchestrator",
                Name::new("Orchestrator").badge("Customized").secondary("Coordinates the board and dispatches work."),
                Cell::text_over("Claude Code", "Recommended"),
                vec![(StatusCategory::Backlog, "Backlog"), (StatusCategory::Ready, "To do"), (StatusCategory::Done, "Done")],
                0,
            ),
            row(
                "developer",
                Name::new("Developer").secondary("Implements tasks on an isolated branch and opens the pull request."),
                Cell::text_over("Claude Code", "Recommended"),
                vec![(StatusCategory::Active, "In progress")],
                3,
            ),
            row(
                "reviewer",
                Name::new("Reviewer").secondary("Reads the diff and leaves review comments."),
                Cell::text_over("Codex", "Your choice"),
                vec![(StatusCategory::Handoff, "Review")],
                1,
            ),
            row(
                "writer",
                Name::new("writer").error("Can't be read: agent.yaml: expected a map at line 3."),
                Cell::Empty,
                vec![],
                0,
            ),
        ]
    }

    fn machine_rows() -> Vec<Row> {
        let row = |id: &str, host: &str, dir: &str, tone: StatusTone, status: &str| {
            Row::new(
                id.to_string(),
                vec![
                    Cell::Name(Name::new(id.to_string())),
                    Cell::Mono(host.to_string().into()),
                    Cell::Path(dir.to_string().into()),
                    Cell::Status { tone, label: status.to_string().into() },
                ],
            )
            .actions(vec![RowAction::new(
                "configure",
                icons::PENCIL_BUTTON,
                "Configure machine",
                action_label("Configure", id),
            )])
        };
        vec![
            row("hub", "localhost", "/Users/jlong/Workspaces/shelbi", StatusTone::Ok, "Local"),
            row("gpu-box", "gpu-box.tail2c4.ts.net", "/home/jlong/src/github.com/32pixels/shelbi", StatusTone::Ok, "Reachable"),
            row("build-01", "10.0.4.21", "/srv/build/shelbi", StatusTone::Checking, "Checking"),
            row("old-mac", "old-mac.local", "/Users/jlong/Workspaces/archive/clients/shelbi", StatusTone::Failed, "Unreachable"),
        ]
    }

    pub fn shortcut_rows() -> Vec<Row> {
        let tags = |t: &[&str]| -> Cell {
            if t.is_empty() {
                Cell::Empty
            } else {
                Cell::Pills(t.iter().map(|t| Pill::neutral(t.to_string())).collect())
            }
        };
        let keys = |k: &[&str]| -> Cell {
            if k.is_empty() {
                Cell::Empty
            } else {
                Cell::Keys(k.iter().map(|k| SharedString::from(k.to_string())).collect())
            }
        };
        let row = |id: &str, name: Name, kind: Pill, t: &[&str], k: &[&str]| {
            Row::new(id.to_string(), vec![Cell::Name(name), Cell::Pill(kind), tags(t), keys(k)]).inert()
        };
        vec![
            row("open-settings", Name::new("Open settings").dot(true), Pill::new("Custom", Tone::Accent), &["window"], &["⌘,"]),
            row(
                "toggle-sidebar",
                Name::new("Toggle sidebar"),
                Pill::new("Default", Tone::Neutral),
                &["window", "sidebar", "layout", "navigation"],
                &["⌘B", "⌃⌘S"],
            ),
            row("approve", Name::new("Approve review"), Pill::new("Saved", Tone::Success), &["review"], &["⌘↵"]),
            row("reject", Name::new("Reject review"), Pill::new("Conflict", Tone::Warning), &["review", "panel"], &["⌘⌫"]),
            row("quit", Name::new("Quit Shelbi").secondary("Reserved by macOS."), Pill::new("Blocked", Tone::Error), &[], &[]),
        ]
    }

    fn status_rows() -> Vec<Row> {
        let row = |id: &str, name: &str, category: &str, used: &[&str]| {
            Row::new(
                id.to_string(),
                vec![
                    Cell::text(name.to_string()),
                    Cell::Mono(id.to_string().into()),
                    Cell::text(category.to_string()),
                    if used.is_empty() {
                        Cell::Empty
                    } else {
                        Cell::Pills(used.iter().map(|u| Pill::neutral(u.to_string())).collect())
                    },
                ],
            )
            .inert()
            .actions(vec![RowAction::new("delete", icons::TRASH_BUTTON, "Delete status", action_label("Delete", name))])
        };
        vec![
            row("backlog", "Backlog", "Backlog", &["default", "subtask"]),
            row("todo", "To do", "Ready", &["default"]),
            row("in-progress", "In progress", "Active", &["default", "subtask", "release"]),
            row("review", "Review", "Handoff", &[]),
        ]
    }

    fn workflow_rows() -> Vec<Row> {
        let row = |id: &str, name: Name, statuses: i64, transitions: i64| {
            Row::new(id.to_string(), vec![Cell::Name(name), Cell::Number(statuses), Cell::Number(transitions)])
        };
        vec![
            row("default", Name::new("default").badge("Default").secondary("The board's own workflow."), 6, 9),
            row("subtask", Name::new("subtask").secondary("Child tasks that merge into their parent."), 4, 5),
        ]
    }

    /// The sheet: its tables' states, and the draft row's field.
    pub struct TableGallery {
        sheet: Sheet,
        tables: Vec<(&'static str, Entity<TableState>)>,
        draft: Entity<InputState>,
        _observing: Vec<Subscription>,
    }

    impl TableGallery {
        /// The sheet, its rows hovered, selected and sorted as the frame
        /// shows them. Call [`hold_hover`] first so the hovered row mounts
        /// at its hover fill.
        pub fn new(sheet: Sheet, window: &mut Window, cx: &mut Context<Self>) -> Self {
            let names = [AGENTS, MACHINES, SHORTCUTS, EMPTY, LOADING, FAILED, STATUSES, DRAFT, NARROW];
            let tables: Vec<(&'static str, Entity<TableState>)> =
                names.into_iter().map(|n| (n, cx.new(|cx| TableState::new(n, cx)))).collect();
            let _observing = tables.iter().map(|(_, t)| cx.observe(t, |_, _, cx| cx.notify())).collect();
            let draft = cx.new(|cx| InputState::new(window, cx).placeholder(""));
            let gallery = TableGallery { sheet, tables, draft, _observing };
            gallery.table(AGENTS).update(cx, |s, cx| s.set_sort(Sort::By { key: SortKey("agent"), dir: SortDir::Asc }, cx));
            gallery.table(LOADING).update(cx, |s, _| s.skip_skeleton_delay());
            gallery.table(STATUSES).update(cx, |s, _| s.preview_drop(Some("review".into())));
            match sheet {
                Sheet::Cells => gallery.table(AGENTS).update(cx, |s, cx| {
                    window.focus(&s.body, cx);
                    s.select(Some("reviewer".into()), cx);
                }),
                Sheet::Variants => {
                    let focus = gallery.draft.read(cx).focus_handle(cx);
                    window.focus(&focus, cx);
                }
            }
            gallery
        }

        pub fn table(&self, name: &str) -> &Entity<TableState> {
            &self.tables.iter().find(|(n, _)| *n == name).expect("a gallery table").1
        }
    }

    /// Hold the rows the frames show hovered under the pointer.
    pub fn hold_hover(sheet: Sheet) {
        use crate::theme::motion::hold_pointer;
        match sheet {
            Sheet::Cells => hold_pointer(row_key(AGENTS, "developer"), false),
            Sheet::Variants => {
                hold_pointer(row_key(STATUSES, "todo"), false);
                hold_pointer(row_key(NARROW, "developer"), false);
            }
        }
    }

    fn caption(text: &'static str, theme: &Theme) -> Div {
        div().mb(px(8.0)).type_style(Type::Small).text_color(theme.muted).child(text)
    }

    impl Render for TableGallery {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let theme = *cx.global::<Theme>();
            let block = |text: &'static str, table: Table, w: f32| {
                div().flex().flex_col().w(px(w)).child(caption(text, &theme)).child(table)
            };
            let column = || div().flex().flex_col().flex_none().gap(px(32.0));
            let page = div()
                .size_full()
                .flex()
                .flex_row()
                .gap(px(40.0))
                .p(px(40.0))
                .bg(theme.canvas)
                .font_family(UI_FAMILY)
                .text_color(theme.foreground);
            match self.sheet {
                Sheet::Cells => {
                    let agents = Table::new(self.table(AGENTS), agent_columns()).rows(agent_rows(None));
                    let machines = Table::new(
                        self.table(MACHINES),
                        vec![
                            Column::name("machine", "Machine").sortable(),
                            Column::fixed("host", "Host", 120.0),
                            Column::fixed("directory", "Directory", 200.0),
                            Column::fixed("status", "Status", 112.0).sortable(),
                        ],
                    )
                    .rows(machine_rows());
                    let shortcuts = Table::new(
                        self.table(SHORTCUTS),
                        vec![
                            Column::name("action", "Action").sortable(),
                            Column::fixed("kind", "Kind", 96.0),
                            Column::fixed("tags", "Tags", 180.0),
                            Column::fixed("shortcuts", "Shortcuts", 160.0).right(),
                        ],
                    )
                    .rows(shortcut_rows());
                    let ws_columns = || {
                        vec![
                            Column::name("workspace", "Workspace"),
                            Column::fixed("machine", "Machine", 120.0),
                            Column::fixed("slot", "Slot", 48.0).right(),
                        ]
                    };
                    let empty = Table::new(self.table(EMPTY), ws_columns()).body(Body::Empty(Empty {
                        icon: icons::FOLDER,
                        title: "No workspaces yet".into(),
                        hint: "Workspaces give each agent its own worktree.".into(),
                        action: Some((icons::PLUS, "New workspace".into())),
                    }));
                    let loading = Table::new(self.table(LOADING), ws_columns()).body(Body::Loading);
                    let failed = Table::new(self.table(FAILED), ws_columns()).body(Body::Failed(Failure {
                        message: "Couldn't read the workspace pool.".into(),
                        detail: "shelbi.yaml: workspaces: expected a list at line 14.".into(),
                    }));
                    page.child(
                        column()
                            .child(block("Name, Text, Status glyphs, Number. Sorted by Agent; Developer hovered, Reviewer selected.", agents, WIDE_W))
                            .child(block("Mono, Path (middle-truncated), Status.", machines, WIDE_W))
                            .child(block("Pill tones, Pills with +N, Keys, None. A customized dot.", shortcuts, WIDE_W)),
                    )
                    .child(
                        column()
                            .child(block("Empty", empty, SIDE_W))
                            .child(block("Loading", loading, SIDE_W))
                            .child(block("Failed", failed, SIDE_W)),
                    )
                }
                Sheet::Variants => {
                    let statuses = Table::new(
                        self.table(STATUSES),
                        vec![
                            Column::name("name", "Name"),
                            Column::fixed("id", "ID", 140.0),
                            Column::fixed("category", "Category", 120.0),
                            Column::fixed("used", "Used in", 160.0),
                        ],
                    )
                    .rows(status_rows())
                    .reorder(true);
                    let draft = Table::new(
                        self.table(DRAFT),
                        vec![
                            Column::name("workflow", "Workflow").sortable(),
                            Column::fixed("statuses", "Statuses", 80.0).right().sortable(),
                            Column::fixed("transitions", "Transitions", 80.0).right().sortable(),
                        ],
                    )
                    .rows(workflow_rows())
                    .draft(Some(Draft {
                        input: self.draft.clone(),
                        placeholder: "Workflow name".into(),
                        error: Some("A workflow named default already exists.".into()),
                    }));
                    let narrow = Table::new(self.table(NARROW), agent_columns()).rows(agent_rows(Some("developer")));
                    page.child(
                        column()
                            .child(block("Reorder: To do hovered (its handle), the drop line over Review.", statuses, WIDE_W))
                            .child(block("Draft row: the field, its keycaps and its error.", draft, WIDE_W)),
                    )
                    .child(column().child(block(
                        "Narrow (under 640): the columns wrap under the name. Developer hovered, its ⋮ held as while its menu is open.",
                        narrow,
                        SIDE_W,
                    )))
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::gallery::{agent_columns, agent_rows, shortcut_rows, AGENTS};
    use super::*;
    use gpui::{point, Modifiers, Point, Pixels, Subscription, TestAppContext, VisualTestContext, WindowAppearance};
    use shelbi_state::ThemePreference;
    use std::cell::RefCell;

    /// A page drawing one table `width` wide.
    struct Host {
        state: Entity<TableState>,
        width: f32,
        body: Body,
        shortcuts: bool,
        _observe: Subscription,
    }

    impl Render for Host {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let table = if self.shortcuts {
                Table::new(
                    &self.state,
                    vec![
                        Column::name("action", "Action"),
                        Column::fixed("kind", "Kind", 96.0),
                        Column::fixed("tags", "Tags", 180.0),
                        Column::fixed("shortcuts", "Shortcuts", 160.0).right(),
                    ],
                )
                .rows(shortcut_rows())
            } else {
                Table::new(&self.state, agent_columns()).rows(agent_rows(None))
            };
            div().size_full().p(px(20.0)).child(div().w(px(self.width)).child(table.body(self.body.clone())))
        }
    }

    type Events = Rc<RefCell<Vec<TableEvent>>>;

    fn host_with(cx: &mut TestAppContext, width: f32, body: Body, shortcuts: bool) -> (Entity<TableState>, Entity<Host>, VisualTestContext, Events) {
        cx.update(|cx| {
            cx.set_global(Theme::resolve(ThemePreference::Dark, WindowAppearance::Dark));
            gpui_kit::init(cx);
        });
        let window = cx.add_window(|_, cx| {
            let state = cx.new(|cx| TableState::new(AGENTS, cx));
            let _observe = cx.observe(&state, |_, _, cx| cx.notify());
            Host { state, width, body, shortcuts, _observe }
        });
        let host = window.root(cx).unwrap();
        let state = host.read_with(cx, |h, _| h.state.clone());
        let events: Events = Rc::new(RefCell::new(Vec::new()));
        let sink = events.clone();
        cx.update(|cx| cx.subscribe(&state, move |_, e: &TableEvent, _| sink.borrow_mut().push(e.clone())).detach());
        let vcx = VisualTestContext::from_window(window.into(), cx);
        vcx.simulate_resize(gpui::size(px(1200.0), px(900.0)));
        vcx.run_until_parked();
        (state, host, vcx, events)
    }

    fn host(cx: &mut TestAppContext, width: f32) -> (Entity<TableState>, Entity<Host>, VisualTestContext, Events) {
        host_with(cx, width, Body::Rows, false)
    }

    fn sel(name: &str) -> &'static str {
        Box::leak(format!("{AGENTS}-{name}").into_boxed_str())
    }

    fn center(cx: &mut VisualTestContext, name: &str) -> Point<Pixels> {
        cx.debug_bounds(sel(name)).unwrap_or_else(|| panic!("{name} draws")).center()
    }

    /// The rows top to bottom.
    fn shown(cx: &mut VisualTestContext) -> Vec<&'static str> {
        let mut rows: Vec<(Pixels, &'static str)> = ["orchestrator", "developer", "reviewer", "writer"]
            .into_iter()
            .map(|r| (cx.debug_bounds(sel(&format!("row-{r}"))).expect("the row draws").top(), r))
            .collect();
        rows.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap());
        rows.into_iter().map(|(_, r)| r).collect()
    }

    fn click(cx: &mut VisualTestContext, name: &str) {
        let at = center(cx, name);
        cx.simulate_click(at, Modifiers::none());
        cx.run_until_parked();
    }

    #[gpui::test]
    fn a_heading_sorts_ascending_then_descending_then_back(cx: &mut TestAppContext) {
        let (state, _, mut cx, events) = host(cx, 800.0);
        assert_eq!(shown(&mut cx), ["orchestrator", "developer", "reviewer", "writer"]);
        click(&mut cx, "heading-agent");
        assert_eq!(shown(&mut cx), ["developer", "orchestrator", "reviewer", "writer"]);
        click(&mut cx, "heading-agent");
        assert_eq!(shown(&mut cx), ["writer", "reviewer", "orchestrator", "developer"]);
        click(&mut cx, "heading-agent");
        assert_eq!(shown(&mut cx), ["orchestrator", "developer", "reviewer", "writer"], "a third click clears it");
        assert_eq!(state.read_with(&cx, |s, _| s.sort()), Sort::Default);
        let agent = SortKey("agent");
        assert_eq!(
            *events.borrow(),
            [
                TableEvent::Sorted(Sort::By { key: agent, dir: SortDir::Asc }),
                TableEvent::Sorted(Sort::By { key: agent, dir: SortDir::Desc }),
                TableEvent::Sorted(Sort::Default),
            ]
        );
    }

    #[gpui::test]
    fn a_number_column_sorts_stably(cx: &mut TestAppContext) {
        let (_, _, mut cx, _) = host(cx, 800.0);
        // Skills: orchestrator 0, developer 3, reviewer 1, writer 0.
        click(&mut cx, "heading-skills");
        assert_eq!(shown(&mut cx), ["orchestrator", "writer", "reviewer", "developer"]);
        click(&mut cx, "heading-skills");
        assert_eq!(shown(&mut cx), ["developer", "reviewer", "orchestrator", "writer"], "ties keep their order");
    }

    #[gpui::test]
    fn the_status_column_has_no_sort_button(cx: &mut TestAppContext) {
        let (_, _, mut cx, _) = host(cx, 800.0);
        assert!(cx.debug_bounds(sel("heading-statuses")).is_none());
        assert!(cx.debug_bounds(sel("heading-runner")).is_some());
    }

    #[gpui::test]
    fn space_or_return_on_a_focused_heading_sorts(cx: &mut TestAppContext) {
        let (state, _, mut cx, _) = host(cx, 800.0);
        state.update_in(&mut cx, |s, window, cx| {
            let focus = s.heading_focus(SortKey("runner"), cx);
            window.focus(&focus, cx);
        });
        cx.run_until_parked();
        cx.simulate_keystrokes("space");
        cx.run_until_parked();
        assert_eq!(state.read_with(&cx, |s, _| s.sort()), Sort::By { key: SortKey("runner"), dir: SortDir::Asc });
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert_eq!(state.read_with(&cx, |s, _| s.sort()), Sort::By { key: SortKey("runner"), dir: SortDir::Desc });
    }

    #[gpui::test]
    fn hovering_a_row_reveals_its_actions(cx: &mut TestAppContext) {
        let (_, _, mut cx, events) = host(cx, 800.0);
        assert!(cx.debug_bounds(sel("actions-shown-developer")).is_none(), "quiet at rest");
        let row = center(&mut cx, "row-developer");
        cx.simulate_mouse_move(row, None, Modifiers::none());
        cx.run_until_parked();
        assert!(cx.debug_bounds(sel("actions-shown-developer")).is_some(), "hover shows them");
        assert!(cx.debug_bounds(sel("actions-shown-reviewer")).is_none(), "only on the hovered row");
        // An action reports itself, not the row's open.
        click(&mut cx, "edit-developer");
        assert_eq!(*events.borrow(), [TableEvent::Action { row: "developer".into(), action: "edit" }]);
        // Away from the table, they go again.
        cx.simulate_mouse_move(point(px(1100.0), px(880.0)), None, Modifiers::none());
        cx.run_until_parked();
        assert!(cx.debug_bounds(sel("actions-shown-developer")).is_none());
    }

    #[gpui::test]
    fn a_row_click_opens_it_and_selects_it(cx: &mut TestAppContext) {
        let (state, _, mut cx, events) = host(cx, 800.0);
        click(&mut cx, "row-reviewer");
        assert_eq!(*events.borrow(), [TableEvent::Open("reviewer".into())]);
        assert_eq!(state.read_with(&cx, |s, _| s.selected().cloned()), Some("reviewer".into()));
    }

    #[gpui::test]
    fn the_keyboard_moves_opens_deletes_and_jumps(cx: &mut TestAppContext) {
        let (state, _, mut cx, events) = host(cx, 800.0);
        state.update_in(&mut cx, |s, window, cx| s.focus(window, cx));
        cx.run_until_parked();
        let selected = |cx: &mut VisualTestContext| state.read_with(cx, |s, _| s.selected().map(|s| s.to_string()));
        assert_eq!(selected(&mut cx).as_deref(), Some("orchestrator"), "focus enters on the first row");
        assert!(cx.debug_bounds(sel("actions-shown-orchestrator")).is_some(), "the selection shows its actions");
        cx.simulate_keystrokes("up");
        assert_eq!(selected(&mut cx).as_deref(), Some("orchestrator"), "stops at the top");
        cx.simulate_keystrokes("down");
        cx.run_until_parked();
        assert_eq!(selected(&mut cx).as_deref(), Some("developer"));
        let delete = if cfg!(target_os = "macos") { "cmd-backspace" } else { "ctrl-backspace" };
        cx.simulate_keystrokes(&format!("enter {delete} shift-f10"));
        cx.run_until_parked();
        assert_eq!(
            *events.borrow(),
            [
                TableEvent::Open("developer".into()),
                TableEvent::Delete("developer".into()),
                TableEvent::Menu("developer".into()),
            ]
        );
        events.borrow_mut().clear();
        // Type-to-jump: the next row starting with the letter, wrapping.
        cx.simulate_keystrokes("r");
        assert_eq!(selected(&mut cx).as_deref(), Some("reviewer"));
        cx.simulate_keystrokes("o");
        assert_eq!(selected(&mut cx).as_deref(), Some("orchestrator"));
        // The orchestrator can't be deleted: ⌘⌫ does nothing there.
        cx.simulate_keystrokes(delete);
        assert!(events.borrow().is_empty());
        // The keyboard's row follows its row through a sort.
        click(&mut cx, "heading-agent");
        state.update_in(&mut cx, |s, window, cx| s.focus(window, cx));
        cx.run_until_parked();
        assert_eq!(selected(&mut cx).as_deref(), Some("orchestrator"));
        cx.simulate_keystrokes("down");
        cx.run_until_parked();
        assert_eq!(selected(&mut cx).as_deref(), Some("reviewer"), "↓ follows the sorted order");
        events.borrow_mut().clear();
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert_eq!(*events.borrow(), [TableEvent::Escape]);
        let focused = cx.update(|window, cx| state.read(cx).focus_handle().is_focused(window));
        assert!(!focused, "Esc hands focus back");
    }

    #[gpui::test]
    fn a_narrow_table_wraps_its_columns_under_the_name(cx: &mut TestAppContext) {
        let (_, host, mut cx, _) = host(cx, 800.0);
        assert!(cx.debug_bounds(sel("cell-developer-runner")).is_some());
        assert!(cx.debug_bounds(sel("heading-runner")).is_some());
        host.update(&mut cx, |h, cx| {
            h.width = 520.0;
            cx.notify();
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds(sel("cell-developer-runner")).is_none(), "runner leaves its column");
        assert!(cx.debug_bounds(sel("heading-runner")).is_none());
        assert!(cx.debug_bounds(sel("cell-developer-agent-name")).is_some(), "the name stays");
        assert!(cx.debug_bounds(sel("edit-developer")).is_some(), "the actions stay");
        let table = cx.debug_bounds(sel("table")).unwrap();
        let row = cx.debug_bounds(sel("row-developer")).unwrap();
        assert!(row.right() <= table.right(), "never wider than the table: {row:?} in {table:?}");
        assert!(row.size.height > px(ROW_H_TWO_LINE), "the wrapped lines grow the row");
    }

    /// A table whose second column is a control (`Cell::Element`).
    struct ControlHost {
        state: Entity<TableState>,
        width: f32,
    }

    impl Render for ControlHost {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let control = div()
                .id("control")
                .debug_selector(|| format!("{AGENTS}-control"))
                .w(px(60.0))
                .h(px(24.0))
                .into_any_element();
            let table = Table::new(
                &self.state,
                vec![
                    Column::name("action", "Action"),
                    Column::fixed("shortcuts", "Shortcuts", 240.0).right().wraps_as_control(),
                ],
            )
            .rows(vec![Row::new(
                "palette",
                vec![Cell::Name(Name::new("Open command palette")), Cell::Element { element: control, text: "⌃P".into() }],
            )]);
            div().size_full().p(px(20.0)).child(div().w(px(self.width)).child(table))
        }
    }

    #[gpui::test]
    fn a_narrow_table_wraps_a_control_as_itself(cx: &mut TestAppContext) {
        cx.update(|cx| {
            cx.set_global(Theme::resolve(ThemePreference::Dark, WindowAppearance::Dark));
            gpui_kit::init(cx);
        });
        let window = cx.add_window(|_, cx| ControlHost { state: cx.new(|cx| TableState::new(AGENTS, cx)), width: 800.0 });
        let host = window.root(cx).unwrap();
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        cx.simulate_resize(gpui::size(px(1200.0), px(900.0)));
        cx.run_until_parked();
        let name = cx.debug_bounds(sel("cell-palette-action-name")).expect("the name draws");
        let control = cx.debug_bounds(sel("control")).expect("the control draws in its column");
        assert!(control.left() > name.right(), "beside the name at 800");

        host.update(&mut cx, |h, cx| {
            h.width = 520.0;
            cx.notify();
        });
        cx.run_until_parked();
        let name = cx.debug_bounds(sel("cell-palette-action-name")).unwrap();
        let control = cx.debug_bounds(sel("control")).expect("the control still draws, not its text");
        assert!(control.top() >= name.bottom(), "under the name when narrow: {control:?} {name:?}");
        let row = cx.debug_bounds(sel("row-palette")).unwrap();
        assert!(control.bottom() <= row.bottom() && control.right() <= row.right(), "inside its row");
    }

    /// Text with line breaks (a workflow's `description: |`), in every cell
    /// type that carries text.
    const MULTI: [&str; 2] = ["line one\nline two", "a\r\nb"];

    fn multi_line_columns() -> Vec<Column> {
        let col = |key, heading| Column::fixed(key, heading, 120.0).sortable();
        vec![
            Column::name("name", "Name").sortable(),
            col("text", "Text"),
            col("mono", "Mono"),
            col("path", "Path"),
            col("status", "Status"),
            col("pill", "Pill"),
            col("pills", "Pills"),
            col("glyphs", "Glyphs"),
            col("keys", "Keys"),
            col("control", "Control"),
        ]
    }

    fn multi_line_rows() -> Vec<Row> {
        MULTI
            .iter()
            .enumerate()
            .map(|(i, &t)| {
                let control = div().w(px(40.0)).h(px(20.0)).into_any_element();
                Row::new(
                    format!("row{i}"),
                    vec![
                        Cell::Name(Name::new(t).badge(t).secondary(format!("{t}\n{t}"))),
                        Cell::text_over(t, t),
                        Cell::Mono(t.into()),
                        Cell::Path(format!("/one/{t}/three/four\n").into()),
                        Cell::Status { tone: StatusTone::Ok, label: t.into() },
                        Cell::Pill(Pill::neutral(t)),
                        Cell::Pills(vec![Pill::neutral(t); 6]),
                        Cell::StatusGlyphs(vec![(StatusCategory::Active, t.into()); 6]),
                        Cell::Keys(vec![t.into()]),
                        Cell::Element { element: control, text: t.into() },
                    ],
                )
            })
            .collect()
    }

    struct MultiLineHost {
        state: Entity<TableState>,
        width: f32,
    }

    impl Render for MultiLineHost {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let table = Table::new(&self.state, multi_line_columns()).rows(multi_line_rows());
            div().size_full().p(px(20.0)).child(div().w(px(self.width)).child(table))
        }
    }

    #[gpui::test]
    fn every_cell_is_one_line_once_in_the_table(cx: &mut TestAppContext) {
        let table = cx.update(|cx| {
            let state = cx.new(|cx| TableState::new(AGENTS, cx));
            Table::new(&state, multi_line_columns()).rows(multi_line_rows())
        });
        for row in &table.rows {
            for cell in &row.cells {
                let texts = [cell.summary(), format!("{:?}", cell.sort_value())];
                assert!(texts.iter().all(|t| !t.contains(['\n', '\r'])), "{texts:?}");
                if let Cell::Name(n) = cell {
                    let parts = [Some(&n.name), n.badge.as_ref(), n.secondary.as_ref()];
                    assert!(parts.into_iter().flatten().all(|t| !t.contains(['\n', '\r'])), "{n:?}");
                }
            }
        }
        assert_eq!(table.rows[0].cells[1].summary(), "line one line two");
        assert_eq!(table.rows[1].cells[1].summary(), "a b");
    }

    #[gpui::test]
    fn multi_line_text_draws_as_one_line_in_every_cell(cx: &mut TestAppContext) {
        cx.update(|cx| {
            cx.set_global(Theme::resolve(ThemePreference::Dark, WindowAppearance::Dark));
            gpui_kit::init(cx);
        });
        let window = cx.add_window(|_, cx| MultiLineHost { state: cx.new(|cx| TableState::new(AGENTS, cx)), width: 1100.0 });
        let host = window.root(cx).unwrap();
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        cx.simulate_resize(gpui::size(px(1200.0), px(900.0)));
        // Drawing it measures every cell (`text_width`), which shaped the
        // raw text and panicked on its newline.
        cx.run_until_parked();
        let name = cx.debug_bounds(sel("cell-row0-name-name")).expect("the name draws");
        assert!(name.size.height <= px(24.0), "one line, not two: {name:?}");
        let text = cx.debug_bounds(sel("cell-row0-text")).expect("the text draws");
        assert!(text.size.height <= px(24.0), "one line, not two: {text:?}");
        // Sorting on each column reads the sort keys.
        for key in ["name", "text", "mono", "path", "status", "pill", "pills", "glyphs", "keys", "control"] {
            click(&mut cx, &format!("heading-{key}"));
        }
        // Narrow, the columns wrap under the name as text.
        host.update(&mut cx, |h, cx| {
            h.width = 520.0;
            cx.notify();
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds(sel("cell-row1-name-name")).is_some());
    }

    #[gpui::test]
    fn pills_past_the_column_collapse_into_a_count(cx: &mut TestAppContext) {
        let (_, _, mut cx, _) = host_with(cx, 800.0, Body::Rows, true);
        assert!(cx.debug_bounds(sel("cell-toggle-sidebar-tags-more")).is_some(), "four tags overflow 180");
        assert!(cx.debug_bounds(sel("cell-open-settings-tags-more")).is_none(), "one tag fits");
    }

    #[gpui::test]
    fn the_empty_state_and_the_failure_report_their_buttons(cx: &mut TestAppContext) {
        let empty = Body::Empty(Empty {
            icon: icons::FOLDER,
            title: "No workspaces yet".into(),
            hint: "Workspaces give each agent its own worktree.".into(),
            action: Some((icons::PLUS, "New workspace".into())),
        });
        let (_, host, mut cx, events) = host_with(cx, 520.0, empty, false);
        assert!(cx.debug_bounds(sel("row-developer")).is_none(), "no rows over the empty state");
        click(&mut cx, "empty-action");
        host.update(&mut cx, |h, cx| {
            h.body = Body::Failed(Failure { message: "Couldn't read workspaces.".into(), detail: "oops".into() });
            cx.notify();
        });
        cx.run_until_parked();
        click(&mut cx, "retry");
        assert_eq!(*events.borrow(), [TableEvent::EmptyAction, TableEvent::Retry]);
    }

    #[gpui::test]
    fn skeletons_wait_before_showing(cx: &mut TestAppContext) {
        let (_, _, mut cx, _) = host_with(cx, 800.0, Body::Loading, false);
        assert!(cx.debug_bounds(sel("skeleton")).is_some(), "the frame keeps the rows' room");
        assert!(cx.debug_bounds(sel("skeleton-bar-0-0")).is_none(), "no bars for a fast read");
        std::thread::sleep(SKELETON_DELAY);
        cx.executor().advance_clock(SKELETON_DELAY);
        cx.run_until_parked();
        assert!(cx.debug_bounds(sel("skeleton-bar-0-0")).is_some(), "bars once the read is slow");
        assert!(cx.debug_bounds(sel("skeleton-bar-2-2")).is_some());
    }

    #[test]
    fn an_action_names_its_row() {
        assert_eq!(action_label("Edit", "developer"), "Edit developer");
    }

    #[test]
    fn the_name_column_takes_what_the_others_leave() {
        let cols = agent_columns();
        let refs: Vec<&Column> = cols.iter().collect();
        // 800 - 2 (frame) - 32 (padding) - 64 (actions) - 4 × 16 (gaps)
        // - 132 - 228 - 48 = 230.
        assert_eq!(column_widths(&refs, 800.0, false, true), vec![230.0, 132.0, 228.0, 48.0]);
        assert_eq!(column_widths(&refs, 500.0, false, true)[0], NAME_MIN_W, "never under its least");
    }
}
