//! GFM tables read as tables: a header row, a delimiter row
//! (`| --- | :---: | ---: |`) and body rows, each line a
//! [`RowKind::Table`] row holding its cells and the table's alignments.
//!
//! A view draws a table's lines as a grid, its delimiter line left out
//! ([`Doc::hidden_rows`]), and it's edited there: the caret sits in a cell
//! ([`CellAt`]), and [`super::Editor`] keeps what's typed in it on the cell's
//! line and inside its pipes ([`cell_text`]). [`TableEdit`] is what can be
//! done to the rows and columns round it.
//!
//! As with a fenced code block's fences ([`super::code`]), the source comes
//! back when it's what is being edited: [`Doc::grid_rows`] draws a table as
//! its lines while the selection it's given touches it, and the editor
//! gives it one ([`super::Editor::revealing`]) that runs in from outside
//! the table, or is in a table asked for as Markdown or still being typed
//! as it. Drawing either way never touches the source.

use std::ops::{Range, RangeInclusive};

use super::blocks::{cell, cell_rooms, escaped, Doc, Row, RowKind, TablePart};

/// A table's cell: its row in the [`Doc`], and its column.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CellAt {
    pub row: usize,
    pub col: usize,
}

/// What can be done to a table's rows and columns, from a cell in it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TableEdit {
    RowAbove,
    RowBelow,
    DeleteRow,
    ColumnLeft,
    ColumnRight,
    DeleteColumn,
}

impl TableEdit {
    /// Whether it's the cell's column it's about, not its row.
    pub fn is_column(self) -> bool {
        matches!(self, TableEdit::ColumnLeft | TableEdit::ColumnRight | TableEdit::DeleteColumn)
    }
}

impl Doc {
    /// Each table's rows: the first and last row index (inclusive).
    pub fn tables(&self) -> Vec<RangeInclusive<usize>> {
        let mut out: Vec<(usize, RangeInclusive<usize>)> = Vec::new();
        for (i, row) in self.rows.iter().enumerate() {
            let Some(block) = row.block.filter(|_| row.table().is_some()) else {
                continue;
            };
            match out.last_mut() {
                Some((b, rows)) if *b == block => *rows = *rows.start()..=i,
                _ => out.push((block, i..=i)),
            }
        }
        out.into_iter().map(|(_, rows)| rows).collect()
    }

    /// Which of [`Self::tables`] row `row` is in.
    pub(super) fn table_index(&self, row: usize) -> Option<usize> {
        self.rows.get(row)?.table()?;
        self.tables().iter().position(|t| t.contains(&row))
    }

    /// The cell at `at`.
    pub fn cell(&self, at: CellAt) -> Option<&Row> {
        self.rows.get(at.row)?.table()?.cells.get(at.col)
    }

    /// The cell source offset `src` is in: the last one whose room starts at
    /// or before it. `None` outside a table and on its delimiter line.
    pub fn cell_at(&self, src: usize) -> Option<CellAt> {
        let row = self.row_of(src);
        let t = self.rows[row].table()?;
        if t.cells.is_empty() {
            return None;
        }
        let col = t.rooms.iter().rposition(|r| r.start <= src).unwrap_or(0);
        Some(CellAt { row, col })
    }

    /// Whether the line of the cell at `at` leaves it out (it's shorter than
    /// the header): there's no place in the source that is that cell's.
    pub(super) fn is_unwritten(&self, at: CellAt) -> bool {
        self.rows[at.row].table().is_some_and(|t| at.col >= t.rooms.len())
    }

    /// The cell after `at` in reading order (before it, `back`), if the
    /// table has one.
    pub(super) fn next_cell(&self, at: CellAt, back: bool) -> Option<CellAt> {
        let row = self.rows.get(at.row)?;
        let n = row.table()?.cells.len();
        if back && at.col > 0 {
            return Some(CellAt { col: at.col - 1, ..at });
        }
        if !back && at.col + 1 < n {
            return Some(CellAt { col: at.col + 1, ..at });
        }
        let row = self.cell_row(at.row, back)?;
        Some(CellAt { row, col: if back { n - 1 } else { 0 } })
    }

    /// The row holding cells after table row `row` (before it, `back`) in
    /// its table.
    pub(super) fn cell_row(&self, row: usize, back: bool) -> Option<usize> {
        let block = self.rows.get(row)?.block;
        let mut at = row;
        loop {
            at = if back { at.checked_sub(1)? } else { at + 1 };
            let r = self.rows.get(at).filter(|r| r.block == block)?;
            if !r.table()?.cells.is_empty() {
                return Some(at);
            }
        }
    }

    /// Read the cell at `at` as `range` of `src`: its text and the spaces
    /// just typed around it, which its trimmed text leaves out.
    pub(super) fn stretch_cell(&mut self, src: &str, at: CellAt, range: Range<usize>) {
        if let Some(RowKind::Table(t)) = self.rows.get_mut(at.row).map(|r| &mut r.kind) {
            if let Some(c) = t.cells.get_mut(at.col) {
                *c = cell(src, range.start, range.end);
            }
        }
    }

    /// Which rows a view draws as a table's grid: every table's lines,
    /// unless `selection` (`None` for a view without the keys) touches the
    /// table. One entry per row.
    pub fn grid_rows(&self, selection: Option<Range<usize>>) -> Vec<bool> {
        let mut grid = vec![false; self.rows.len()];
        for rows in self.tables() {
            let start = self.rows[*rows.start()].lines.start;
            let end = self.rows[*rows.end()].lines.end;
            let touched = selection
                .as_ref()
                .is_some_and(|s| s.start <= end && start <= s.end);
            if !touched {
                for g in &mut grid[rows] {
                    *g = true;
                }
            }
        }
        grid
    }

    /// Hide the delimiter line of each table drawn as a grid (`grid`, from
    /// [`Self::grid_rows`]).
    pub(super) fn hide_table_delimiters(&self, grid: &[bool], hidden: &mut [bool]) {
        for (i, row) in self.rows.iter().enumerate() {
            let delimiter = matches!(&row.kind, RowKind::Table(t) if t.part == TablePart::Delimiter);
            if delimiter && grid.get(i).copied().unwrap_or(false) {
                hidden[i] = true;
            }
        }
    }
}

/// A table line taken apart at its pipes, to put back together with others.
pub(super) struct Line<'a> {
    indent: &'a str,
    /// What's between the pipes, padding and all.
    pub cells: Vec<String>,
    /// Whether it was written with a pipe at its start, and at its end.
    pub open: bool,
    close: bool,
    /// What's after its last pipe (spaces, a `\r`).
    pub tail: &'a str,
}

impl<'a> Line<'a> {
    /// `line`, with a pipe at each end: without them an empty cell at its
    /// edge, or text that reads as another block's start, would change what
    /// the line is.
    pub fn read(line: &'a str) -> Self {
        let rooms = cell_rooms(line);
        let end = line.trim_end().len();
        let (first, last) = (rooms[0].start, rooms[rooms.len() - 1].end);
        let indent = line.len() - line.trim_start().len();
        let (open, close) = (first > indent, last < end);
        let mut cells: Vec<String> = rooms.into_iter().map(|r| line[r].to_string()).collect();
        if !open {
            cells[0].insert(0, ' ');
        }
        if !close {
            cells.last_mut().expect("a line has a cell").push(' ');
        }
        Line {
            indent: &line[..indent],
            cells,
            open,
            close,
            tail: &line[end..],
        }
    }

    pub fn is_closed(&self) -> bool {
        self.open && self.close
    }

    /// Where cell `col` starts in [`Self::write`]'s line.
    pub fn start_of(&self, col: usize) -> usize {
        self.indent.len() + 1 + self.cells[..col].iter().map(|c| c.len() + 1).sum::<usize>()
    }

    pub fn write(&self) -> String {
        format!("{}|{}|{}", self.indent, self.cells.join("|"), self.tail)
    }

    /// An empty row for the table this line is in, `n` columns wide.
    pub fn blank(&self, n: usize) -> String {
        let end = if self.tail.ends_with('\r') { "\r" } else { "" };
        format!("{}|{}{end}", self.indent, "  |".repeat(n))
    }
}

/// `text` as what a cell can hold between its pipes, and where the offsets
/// `at` into it end up: a line break is a `<br>`, a pipe that isn't escaped
/// is, and a backslash at the end is kept off the closing pipe by a space.
pub(super) fn cell_text(text: &str, at: [usize; 2]) -> (String, [usize; 2]) {
    let mut out = String::with_capacity(text.len());
    let mut to = [None; 2];
    for (i, c) in text.char_indices() {
        for (at, to) in at.iter().zip(&mut to) {
            if to.is_none() && *at <= i {
                *to = Some(out.len());
            }
        }
        let escaped = escaped(out.as_bytes(), out.len());
        match c {
            '\n' => {
                // A hard break's backslash is the `<br>`'s job.
                if escaped {
                    out.pop();
                }
                out.push_str("<br>");
            }
            '|' if !escaped => out.push_str("\\|"),
            c => out.push(c),
        }
    }
    let to = to.map(|t| t.unwrap_or(out.len()));
    if escaped(out.as_bytes(), out.len()) {
        out.push(' ');
    }
    (out, to)
}

/// The widths of a table's columns, its cells' padding included, in a room
/// `room` wide (points in the desktop, cells in the TUI): `want` each
/// column's unwrapped width, `least` the widest word each holds. Every
/// column gets what it wants when that fits. Else a column wanting no more
/// than an even share of the room left gets it (a short column next to a
/// long one stays on one line), and the rest each get their least and share
/// what's left by how much more each wants. When even their least doesn't
/// fit, they get it, and the grid scrolls (or, in the TUI, wraps hard).
pub fn column_widths(want: &[f32], least: &[f32], room: f32) -> Vec<f32> {
    let least: Vec<f32> = least.iter().zip(want).map(|(l, w)| l.min(*w)).collect();
    if want.iter().sum::<f32>() <= room {
        return want.to_vec();
    }
    let mut out: Vec<Option<f32>> = vec![None; want.len()];
    loop {
        let open: Vec<usize> = (0..want.len()).filter(|&j| out[j].is_none()).collect();
        let left = room - out.iter().flatten().sum::<f32>();
        let share = left / open.len().max(1) as f32;
        let fits: Vec<usize> = open.iter().copied().filter(|&j| want[j] <= share).collect();
        if fits.is_empty() || fits.len() == open.len() {
            break;
        }
        for j in fits {
            out[j] = Some(want[j]);
        }
    }
    let open: Vec<usize> = (0..want.len()).filter(|&j| out[j].is_none()).collect();
    let left = room - out.iter().flatten().sum::<f32>();
    let floor: f32 = open.iter().map(|&j| least[j]).sum();
    let slack: f32 = open.iter().map(|&j| want[j] - least[j]).sum();
    for j in open {
        out[j] = Some(if floor >= left || slack <= 0.0 {
            least[j]
        } else {
            least[j] + (left - floor) * (want[j] - least[j]) / slack
        });
    }
    out.into_iter().map(|w| w.unwrap_or(0.0)).collect()
}

#[cfg(test)]
mod tests {
    use super::super::blocks::{Align, TableRow};
    use super::super::inline::MarkKind;
    use super::super::Editor;
    use super::*;

    const TABLE: &str = "Intro.\n\n| Element | Shelbi |\n| :--- | ---: |\n| **Use case** | Shipping `code` |\n| Tool | Tabs<br>one each |\n\nAfter.";

    fn table(row: &Row) -> &TableRow {
        row.table().expect("a table row")
    }

    fn cells(row: &Row) -> Vec<&str> {
        table(row).cells.iter().map(|c| c.display.as_str()).collect()
    }

    /// Columns get what they want while the table fits; past that a short
    /// column keeps its width, the long ones share the rest down to their
    /// widest words, and below that the grid is its words' width (it
    /// scrolls).
    #[test]
    fn columns_size_to_content_then_share_the_room() {
        let sum = |v: &[f32]| v.iter().sum::<f32>();
        // Fits: each its own width, the table narrower than the room.
        assert_eq!(column_widths(&[80.0, 120.0], &[40.0, 60.0], 600.0), [80.0, 120.0]);
        // A short column beside a long one keeps its width; the long one
        // takes the rest and wraps.
        let w = column_widths(&[90.0, 1400.0], &[50.0, 120.0], 600.0);
        assert_eq!(w[0], 90.0);
        assert!((sum(&w) - 600.0).abs() < 0.01, "{w:?}");
        // Two long ones share by how much more each wants.
        let w = column_widths(&[90.0, 1000.0, 500.0], &[50.0, 100.0, 100.0], 600.0);
        assert_eq!(w[0], 90.0);
        assert!((sum(&w) - 600.0).abs() < 0.01, "{w:?}");
        assert!(w[1] > w[2] && w[2] >= 100.0, "{w:?}");
        // Too many columns: each its widest word, wider than the room.
        let w = column_widths(&[300.0; 10], &[150.0; 10], 600.0);
        assert_eq!(w, [150.0; 10]);
        assert!(sum(&w) > 600.0);
        // A word never holds a column wider than its content.
        assert_eq!(column_widths(&[60.0, 2000.0], &[90.0, 100.0], 300.0)[0], 60.0);
    }

    #[test]
    fn a_table_reads_as_header_delimiter_and_body_rows() {
        let doc = Doc::parse(TABLE);
        let parts: Vec<Option<TablePart>> = doc.rows.iter().map(|r| r.table().map(|t| t.part)).collect();
        assert_eq!(
            parts,
            [
                None,
                Some(TablePart::Header),
                Some(TablePart::Delimiter),
                Some(TablePart::Body),
                Some(TablePart::Body),
                None
            ]
        );
        assert_eq!(cells(&doc.rows[1]), ["Element", "Shelbi"]);
        assert!(table(&doc.rows[2]).cells.is_empty());
        // Inline Markdown in cells: bold, code, a `<br>` as a line break.
        assert_eq!(cells(&doc.rows[3]), ["Use case", "Shipping code"]);
        assert!(table(&doc.rows[3]).cells[0].style_at(0).bold);
        assert!(table(&doc.rows[3]).cells[1].style_at("Shipping ".len()).code);
        assert_eq!(cells(&doc.rows[4]), ["Tool", "Tabs\none each"]);
        // One block, one set of alignments on every line.
        let block = doc.rows[1].block;
        assert!(block.is_some());
        for r in &doc.rows[1..5] {
            assert_eq!(r.block, block);
            assert_eq!(table(r).aligns, [Align::Left, Align::Right]);
        }
        // A row's own display is its source line, for editing it as text.
        assert_eq!(doc.rows[2].display, "| :--- | ---: |");
    }

    #[test]
    fn alignments_come_from_the_delimiter_line() {
        let doc = Doc::parse("a | b | c | d\n--- | :-- | :-: | --:");
        assert_eq!(
            table(&doc.rows[0]).aligns,
            [Align::None, Align::Left, Align::Center, Align::Right]
        );
    }

    #[test]
    fn outer_pipes_are_optional() {
        for src in [
            "| a | b |\n| - | - |\n| 1 | 2 |",
            "a | b\n- | -\n1 | 2",
            "| a | b\n|---|---\n| 1 | 2",
            "a | b |\n---|---|\n1 | 2 |",
        ] {
            let doc = Doc::parse(src);
            assert_eq!(doc.rows.len(), 3, "{src:?}");
            assert_eq!(cells(&doc.rows[0]), ["a", "b"], "{src:?}");
            assert_eq!(cells(&doc.rows[2]), ["1", "2"], "{src:?}");
        }
        // A one-column table needs its pipes.
        let doc = Doc::parse("| a |\n| --- |\n| 1 |");
        assert_eq!(cells(&doc.rows[2]), ["1"]);
    }

    #[test]
    fn escaped_pipes_stay_in_the_cell() {
        let src = "| a | b |\n|---|---|\n| x \\| y | z |";
        let doc = Doc::parse(src);
        assert_eq!(cells(&doc.rows[2]), ["x | y", "z"]);
        let cell = &table(&doc.rows[2]).cells[0];
        assert!(cell.marks.iter().any(|m| m.kind == MarkKind::Escape));
        // The cell maps back to its source bytes.
        assert_eq!(&src[cell.lines.clone()], "x \\| y");
        assert_eq!(&src[cell.source_of(2)..cell.source_of(3)], "\\|");
    }

    #[test]
    fn short_rows_get_empty_cells_and_long_rows_lose_the_rest() {
        let src = "| a | b | c |\n|---|---|---|\n| 1 |\n| 1 | 2 | 3 | 4 |\nloose";
        let doc = Doc::parse(src);
        assert_eq!(cells(&doc.rows[2]), ["1", "", ""]);
        // An empty cell sits at the line's end, after the last one written.
        let empty = &table(&doc.rows[2]).cells[1];
        assert_eq!(empty.source_of(0), src.find("| 1 |").unwrap() + "| 1".len());
        assert_eq!(cells(&doc.rows[3]), ["1", "2", "3"]);
        // A line with no pipes under a table is a one-cell body row.
        assert_eq!(cells(&doc.rows[4]), ["loose", "", ""]);
    }

    #[test]
    fn a_table_ends_at_a_blank_line_or_another_block() {
        let kinds = |src: &str| -> Vec<bool> { Doc::parse(src).rows.iter().map(|r| r.table().is_some()).collect() };
        assert_eq!(kinds("a | b\n--|--\n1 | 2\n\nafter"), [true, true, true, false]);
        assert_eq!(kinds("a | b\n--|--\n# Heading"), [true, true, false]);
        assert_eq!(kinds("a | b\n--|--\n> quote"), [true, true, false]);
        assert_eq!(kinds("a | b\n--|--\n- item"), [true, true, false]);
        assert_eq!(kinds("a | b\n--|--\n```\ncode\n```"), [true, true, false, false, false]);
        assert_eq!(kinds("a | b\n--|--\n***"), [true, true, false]);
        // It can interrupt a paragraph: the line above stays its own.
        let doc = Doc::parse("text\na | b\n--|--");
        assert_eq!(doc.rows[0].kind, RowKind::Paragraph);
        assert_eq!(doc.rows[0].display, "text");
        assert!(doc.rows[1].table().is_some());
    }

    #[test]
    fn pipe_text_that_isnt_a_table_stays_what_it_was() {
        // No delimiter line: prose, or the source of a table being written.
        let doc = Doc::parse("use a | b here\nand c | d");
        assert_eq!(doc.rows.len(), 1);
        assert_eq!(doc.rows[0].kind, RowKind::Paragraph);
        let doc = Doc::parse("| a | b |\n| 1 | 2 |");
        assert!(doc.rows.iter().all(|r| r.kind == RowKind::Raw));
        // Cell counts differ.
        let doc = Doc::parse("| a | b |\n|---|\n");
        assert!(doc.rows.iter().all(|r| r.table().is_none()));
        // Not a delimiter: no dashes, other characters, no pipe.
        for src in ["a | b\n| : | : |", "a | b\n|-x-|---|", "a\n---", "a | b\n--- ---"] {
            let doc = Doc::parse(src);
            assert!(doc.rows.iter().all(|r| r.table().is_none()), "{src:?}");
        }
        // A setext heading still is one.
        let doc = Doc::parse("Title\n---");
        assert_eq!(doc.rows[0].kind, RowKind::Heading(2));
        // In a code block, a table is code.
        let doc = Doc::parse("```\na | b\n--|--\n```");
        assert!(doc.rows.iter().all(|r| r.table().is_none()));
        // Indented four: code.
        let doc = Doc::parse("    a | b\n    --|--");
        assert!(doc.rows.iter().all(|r| r.kind == RowKind::Code));
    }

    #[test]
    fn a_table_draws_as_a_grid_unless_the_selection_is_in_it() {
        let doc = Doc::parse(TABLE);
        let all = [false, true, true, true, true, false];
        assert_eq!(doc.grid_rows(None), all);
        assert_eq!(doc.grid_rows(Some(0..0)), all);
        let after = TABLE.find("After").unwrap();
        assert_eq!(doc.grid_rows(Some(after..after)), all);
        // In a cell, at the table's first byte, at its last line's end, or
        // a selection running in from outside: the source shows.
        let none = [false; 6];
        let cell = TABLE.find("Tool").unwrap();
        assert_eq!(doc.grid_rows(Some(cell..cell)), none);
        let start = TABLE.find("| Element").unwrap();
        assert_eq!(doc.grid_rows(Some(start..start)), none);
        let end = doc.rows[4].lines.end;
        assert_eq!(doc.grid_rows(Some(end..end)), none);
        assert_eq!(doc.grid_rows(Some(0..cell)), none);
        // The grid leaves the delimiter line out; the source keeps it.
        assert_eq!(doc.hidden_rows(None), [false, false, true, false, false, false]);
        assert_eq!(doc.hidden_rows(Some(cell..cell)), none);
    }

    #[test]
    fn two_tables_show_their_source_one_at_a_time() {
        let src = "a | b\n--|--\n1 | 2\n\nc | d\n--|--\n3 | 4";
        let doc = Doc::parse(src);
        assert_eq!(doc.tables(), [0..=2, 3..=5]);
        let at = src.find('3').unwrap();
        assert_eq!(doc.grid_rows(Some(at..at)), [true, true, true, false, false, false]);
    }

    #[test]
    fn drawing_and_editing_elsewhere_never_touches_the_table() {
        let mut e = Editor::markdown(TABLE);
        for at in [0, TABLE.find("Tool").unwrap(), TABLE.len()] {
            e.move_to(at, false);
            let _ = e.doc().grid_rows(Some(e.selection()));
            let _ = e.doc().hidden_rows(Some(e.selection()));
            assert_eq!(e.text(), TABLE);
        }
        // Typing in the paragraph under it leaves its bytes as they were.
        e.move_to(TABLE.len(), false);
        e.insert(" More.");
        assert!(e.text().starts_with(&TABLE[..TABLE.find("\n\nAfter").unwrap()]));
        // Typing in a cell's source edits that cell alone.
        let mut e = Editor::markdown(TABLE);
        let at = TABLE.find("Tool").unwrap() + "Tool".len();
        e.move_to(at, false);
        e.insert("s");
        let doc = e.doc();
        assert_eq!(cells(&doc.rows[4]), ["Tools", "Tabs\none each"]);
    }
}
