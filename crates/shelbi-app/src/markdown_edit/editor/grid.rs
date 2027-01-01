//! Editing a table in its grid: the caret in a cell, what's typed there kept
//! inside the cell, and the rows and columns round it added and removed.
//!
//! A cell is edited as a row of its own ([`Editor::leaf`]): the caret and a
//! selection stay in it, and an edit ([`Editor::write`]) changes its text
//! alone, a pipe escaped and a line break written `<br>` so the line keeps
//! its cells. A line written without pipes at its ends, or without some of
//! its cells, gets them in the same undo step as the first edit of a cell in
//! it. Nothing is rewritten before that: moving through a table never
//! changes it.
//!
//! A table is edited as its source instead when it's asked for
//! ([`Editor::show_table_source`]), while it's being typed out by hand, and
//! while a selection runs into it from outside.

use std::ops::Range;
use std::sync::Arc;

use super::super::blocks::{Row, TablePart};
use super::super::table::{cell_text, CellAt, Line, TableEdit};
use super::{holds, next_boundary, prev_boundary, word_left, word_right, Editor, Kind};
use crate::issue_edit::Splice;

/// Where in a cell the caret goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Spot {
    Start,
    End,
    /// All of its text, selected.
    All,
}

impl Editor {
    /// The cell being edited in its table's grid: the one the caret, or all
    /// of the selection, is in. `None` outside a table, and in one shown as
    /// its source.
    pub fn cell(&self) -> Option<CellAt> {
        if self.plain {
            return None;
        }
        if !self.has_selection() && self.unwritten.is_some() {
            return self.unwritten;
        }
        let at = self.doc.cell_at(self.head)?;
        (self.doc.cell_at(self.anchor) == Some(at) && self.on_grid(at.row)).then_some(at)
    }

    /// The selection that shows the source of what it touches (a fenced
    /// block's fences, an image, a table's lines), for [`super::Doc::hidden_rows`],
    /// [`super::Doc::grid_rows`] and [`super::Doc::image_rows`]: none while a
    /// table is edited in its grid.
    pub fn revealing(&self) -> Option<Range<usize>> {
        self.cell().is_none().then(|| self.selection())
    }

    /// Whether the caret is in a table shown as its source.
    pub fn in_table_source(&self) -> bool {
        self.source.is_some()
    }

    /// Show the caret's table as its source, until the caret leaves it.
    pub fn show_table_source(&mut self) -> bool {
        let Some(at) = self.cell() else {
            return false;
        };
        self.moved();
        self.source = self.doc.table_index(at.row);
        true
    }

    /// Back from the source to the grid, the caret in the cell it's at.
    pub fn show_table_grid(&mut self) -> bool {
        if self.source.is_none() {
            return false;
        }
        self.rest(self.head);
        self.moved();
        true
    }

    /// Put the caret at `src`, in `cell` when that's one its line leaves
    /// out: `src` alone can't name it.
    pub fn place(&mut self, src: usize, cell: Option<CellAt>, extend: bool) {
        self.move_to(src, extend);
        if let Some(at) = cell.filter(|_| !extend) {
            if self.on_grid(at.row) && self.doc.is_unwritten(at) {
                self.unwritten = Some(at);
            }
        }
    }

    // ---- where things are ------------------------------------------------------

    /// Whether row `r` is a table's line, edited in the grid.
    fn on_grid(&self, r: usize) -> bool {
        self.doc.rows.get(r).is_some_and(|row| row.table().is_some())
            && (self.source.is_none() || self.doc.table_index(r) != self.source)
    }

    /// The row whose text source offset `src` is in, a table's cell on its
    /// grid, and the display offset `src` shows at in it.
    pub(super) fn leaf(&self, src: usize) -> (&Row, usize) {
        let here = if src == self.head { self.cell() } else { None };
        let at = here.or_else(|| self.doc.cell_at(src).filter(|at| self.on_grid(at.row)));
        let row = at
            .and_then(|at| self.doc.cell(at))
            .unwrap_or_else(|| &self.doc.rows[self.doc.row_of(src)]);
        (row, row.display_of(src))
    }

    /// The rows `range` (the selection, or part of what it's in) touches:
    /// the one cell, while a cell is edited.
    pub(super) fn leaves(&self, range: Range<usize>) -> Vec<&Row> {
        match self.cell().and_then(|at| self.doc.cell(at)) {
            Some(cell) => vec![cell],
            None => {
                let (a, b) = (self.doc.row_of(range.start), self.doc.row_of(range.end));
                self.doc.rows[a..=b].iter().collect()
            }
        }
    }

    /// The canonical caret for `src`: on a grid, in a cell's text.
    pub fn snap(&self, src: usize) -> usize {
        let r = self.doc.row_of(src);
        if self.plain || !self.on_grid(r) {
            return self.doc.snap(src);
        }
        match self.doc.cell_at(src).and_then(|at| self.doc.cell(at)) {
            Some(cell) => cell.snap(src),
            // The delimiter line has no place in the grid: the header's end.
            None => self
                .doc
                .cell_row(r, true)
                .and_then(|r| self.doc.rows[r].table()?.cells.last())
                .map_or(src, |c| c.source_of(c.display.len())),
        }
    }

    /// The offset in the cell at `at` nearest `src`.
    pub(super) fn within(&self, at: CellAt, src: usize) -> usize {
        let Some(cell) = self.doc.cell(at) else {
            return src;
        };
        if self.doc.is_unwritten(at) {
            return self.head;
        }
        let (start, end) = (cell.source_of(0), cell.source_of(cell.display.len()));
        if self.doc.cell_at(src) == Some(at) {
            cell.snap(src)
        } else if src < start {
            start
        } else {
            end
        }
    }

    /// What the cell at `at` has between its pipes; `None` for one its line
    /// leaves out.
    pub(super) fn room(&self, at: CellAt) -> Option<Range<usize>> {
        self.doc.rows.get(at.row)?.table()?.rooms.get(at.col).cloned()
    }

    // ---- putting the caret ---------------------------------------------------------

    /// Put the selection at `anchor` and `head`, each out of hidden syntax.
    pub(super) fn put(&mut self, anchor: usize, head: usize) {
        let len = self.text.len();
        let (a, h) = (anchor.min(len), head.min(len));
        let one_cell = || {
            let at = self.doc.cell_at(a)?;
            (self.doc.cell_at(h) == Some(at) && self.on_grid(at.row)).then_some(at)
        };
        let (a, h) = if a == h || one_cell().is_some() {
            (self.snap(a), self.snap(h))
        } else {
            (self.doc.snap(a), self.doc.snap(h))
        };
        self.anchor = a;
        self.head = h;
    }

    /// [`Self::put`] after the text changed under the caret (an undo, a
    /// change made elsewhere): a table edited as its source stays so.
    pub(super) fn land(&mut self, anchor: usize, head: usize) {
        let len = self.text.len();
        self.head = super::floor_char(&self.text, head.min(len));
        self.leave_source();
        self.put(anchor, head);
    }

    /// Put the caret at `src`, a table there in its grid.
    pub(super) fn rest(&mut self, src: usize) {
        self.source = None;
        self.put(src, src);
    }

    /// Stop showing a table's source once the caret is out of it.
    pub(super) fn leave_source(&mut self) {
        if self.source.is_some() && self.doc.table_index(self.doc.row_of(self.head)) != self.source {
            self.source = None;
        }
    }

    /// Put the caret in the cell at `at`.
    pub(super) fn enter_cell(&mut self, at: CellAt, spot: Spot) {
        let Some(cell) = self.doc.cell(at) else {
            return;
        };
        let (start, end) = (cell.source_of(0), cell.source_of(cell.display.len()));
        let (a, h) = match spot {
            Spot::Start => (start, start),
            Spot::End => (end, end),
            Spot::All => (cell.lines.start, cell.lines.end),
        };
        self.anchor = a;
        self.head = h;
        self.moved();
        if self.doc.is_unwritten(at) {
            self.unwritten = Some(at);
        }
    }

    /// Left (`back`) or right on a table's grid, or into one: through a
    /// cell's text, then to the next cell, and out at the table's ends. A
    /// selection (`extend`) stops at the cell's edge. False when it isn't
    /// about a table.
    pub(super) fn step_in_table(&mut self, back: bool, word: bool, extend: bool) -> bool {
        let Some(at) = self.cell() else {
            if extend || self.has_selection() {
                return false;
            }
            let (r, d) = self.doc.locate(self.head);
            let (edge, next) = if back {
                (d == 0, r.checked_sub(1))
            } else {
                (d == self.doc.rows[r].display.len(), Some(r + 1))
            };
            let Some(next) = next.filter(|&n| edge && self.on_grid(n)) else {
                return false;
            };
            let (row, spot) = if back { (self.doc.rows[next].table(), Spot::End) } else { (None, Spot::Start) };
            // Up from below a table of a header alone is its delimiter line.
            let row = match row {
                Some(t) if t.part == TablePart::Delimiter => self.doc.cell_row(next, true).unwrap_or(next),
                _ => next,
            };
            let n = self.doc.rows[row].table().map_or(1, |t| t.cells.len());
            self.enter_cell(CellAt { row, col: if back { n - 1 } else { 0 } }, spot);
            return true;
        };
        let (row, d) = self.leaf(self.head);
        let text = &row.display;
        let inside = if back { d > 0 } else { d < text.len() };
        if inside {
            let to = match (back, word) {
                (true, true) => word_left(text, d),
                (true, false) => prev_boundary(text, d),
                (false, true) => word_right(text, d),
                (false, false) => next_boundary(text, d),
            };
            let to = row.source_of(to);
            self.move_to(to, extend);
        } else if extend {
        } else if let Some(next) = self.doc.next_cell(at, back) {
            self.enter_cell(next, if back { Spot::End } else { Spot::Start });
        } else {
            let block = self.doc.rows[at.row].block;
            let out = if back {
                self.doc.rows[..at.row].iter().rfind(|r| r.block != block).map(|r| r.source_of(r.display.len()))
            } else {
                self.doc.rows[at.row..].iter().find(|r| r.block != block).map(|r| r.source_of(0))
            };
            if let Some(out) = out {
                self.move_to(out, false);
            }
        }
        true
    }

    // ---- editing a cell ----------------------------------------------------------------

    /// [`Self::apply`], and in a table's cell the cell's text kept inside
    /// it.
    pub(super) fn write(&mut self, range: Range<usize>, new: &str, sel: (usize, usize), kind: Kind) {
        let Some(at) = self.cell() else {
            self.apply(range, new, sel, kind);
            return;
        };
        let wrote_out = self.write_out();
        let shift = wrote_out.unwrap_or(0);
        let range = moved_by(range.start, shift)..moved_by(range.end, shift);
        let sel = (moved_by(sel.0, shift), moved_by(sel.1, shift));
        let Some(room) = self.room(at).filter(|room| holds(room, &range)) else {
            return;
        };
        let was = self.text[room.clone()].to_string();
        let mut now = was.clone();
        now.replace_range(range.start - room.start..range.end - room.start, new);
        let rel = |p: usize| p.saturating_sub(room.start).min(now.len());
        let (text, to) = cell_text(&now, [rel(sel.0), rel(sel.1)]);
        let revision = self.revision;
        if text == now {
            self.apply(range, new, sel, kind);
        } else {
            let s = Splice::between(&was, &text);
            let sel = (room.start + to[0], room.start + to[1]);
            self.apply(room.start + s.start..room.start + s.end, &s.text, sel, kind);
        }
        if wrote_out.is_some() && self.revision != revision {
            self.history.join();
        }
        self.stretch(Some(at));
    }

    /// Give the line of the cell being edited the pipes and cells it was
    /// written without, up to that cell, as a step of its own. How far the
    /// cell's text moved; `None` when the line had it all.
    pub(super) fn write_out(&mut self) -> Option<isize> {
        let at = self.cell()?;
        let row = &self.doc.rows[at.row];
        let lines = row.lines.clone();
        let mut line = Line::read(&self.text[lines.clone()]);
        let written = at.col < line.cells.len();
        if line.is_closed() && written {
            return None;
        }
        let from = self.room(at).map_or(self.head, |r| r.start);
        while line.cells.len() <= at.col {
            line.cells.push("  ".into());
        }
        // Past the padding a first cell was given, or an empty cell's space.
        let pad = usize::from(!written || (at.col == 0 && !line.open));
        let to = lines.start + line.start_of(at.col) + pad;
        let shift = to as isize - from as isize;
        let new = line.write();
        let sel = (moved_by(self.anchor, shift), moved_by(self.head, shift));
        self.apply(lines, &new, sel, Kind::Other);
        Some(shift)
    }

    /// `text` as a composition puts it at `at` in the cell being edited.
    pub(super) fn composed_text(&self, at: usize, text: &str) -> String {
        let before = self
            .cell()
            .and_then(|c| self.room(c))
            .filter(|r| r.start <= at)
            .map_or("", |r| &self.text[r.start..at]);
        let (out, [start, _]) = cell_text(&format!("{before}{text}"), [before.len(); 2]);
        out[start..].to_string()
    }

    /// Read the cell at `at` with the spaces typed round its text while the
    /// caret is past them: trimmed, as a table's cells are, the caret would
    /// wait for the next letter to move.
    pub(super) fn stretch(&mut self, at: Option<CellAt>) {
        let Some((at, room)) = at.and_then(|at| Some((at, self.room(at)?))) else {
            return;
        };
        let sel = self.selection();
        let Some(text) = self.doc.cell(at).map(|c| c.lines.clone()).filter(|_| holds(&room, &sel)) else {
            return;
        };
        let wide = text.start.min(sel.start)..text.end.max(sel.end);
        if wide != text {
            Arc::make_mut(&mut self.doc).stretch_cell(&self.text, at, wide);
            self.stretched = true;
        }
    }

    // ---- rows and columns ------------------------------------------------------------------

    /// Whether `edit` can be made from the cell being edited: the header
    /// stays the first row, and a table keeps a column.
    pub fn can_edit_table(&self, edit: TableEdit) -> bool {
        let Some(t) = self.cell().and_then(|at| self.doc.rows[at.row].table()) else {
            return false;
        };
        match edit {
            TableEdit::RowAbove | TableEdit::DeleteRow => t.part == TablePart::Body,
            TableEdit::DeleteColumn => t.aligns.len() > 1,
            TableEdit::RowBelow | TableEdit::ColumnLeft | TableEdit::ColumnRight => true,
        }
    }

    /// Add or remove a row or a column at the cell being edited, as one undo
    /// step. The caret goes to the new row's or column's cell, or the one
    /// that took the removed one's place. The other cells keep their text as
    /// it's written, and the other columns their alignment.
    pub fn edit_table(&mut self, edit: TableEdit) -> bool {
        if !self.can_edit_table(edit) || self.is_composing() {
            return false;
        }
        let Some(at) = self.cell() else {
            return false;
        };
        let row = &self.doc.rows[at.row];
        let n = row.table().map_or(1, |t| t.cells.len());
        let line = |r: usize| &self.text[self.doc.rows[r].lines.clone()];
        let mut edits: Vec<(Range<usize>, String)> = Vec::new();
        let to = match edit {
            TableEdit::RowAbove => {
                let start = row.lines.start;
                edits.push((start..start, format!("{}\n", Line::read(line(at.row)).blank(n))));
                at
            }
            TableEdit::RowBelow => {
                let header = row.table().is_some_and(|t| t.part == TablePart::Header);
                let above = if header { at.row + 1 } else { at.row };
                let end = self.doc.rows[above].lines.end;
                edits.push((end..end, format!("\n{}", Line::read(line(at.row)).blank(n))));
                CellAt { row: above + 1, ..at }
            }
            TableEdit::DeleteRow => {
                edits.push((self.doc.rows[at.row - 1].lines.end..row.lines.end, String::new()));
                let row = match self.doc.cell_row(at.row, false) {
                    Some(_) => at.row,
                    None => self.doc.cell_row(at.row, true).unwrap_or(0),
                };
                CellAt { row, ..at }
            }
            TableEdit::ColumnLeft | TableEdit::ColumnRight | TableEdit::DeleteColumn => {
                let col = at.col + usize::from(edit == TableEdit::ColumnRight);
                let rows = self.doc.tables().into_iter().find(|t| t.contains(&at.row));
                for r in rows.into_iter().flatten() {
                    let mut l = Line::read(line(r));
                    if edit == TableEdit::DeleteColumn {
                        // (A line that leaves the column out has none to lose.)
                        if col >= l.cells.len() {
                            continue;
                        }
                        l.cells.remove(col);
                        if l.cells.is_empty() {
                            l.cells.push("  ".into());
                        }
                    } else {
                        if col > l.cells.len() {
                            continue;
                        }
                        let delimiter = self.doc.rows[r].table().is_some_and(|t| t.part == TablePart::Delimiter);
                        l.cells.insert(col, if delimiter { " --- " } else { "  " }.into());
                    }
                    edits.push((self.doc.rows[r].lines.clone(), l.write()));
                }
                let col = if edit == TableEdit::DeleteColumn { col.min(n - 2) } else { col };
                CellAt { col, ..at }
            }
        };
        let Some((range, new)) = self.compose(&mut edits) else {
            return false;
        };
        let start = range.start;
        self.history.seal();
        self.apply(range, &new, (start, start), Kind::Other);
        self.source = None;
        self.enter_cell(to, Spot::End);
        self.history.set_after((self.anchor, self.head));
        true
    }
}

fn moved_by(p: usize, shift: isize) -> usize {
    p.saturating_add_signed(shift)
}
