//! Editing a table in its grid: what each edit does to the source, and
//! where the caret goes.

use super::*;

const T: &str = "Before.\n\n| Name | Status |\n| :--- | ---: |\n| **One** | a \\| b |\n| Two | `x` |\n\nAfter.";

/// An editor on `text` with the caret at the end of the first `at`.
fn after(text: &str, at: &str) -> Editor {
    let mut e = Editor::markdown(text);
    let p = text.find(at).unwrap_or_else(|| panic!("no {at:?}")) + at.len();
    e.move_to(p, false);
    e
}

fn typed(e: &mut Editor, text: &str) {
    for c in text.chars() {
        e.insert(&c.to_string());
    }
}

/// Every table's cells as they show, a row at a time.
fn cells(e: &Editor) -> Vec<Vec<String>> {
    let rows = e.doc().rows.iter().filter_map(|r| r.table());
    rows.filter(|t| t.part != TablePart::Delimiter)
        .map(|t| t.cells.iter().map(|c| c.display.clone()).collect())
        .collect()
}

fn at(e: &Editor) -> Option<(usize, usize)> {
    e.cell().map(|c| (c.row, c.col))
}

/// The text the caret is in, the caret a `|`.
fn caret(e: &Editor) -> String {
    let cell = e.doc().cell(e.cell().expect("in a cell")).unwrap();
    let mut s = cell.display.clone();
    s.insert(cell.display_of(e.head()), '|');
    s
}

/// Whether the caret's table draws as a grid.
fn grid(e: &Editor) -> bool {
    e.doc().grid_rows(e.revealing())[e.caret_row()]
}

// ---- in a cell -------------------------------------------------------------------

#[test]
fn a_cell_is_edited_in_the_grid_and_nothing_else_changes() {
    for (word, row, col) in [("Name", 1, 0), ("Status", 1, 1), ("One", 3, 0), ("Two", 4, 0)] {
        let mut e = after(T, word);
        assert_eq!(at(&e), Some((row, col)), "{word}");
        assert!(grid(&e));
        typed(&mut e, " more");
        assert_eq!(e.text(), T.replacen(word, &format!("{word} more"), 1));
        assert!(grid(&e), "still a grid");
        assert!(e.undo());
        assert_eq!(e.text(), T);
        assert!(grid(&e));
        assert!(!e.can_undo(), "one step for {word}");
        assert!(e.redo());
        assert_eq!(e.text(), T.replacen(word, &format!("{word} more"), 1));
        assert!(grid(&e));
    }
}

#[test]
fn a_space_typed_at_a_cells_end_shows_and_the_word_after_it_follows() {
    let mut e = after(T, "Two");
    typed(&mut e, " ");
    assert_eq!(caret(&e), "Two |");
    typed(&mut e, " ");
    assert_eq!(caret(&e), "Two  |");
    e.backspace(false);
    assert_eq!(caret(&e), "Two |");
    typed(&mut e, "x");
    assert_eq!(caret(&e), "Two x|");
    assert_eq!(e.text(), T.replace("| Two |", "| Two x |"));
    // Left behind, the space is padding.
    typed(&mut e, " ");
    e.step_cell(false);
    assert_eq!(cells(&e)[2][0], "Two x");
}

#[test]
fn a_pipe_is_escaped_and_a_line_break_is_a_br() {
    let mut e = after(T, "Two");
    typed(&mut e, "|x");
    assert_eq!(e.text(), T.replace("Two", "Two\\|x"));
    assert_eq!(caret(&e), "Two|x|");
    // One already escaped isn't twice; a backslash before the typed pipe is
    // its escape.
    typed(&mut e, "\\");
    typed(&mut e, "|");
    assert_eq!(cells(&e)[2], ["Two|x|", "x"]);
    e.line_break();
    typed(&mut e, "y");
    assert_eq!(cells(&e)[2], ["Two|x|\ny", "x"]);
    assert!(e.text().contains("| Two\\|x\\|<br>y |"), "{}", e.text());
    // Backspace takes the pipe and its escape.
    let mut e = after(T, "a \\|");
    e.backspace(false);
    assert_eq!(e.text(), T.replace("a \\| b", "a  b"));
    // What's pasted stays one cell.
    let mut e = after(T, "Two");
    e.insert(" a|b\nc\\|d\n");
    assert_eq!(e.text(), T.replace("Two", "Two a\\|b<br>c\\|d"));
    assert_eq!(cells(&e).len(), 3);
    assert_eq!(cells(&e)[2][0], "Two a|b\nc|d");
}

#[test]
fn a_pipe_in_code_is_a_pipe() {
    let mut e = after(T, "`x");
    typed(&mut e, "|y");
    assert_eq!(e.text(), T.replace("`x`", "`x\\|y`"));
    assert_eq!(cells(&e)[2][1], "x|y");
    e.backspace(false);
    e.backspace(false);
    assert_eq!(e.text(), T);
}

#[test]
fn deleting_cant_free_a_pipe_or_eat_the_cells_edge() {
    // The text between a backslash and a pipe goes: the pipe stays text.
    let mut e = after("| a |\n| - |\n| \\xy\\|z |", "xy");
    e.backspace(false);
    e.backspace(false);
    assert_eq!(cells(&e)[1].len(), 1);
    assert!(cells(&e)[1][0].ends_with("|z"), "{:?}", e.text());
    // A backslash typed against the closing pipe.
    let mut e = after("|a|b|\n|-|-|\n|c|d|", "c");
    typed(&mut e, "\\");
    assert_eq!(e.text(), "|a|b|\n|-|-|\n|c\\ |d|");
    assert_eq!(cells(&e)[1], ["c\\", "d"]);
    // At its edges Backspace and Delete do nothing.
    let mut e = Editor::markdown(T);
    e.move_to(T.find("Two").unwrap(), false);
    e.backspace(false);
    e.backspace(true);
    e.delete_back_to(e.head());
    let mut f = after(T, "Two");
    f.delete(false);
    f.delete(true);
    assert_eq!((e.text(), f.text()), (T, T));
    // All of its text goes and the cell stays.
    e.select_all();
    e.delete_selection();
    assert_eq!(e.text(), T.replace("| Two |", "|  |"));
    typed(&mut e, "new");
    assert_eq!(e.text(), T.replace("| Two |", "| new |"));
}

#[test]
fn formatting_works_on_a_cells_text() {
    let mut e = after(T, "Two");
    e.select_all();
    assert_eq!(e.selected_markdown(), "Two");
    e.toggle_mark(MarkKind::Bold);
    assert_eq!(e.text(), T.replace("Two", "**Two**"));
    assert!(e.style_at_caret().bold);
    e.toggle_mark(MarkKind::Bold);
    assert_eq!(e.text(), T);
    e.toggle_mark(MarkKind::Code);
    assert_eq!(e.text(), T.replace("Two", "`Two`"));
    // (Undone, its text is selected again.)
    e.undo();
    assert_eq!(e.selected_markdown(), "Two");
    assert!(e.set_link("https://x.dev/a|b"));
    assert_eq!(e.text(), T.replace("Two", "[Two](https://x.dev/a\\|b)"));
    assert!(e.link_target().is_some_and(|t| t.existing));
    assert!(e.link_at(e.text().find("Two").unwrap()).is_some());
    // With nothing selected, what's typed next.
    let mut e = after("| a |\n| - |\n|  |", "\n| ");
    e.toggle_mark(MarkKind::Bold);
    let mut e = {
        e.step_cell(false);
        e
    };
    e.toggle_mark(MarkKind::Bold);
    typed(&mut e, "hi");
    assert_eq!(e.text(), "| a |\n| - |\n| **hi** |");
    // A cell holds no blocks.
    e.set_block(BlockKind::Heading(1));
    e.set_block(BlockKind::Code);
    assert_eq!(e.text(), "| a |\n| - |\n| **hi** |");
}

#[test]
fn an_input_methods_text_stays_in_the_cell() {
    let mut e = after(T, "Two");
    e.set_marked(None, "´", None);
    assert!(e.is_composing() && grid(&e));
    e.commit(None, "é|");
    assert_eq!(e.text(), T.replace("Two", "Twoé\\|"));
    assert!(e.undo());
    assert_eq!(e.text(), T);
    // The platform naming what to replace, in the cell and past it.
    let at = T.find("Two").unwrap();
    e.commit(Some(at..at + 3), "Six|");
    assert_eq!(e.text(), T.replace("Two", "Six\\|"));
    e.undo();
    e.move_to(at + 3, false);
    e.commit(Some(0..T.len()), "!");
    assert_eq!(e.text(), T.replace("Two", "Two!"));
}

// ---- moving ------------------------------------------------------------------------

#[test]
fn tab_goes_cell_to_cell_with_its_text_selected() {
    let mut e = after(T, "Name");
    let mut seen = vec![];
    for _ in 0..7 {
        seen.push(at(&e).unwrap());
        assert!(e.step_cell(false));
        assert!(grid(&e));
    }
    assert_eq!(seen, [(1, 0), (1, 1), (3, 0), (3, 1), (4, 0), (4, 1), (4, 1)]);
    assert_eq!(&e.text()[e.selection()], "`x`");
    for want in [(4, 0), (3, 1), (3, 0), (1, 1), (1, 0), (1, 0)] {
        assert!(e.step_cell(true));
        assert_eq!(at(&e), Some(want));
    }
    // Enter leaves the table, the selected cell as it was.
    assert!(e.enter());
    assert!(cells(&e)[0][0] == "Name" && !e.in_table());
}

#[test]
fn the_arrows_go_through_the_cells_and_out() {
    let mut e = Editor::markdown(T);
    e.move_to("Before.".len(), false);
    e.move_right(false, false);
    assert_eq!((at(&e), caret(&e)), (Some((1, 0)), "|Name".into()));
    e.move_right(true, false);
    e.move_right(false, false);
    assert_eq!((at(&e), caret(&e)), (Some((1, 1)), "|Status".into()));
    e.move_right(true, false);
    e.move_right(false, false);
    assert_eq!((at(&e), caret(&e)), (Some((3, 0)), "|One".into()), "past the delimiter line");
    e.move_left(false, false);
    assert_eq!(caret(&e), "Status|");
    // Out at both ends.
    e.move_to(T.find("After").unwrap(), false);
    e.move_left(false, false);
    assert_eq!((at(&e), caret(&e)), (Some((4, 1)), "x|".into()));
    e.move_right(false, false);
    assert_eq!(e.head(), T.find("After").unwrap());
    e.move_to(T.find("Name").unwrap(), false);
    e.move_left(false, false);
    assert_eq!(e.head(), "Before.".len());
    assert_eq!(e.text(), T);
}

#[test]
fn a_selection_made_in_a_cell_stays_in_it() {
    let mut e = after(T, "Two");
    for _ in 0..9 {
        e.move_left(false, true);
    }
    assert_eq!(&e.text()[e.selection()], "Two");
    e.move_to(T.len(), true);
    assert!(grid(&e) && e.selection().end <= T.find("Two").unwrap() + 3);
    // Select All: the cell, then everything, whose tables show as source.
    let mut e = after(T, "Two");
    e.select_all();
    assert_eq!(&e.text()[e.selection()], "Two");
    e.select_all();
    assert_eq!(e.selection(), 0..T.len());
    assert!(!grid(&e));
    e.delete_selection();
    assert_eq!(e.text(), "");
    // A double and a triple click.
    let mut e = Editor::markdown("| one two |\n| - |");
    e.select_word(3);
    assert_eq!(&e.text()[e.selection()], "one");
    e.select_row(3);
    assert_eq!(&e.text()[e.selection()], "one two");
}

#[test]
fn text_beside_a_table_is_never_joined_to_it() {
    let mut e = Editor::markdown(T);
    e.move_to(T.find("After").unwrap(), false);
    e.backspace(false);
    assert_eq!((e.text(), at(&e)), (T, Some((4, 1))));
    e.move_to("Before.".len(), false);
    e.delete(false);
    assert_eq!(e.text(), T);
    // An empty paragraph beside one goes, the caret into the table.
    let mut e = after(T, "`x`");
    e.enter();
    e.backspace(false);
    assert_eq!((e.text(), at(&e)), (T, Some((4, 1))));
    assert!(grid(&e));
    let mut e = Editor::markdown("| a |\n| - |");
    assert_eq!(at(&e), Some((0, 0)), "a table first in a document");
    e.enter();
    e.backspace(false);
    assert_eq!(at(&e), Some((0, 0)));
    let mut e = Editor::markdown("\n\n| a |\n| - |");
    e.move_to(0, false);
    e.delete(false);
    assert_eq!((e.text(), at(&e)), ("| a |\n| - |", Some((0, 0))));
}

// ---- rows and columns -----------------------------------------------------------------

#[test]
fn rows_go_in_and_out_round_the_cell() {
    let mut e = after(T, "One");
    assert!(e.edit_table(TableEdit::RowAbove));
    assert_eq!(e.text(), T.replace("| **One**", "|  |  |\n| **One**"));
    assert_eq!(at(&e), Some((3, 0)));
    typed(&mut e, "new");
    assert_eq!(cells(&e)[1], ["new", ""]);
    let mut e = after(T, "`x`");
    assert!(e.edit_table(TableEdit::RowBelow));
    assert_eq!(e.text(), T.replace("`x` |", "`x` |\n|  |  |"));
    assert_eq!(at(&e), Some((5, 1)));
    // The header is the first row and stays: a row goes in under it.
    let mut e = after(T, "Status");
    assert!(!e.edit_table(TableEdit::RowAbove));
    assert!(!e.edit_table(TableEdit::DeleteRow));
    assert_eq!(e.text(), T);
    assert!(e.edit_table(TableEdit::RowBelow));
    assert_eq!(e.text(), T.replace("---: |\n", "---: |\n|  |  |\n"));
    assert_eq!(at(&e), Some((3, 1)));
    // Delete: the caret on the row that took its place, or the last.
    let mut e = after(T, "One");
    assert!(e.edit_table(TableEdit::DeleteRow));
    assert_eq!(e.text(), T.replace("| **One** | a \\| b |\n", ""));
    assert_eq!(caret(&e), "Two|");
    assert!(e.edit_table(TableEdit::DeleteRow));
    assert_eq!(e.text(), "Before.\n\n| Name | Status |\n| :--- | ---: |\n\nAfter.");
    assert_eq!(caret(&e), "Name|", "a header alone is still a table");
    assert!(!e.can_edit_table(TableEdit::DeleteRow));
}

#[test]
fn columns_go_in_and_out_round_the_cell() {
    let mut e = after(T, "a \\|");
    assert!(e.edit_table(TableEdit::ColumnLeft));
    assert_eq!(
        e.text(),
        "Before.\n\n| Name |  | Status |\n| :--- | --- | ---: |\n| **One** |  | a \\| b |\n| Two |  | `x` |\n\nAfter."
    );
    assert_eq!(at(&e), Some((3, 1)));
    let aligns = e.doc().rows[1].table().unwrap().aligns.clone();
    assert_eq!(aligns, [Align::Left, Align::None, Align::Right]);
    assert!(e.edit_table(TableEdit::DeleteColumn));
    assert_eq!(e.text(), T);
    assert_eq!(at(&e), Some((3, 1)));
    assert!(e.edit_table(TableEdit::ColumnRight));
    assert_eq!(at(&e), Some((3, 2)));
    assert_eq!(cells(&e), [["Name", "Status", ""], ["One", "a | b", ""], ["Two", "x", ""]]);
    let mut e = after(T, "One");
    assert!(e.edit_table(TableEdit::DeleteColumn));
    assert_eq!(e.text(), "Before.\n\n| Status |\n| ---: |\n| a \\| b |\n| `x` |\n\nAfter.");
    // The last column stays.
    assert!(!e.can_edit_table(TableEdit::DeleteColumn));
    assert!(!e.edit_table(TableEdit::DeleteColumn));
}

#[test]
fn each_row_and_column_edit_is_one_undo_step() {
    use TableEdit::*;
    for edit in [RowAbove, RowBelow, DeleteRow, ColumnLeft, ColumnRight, DeleteColumn] {
        let mut e = after(T, "Two");
        assert!(e.edit_table(edit), "{edit:?}");
        let (text, cell) = (e.text().to_string(), at(&e));
        typed(&mut e, "z");
        assert!(e.undo());
        assert_eq!((e.text(), at(&e)), (text.as_str(), cell), "{edit:?}");
        assert!(e.undo());
        assert_eq!((e.text(), at(&e), caret(&e).as_str()), (T, Some((4, 0)), "Two|"), "{edit:?}");
        assert!(!e.can_undo());
        assert!(e.redo());
        assert_eq!((e.text(), at(&e)), (text.as_str(), cell), "{edit:?}");
        assert!(grid(&e));
    }
}

#[test]
fn header_only_and_single_column_tables_stay_tables() {
    use TableEdit::*;
    for src in ["| a |\n| --- |", "|a|\n|-|", "a |\n|---", "| a |\n| --- |\n| b |"] {
        for edit in [RowAbove, RowBelow, DeleteRow, ColumnLeft, ColumnRight, DeleteColumn] {
            for from in 0..2 {
                let mut e = Editor::markdown(src);
                if from == 1 {
                    e.move_to(src.len(), false);
                }
                e.edit_table(edit);
                let doc = e.doc();
                assert!(doc.rows.iter().all(|r| r.table().is_some()), "{src:?} {edit:?}: {:?}", e.text());
                assert_eq!(doc.tables().len(), 1);
                // Emptied, it's still one.
                if e.cell().is_some_and(|c| !e.doc().cell(c).unwrap().display.is_empty()) {
                    e.select_all();
                    e.delete_selection();
                }
                assert!(e.doc().rows.iter().all(|r| r.table().is_some()), "{src:?} {edit:?}: {:?}", e.text());
            }
        }
    }
}

#[test]
fn a_line_without_its_pipes_gets_them_when_a_cell_of_it_is_edited() {
    let src = "a | b\n--|--\nc | d\nloose";
    // Its text could read as another block's, or empty as a missing column.
    let mut e = Editor::markdown(src);
    e.move_to(src.find("c |").unwrap(), false);
    e.insert("- ");
    assert_eq!(e.text(), "a | b\n--|--\n| - c | d |\nloose");
    assert_eq!(caret(&e), "- |c");
    assert!(e.undo());
    assert_eq!((e.text(), e.can_undo()), (src, false), "one step");
    e.move_to(0, false);
    e.select_all();
    e.delete_selection();
    assert_eq!(cells(&e)[0], ["", "b"]);
    e.undo();
    e.move_to(src.find(" b").unwrap() + 1, false);
    e.select_all();
    e.delete_selection();
    assert_eq!(cells(&e)[0], ["a", ""]);
    e.undo();
    e.edit_table(TableEdit::ColumnLeft);
    assert_eq!(cells(&e), [["a", "", "b"], ["c", "", "d"], ["loose", "", ""]]);
}

#[test]
fn a_cell_its_line_leaves_out_is_written_when_it_is_typed_in() {
    let src = "| a | b | c |\n|---|---|---|\n| 1 |\n| 1 | 2 | 3 | 4 |";
    let mut e = after(src, "\n| 1");
    assert!(e.step_cell(false) && e.step_cell(false));
    assert_eq!(at(&e), Some((2, 2)));
    assert_eq!(e.text(), src, "going there writes nothing");
    typed(&mut e, "x y");
    assert_eq!(e.text(), src.replace("| 1 |\n", "| 1 |  | x y |\n"));
    assert_eq!((at(&e), caret(&e)), (Some((2, 2)), "x y|".into()));
    let typed_in = e.text().to_string();
    e.undo();
    assert_eq!((e.text(), at(&e)), (src, Some((2, 0))), "one step");
    e.redo();
    assert_eq!((e.text(), caret(&e)), (typed_in.as_str(), "x y|".into()));
    e.undo();
    // A click in one.
    let to = CellAt { row: 2, col: 1 };
    e.place(e.doc().cell(to).unwrap().source_of(0), Some(to), false);
    assert_eq!(at(&e), Some((2, 1)));
    e.backspace(false);
    assert_eq!(e.text(), src, "nothing before it to delete");
    e.move_right(false, false);
    assert_eq!(at(&e), Some((2, 2)));
    e.move_left(false, false);
    e.move_left(false, false);
    assert_eq!((at(&e), caret(&e)), (Some((2, 0)), "1|".into()));
    // Cells past the header's are kept, and stay past it.
    e.move_to(src.find("2 |").unwrap(), false);
    e.edit_table(TableEdit::DeleteColumn);
    assert!(e.text().ends_with("| 1 | 3 | 4 |"), "{}", e.text());
    assert_eq!(cells(&e)[2], ["1", "3"]);
}

#[test]
fn other_tables_and_the_text_round_them_keep_their_bytes() {
    use TableEdit::*;
    let one = "|x|  y|\n|:-:|---|\n|1|2|";
    let two = "a | b\n--|--\n1 | 2";
    let src = format!("# T\n\n{one}\n\n- item\n\n{two}\n\n```\n| c | d |\n```\n");
    for edit in [RowBelow, ColumnLeft, ColumnRight, DeleteColumn] {
        let mut e = Editor::markdown(&src);
        e.move_to(src.find("|1").unwrap() + 1, false);
        assert!(e.edit_table(edit));
        typed(&mut e, "|");
        let (before, rest) = (e.text().starts_with("# T\n\n"), src.split_once("\n\n- item").unwrap().1);
        assert!(before && e.text().ends_with(&format!("\n\n- item{rest}")), "{edit:?}: {}", e.text());
        assert_eq!(e.doc().tables().len(), 2);
    }
    // Windows line ends stay whole.
    let mut e = Editor::markdown("| a |\r\n| - |\r\n| b |\r\n");
    e.edit_table(RowBelow);
    e.edit_table(ColumnRight);
    assert_eq!(e.text(), "| a |  |\r\n| - | --- |\r\n|  |  |\r\n| b |  |\r\n");
}

// ---- the source ---------------------------------------------------------------------------

#[test]
fn a_table_shows_its_source_on_request_until_the_caret_leaves() {
    let mut e = after(T, "One");
    assert!(e.show_table_source());
    assert!(!grid(&e) && e.cell().is_none() && e.in_table_source());
    // Edited as text: an alignment, a pipe that is one.
    e.move_to(T.find("---:").unwrap(), false);
    typed(&mut e, ":");
    assert!(!grid(&e));
    assert_eq!(e.doc().rows[1].table().unwrap().aligns, [Align::Left, Align::Center]);
    assert!(e.undo());
    assert!(!grid(&e), "an undo stays in it");
    e.move_to(0, false);
    assert!(!e.in_table_source());
    e.move_to(T.find("One").unwrap(), false);
    assert!(grid(&e));
    e.show_table_source();
    assert!(e.show_table_grid());
    assert!(grid(&e) && at(&e) == Some((3, 0)));
    assert_eq!(e.text(), T);
}

#[test]
fn a_table_typed_out_by_hand_isnt_a_grid_until_the_caret_leaves_it() {
    let mut e = Editor::markdown("");
    typed(&mut e, "| a | b |");
    e.enter();
    typed(&mut e, "| - | - |");
    assert_eq!(e.text(), "| a | b |\n| - | - |");
    assert!(e.in_table() && !grid(&e));
    e.enter();
    assert!(!e.in_table());
    e.backspace(false);
    assert!(grid(&e));
    // `|2x2| ` and a pasted table are one at once.
    let mut e = Editor::markdown("");
    typed(&mut e, "|2x2| ");
    assert!(grid(&e) && at(&e) == Some((0, 0)));
    typed(&mut e, "Name");
    assert_eq!(e.text(), "| Name |  |\n| --- | --- |\n|  |  |");
    let mut e = Editor::markdown("");
    e.insert("| a |\n| - |\n| b |");
    assert_eq!((grid(&e), caret(&e)), (true, "b|".into()));
}

#[test]
fn a_change_from_elsewhere_keeps_the_caret_in_its_cell() {
    let mut e = after(T, "Two");
    typed(&mut e, "!");
    let theirs = e.text().replace("Before.", "Before, longer.\n\nAnd more.");
    assert!(e.replace_from_outside(&theirs));
    assert_eq!(caret(&e), "Two!|");
    e.undo();
    assert_eq!(e.text(), theirs.replace("Two!", "Two"));
}
