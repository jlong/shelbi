//! The Changelog's timeline strip, in cells: a minimap of the whole
//! changelog down the page's left edge (the desktop's strip, from
//! `desktop/src/views/changelog.rs`, over the same shared logic in
//! [`shelbi_app::changelog`]).
//!
//! One row per slot ([`ChangelogModel::strip`]: every match, not only the
//! shown pages, and a slot per release between the entries around it):
//! an entry's tick a muted `─`, the current entry's a loud `━━`, a
//! release's a cyan `───` with its name beside it. When the slots outnumber
//! the rows the strip slides with the reader ([`strip_offset`]); only the
//! slots in the room draw, so a name is always on its own tick's row and
//! never cut at either end.
//!
//! The pointer works the strip as on the desktop, in whole cells and with
//! no easing (the TUI has no animation clock):
//!
//! - **Magnifier.** Ticks within [`REACH_ROWS`] of the pointer grow toward
//!   it by up to [`GROW`] cells, the nearest the most ([`strip_pull`] on a
//!   row scaled to [`STRIP_REACH`] / [`REACH_ROWS`]); the whole column
//!   counts as on the ticks, so only rows set the growth there, and it
//!   fades across the entries beside it. A release's name rides out at the
//!   end of its tick.
//! - **Label.** While the magnifier is on or the pointer is over the
//!   column, a one-line label right of the ticks names the entry nearest
//!   the pointer's row ([`slot_at`], [`label_target`]): its title, then its
//!   day, muted. Nearest a release none shows: its name is beside its tick.
//! - **Hold.** Over the column the strip keeps its own offset (so a clicked
//!   tick stays under the pointer, and the wheel there scrolls it within
//!   its overflow: [`strip_scrolled`]) until the pointer is [`HOLD_REACH`]
//!   columns from the column, or off the page's body; then it follows the
//!   reader again at once. Only the column starts a hold ([`strip_holds`]).
//!
//! [`ChangelogModel::strip`]: shelbi_app::changelog::ChangelogModel::strip

use ratatui::{
    buffer::Buffer,
    layout::Rect,
    style::{Modifier, Style},
};
use shelbi_app::changelog::{
    label_target, label_top, slot_at, strip_holds, strip_pull, strip_scrolled, within_reach, Release,
    StripSlot, STRIP_REACH,
};
#[cfg(doc)]
use shelbi_app::changelog::strip_offset;
use unicode_width::UnicodeWidthStr;

use crate::panel::truncate_right;
use crate::theme::palette;

/// Below this width the strip hides (the version headers stay).
pub(super) const MIN_WIDTH: u16 = 60;
/// Columns from the page's left edge to the ticks.
const INSET: u16 = 1;
/// A tick's length at rest: an entry's, the current entry's, a release's.
const TICK: u16 = 1;
const TICK_CURRENT: u16 = 2;
const TICK_RELEASE: u16 = 3;
/// The most a tick grows toward the pointer.
pub(super) const GROW: u16 = 3;
/// The ticks' columns, the longest grown the most: the label starts a
/// blank right of them.
pub(super) const TICKS_W: u16 = INSET + TICK_RELEASE + GROW;
/// The widest a release's name gets beside its tick.
const NAME_MAX: usize = 12;
/// How many rows the pointer's pull reaches: a tick this many rows from
/// it, or more, is at rest.
pub(super) const REACH_ROWS: f32 = 4.0;
/// A row and a column in the shared strip math's points (a cell is about
/// twice as tall as it is wide).
const ROW: f32 = STRIP_REACH / REACH_ROWS;
const COL: f32 = ROW / 2.0;
/// How far right of the strip's column, in columns, the pointer can go and
/// keep the strip held.
pub(super) const HOLD_REACH: u16 = 20;
/// Rows one wheel notch moves the strip.
pub(super) const WHEEL_ROWS: f32 = 3.0;

/// The strip's width over a changelog with `releases`: its ticks, the
/// longest name (up to [`NAME_MAX`]) a blank right of a release's grown
/// tick, and a blank before the reading column's pills.
pub(super) fn width(releases: &[Release]) -> u16 {
    let names = releases.iter().map(|r| r.label.width().min(NAME_MAX)).max();
    TICKS_W + names.map_or(0, |n| 1 + n as u16) + 1
}

/// Where the strip drew last: its column (the page's left edge, the
/// viewport's rows), how many slots it has, and how far it's slid.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Frame {
    pub rect: Rect,
    pub len: usize,
    pub offset: usize,
}

impl Frame {
    /// How many slots are in the room (from the offset down).
    fn shown(&self) -> usize {
        self.len.saturating_sub(self.offset).min(self.rect.height as usize)
    }

    /// The slot whose tick is on screen row `row`, if one is.
    pub fn slot_on(&self, row: u16) -> Option<usize> {
        let r = row.checked_sub(self.rect.y)? as usize;
        (r < self.shown()).then_some(self.offset + r)
    }

    /// Whether (`col`, `row`) is over the strip's column.
    pub fn over(&self, col: u16, row: u16) -> bool {
        col >= self.rect.x && col < self.rect.right() && row >= self.rect.y && row < self.rect.bottom()
    }

    /// The ticks' span down the room, in rows from its top: the first
    /// shown to the last.
    fn span(&self) -> (f32, f32) {
        (0.0, self.shown().saturating_sub(1) as f32)
    }

    /// A pointer at (`col`, `row`) in the shared math's points, from the
    /// room's top and the column's right edge (the whole column is on the
    /// ticks' line).
    fn spot(&self, (col, row): (u16, u16)) -> (f32, f32) {
        // Off the column, counted from its right edge (the first column
        // past it is one away).
        let across = if col >= self.rect.right() { (col - self.rect.right() + 1) as f32 } else { 0.0 };
        (across * COL, (row as f32 - self.rect.y as f32) * ROW)
    }
}

/// The strip's state under the pointer.
#[derive(Debug, Clone, Default)]
pub(super) struct Strip {
    /// The pointer over the page's body (column, row), while it is.
    pointer: Option<(u16, u16)>,
    /// Whether it's over the strip's column.
    over: bool,
    /// The strip's own offset while held.
    held: Option<usize>,
    /// The offset it last drew at (where a hold starts from).
    drawn: usize,
}

impl Strip {
    /// The pointer moved to `at` on the page's body (`None`: off it), with
    /// the strip last drawn as `frame` (`None`: hidden). Holds the strip
    /// over its column, and lets it go [`HOLD_REACH`] columns from it.
    pub fn point(&mut self, at: Option<(u16, u16)>, frame: Option<&Frame>) {
        let (Some((col, row)), Some(frame)) = (at, frame) else {
            *self = Strip { drawn: self.drawn, ..Strip::default() };
            return;
        };
        let over = frame.over(col, row);
        let away = col.saturating_sub(frame.rect.right());
        let within = away < HOLD_REACH;
        let was = self.held.is_some();
        match (was, strip_holds(was, over, within, false)) {
            (false, true) => self.held = Some(self.drawn),
            (true, false) => self.held = None,
            _ => {}
        }
        self.pointer = Some((col, row));
        self.over = over;
    }

    /// The offset to draw at: the held one (within the overflow), else
    /// `follow`, the one that follows the reader.
    pub fn offset(&mut self, follow: usize, overflow: usize) -> usize {
        let offset = self.held.map_or(follow, |held| held.min(overflow));
        self.drawn = offset;
        offset
    }

    /// The wheel over the column moved the strip `rows` toward its end
    /// (negative: its start), from where it is; it holds there.
    pub fn wheel(&mut self, rows: f32, frame: &Frame) {
        let from = self.held.unwrap_or(self.drawn) as f32;
        let to = strip_scrolled(from, rows, frame.len as f32, frame.rect.height as f32);
        self.held = Some(to.round().max(0.0) as usize);
    }

    /// Whether the strip keeps its own offset.
    #[cfg(test)]
    pub fn held(&self) -> bool {
        self.held.is_some()
    }

    /// Whether the pointer is within reach of a tick (the magnifier is on).
    fn near(&self, frame: &Frame) -> bool {
        let Some(at) = self.pointer else {
            return false;
        };
        let (top, bottom) = frame.span();
        frame.shown() > 0 && within_reach(frame.spot(at), 0.0, (top * ROW, bottom * ROW))
    }

    /// How many cells slot `k`'s tick grows toward the pointer.
    fn grow(&self, frame: &Frame, k: usize) -> u16 {
        let Some(at) = self.pointer.filter(|_| self.near(frame)) else {
            return 0;
        };
        let (x, y) = frame.spot(at);
        let tick = (k - frame.offset) as f32 * ROW;
        let pull = strip_pull(x.hypot(y - tick));
        (pull * GROW as f32 + 1e-3).floor() as u16
    }

    /// The slot the label names: the one nearest the pointer's row, while
    /// the magnifier is on or the pointer is over the column, and while
    /// it's an entry.
    pub fn labelled(&self, frame: &Frame, slots: &[StripSlot<'_>]) -> Option<usize> {
        let (_, row) = self.pointer.filter(|_| self.over || self.near(frame))?;
        let y = row.checked_sub(frame.rect.y)? as f32 + 0.5;
        let (span, offset, count) = (frame.span(), frame.offset as f32, frame.len);
        let y = label_target(Some(y), span, offset, 1.0, count, |k| matches!(slots.get(k), Some(StripSlot::Entry { .. })))?;
        slot_at(y, span, offset, 1.0, count)
    }

    /// Draw the ticks in `frame`, slot `current`'s the current entry's.
    pub fn draw(&self, buf: &mut Buffer, frame: &Frame, slots: &[StripSlot<'_>], current: Option<usize>) {
        let x = frame.rect.x + INSET;
        let right = frame.rect.right().saturating_sub(1);
        for r in 0..frame.shown() {
            let k = frame.offset + r;
            let Some(slot) = slots.get(k) else {
                break;
            };
            let y = frame.rect.y + r as u16;
            let grow = self.grow(frame, k);
            let (rest, glyph, style, name) = match slot {
                StripSlot::Release(release) => (
                    TICK_RELEASE,
                    "─",
                    Style::default().fg(palette().cyan),
                    Some(release.label.as_str()),
                ),
                _ if Some(k) == current => (
                    TICK_CURRENT,
                    "━",
                    Style::default().fg(palette().white).add_modifier(Modifier::BOLD),
                    None,
                ),
                _ => (TICK, "─", Style::default().fg(palette().muted), None),
            };
            let len = rest + grow;
            buf.set_string(x, y, glyph.repeat(len as usize), style);
            if let Some(name) = name {
                let at = x + len + 1;
                let room = right.saturating_sub(at) as usize;
                if room > 0 {
                    buf.set_stringn(at, y, truncate_right(name, room.min(NAME_MAX)), room, style);
                }
            }
        }
    }

    /// Draw the label naming the entry nearest the pointer, while it shows:
    /// one line right of the ticks on the pointer's row, its title then its
    /// day (muted), inside `body` (the page's area across, the room's rows).
    pub fn draw_label(&self, buf: &mut Buffer, frame: &Frame, slots: &[StripSlot<'_>], body: Rect) {
        let Some(caption) = self.labelled(frame, slots).and_then(|k| slots[k].caption()) else {
            return;
        };
        let Some((_, row)) = self.pointer else {
            return;
        };
        let middle = row as f32 + 0.5;
        let top = label_top(middle, 1.0, body.y as f32, body.bottom() as f32);
        let y = top.floor() as u16;
        let x = frame.rect.x + TICKS_W + 1;
        let room = body.right().saturating_sub(x + 1) as usize;
        // A blank of padding at each end, two between the title and day.
        let date_w = caption.date.width();
        if room < date_w + 6 || y < body.y || y >= body.bottom() {
            return;
        }
        let title = truncate_right(&caption.title, room - date_w - 4);
        let fill = Style::default().bg(palette().dialog);
        let width = title.width() + date_w + 4;
        buf.set_string(x, y, " ".repeat(width), fill);
        let (end, _) = buf.set_stringn(x + 1, y, &title, room, fill.fg(palette().white));
        buf.set_string(end + 2, y, &caption.date, fill.fg(palette().muted));
    }
}
