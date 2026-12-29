//! The controls of the table cell being edited, on a bar under its table:
//!
//! ```text
//! ┌──────────┬──────────┐
//! │ Name     │ Status   │
//! ├──────────┼──────────┤
//! │ [cell]   │ Ready    │
//! └──────────┴──────────┘
//! ┌───────────────────────────────────────────────────────────────────┐
//! │ Row  Above  Below  Delete │ Column  Left  Right  Delete │ Markdown │
//! └───────────────────────────────────────────────────────────────────┘
//! ```
//!
//! The pointer over a row's (a column's) controls tints the row (the column)
//! they're about. One that can't be used here (deleting the header, the last
//! column) is dim and says why. A table shown as its Markdown source has the
//! one control that goes back to the grid.

use gpui::{
    anchored, deferred, div, point, prelude::*, px, AnyElement, ClickEvent, Context, FontWeight, MouseButton, Pixels,
    Point, Role, SharedString, Window,
};
use shelbi_app::markdown_edit::{Editor, TableEdit};

use super::layout::{CellLayout, Field};
use super::DocEditor;
use crate::theme::style::{self, Type, Typography};
use crate::theme::Theme;

/// A control: its id, label, what it does, and what it says when it can't.
type Control = (&'static str, &'static str, TableEdit, &'static str, &'static str);

const ROW: [Control; 3] = [
    ("table-row-above", "Above", TableEdit::RowAbove, "Insert row above", "The header is always the first row"),
    ("table-row-below", "Below", TableEdit::RowBelow, "Insert row below", ""),
    ("table-row-delete", "Delete", TableEdit::DeleteRow, "Delete row", "A table keeps its header row"),
];
const COLUMN: [Control; 3] = [
    ("table-column-left", "Left", TableEdit::ColumnLeft, "Insert column left", ""),
    ("table-column-right", "Right", TableEdit::ColumnRight, "Insert column right", ""),
    ("table-column-delete", "Delete", TableEdit::DeleteColumn, "Delete column", "A table keeps at least one column"),
];

/// The bar's height, and the room between it and the table.
const BAR_H: f32 = 30.0;
const BAR_GAP: f32 = 6.0;

impl DocEditor {
    /// The cell being edited, as it was last painted.
    pub(super) fn cell_layout(&self) -> Option<&CellLayout> {
        self.painted.as_ref()?.layout.cell(self.model.cell()?)
    }

    /// Where the bar goes, in window coordinates: under the table, or at the
    /// bottom of what shows of the document when the table runs on past it,
    /// and clear of the cell being edited. `None` when there's no table being
    /// edited in view.
    fn table_bar_point(&self, focused: bool) -> Option<Point<Pixels>> {
        if self.field != Field::Body || !focused || self.dragging || self.link.is_some() {
            return None;
        }
        let p = self.painted.as_ref()?;
        let view = self.scroll.as_ref().map(|s| s.bounds()).filter(|b| b.size.height > px(0.0));
        let view = view.unwrap_or(p.bounds);
        let (left, bottom, cell) = if let Some(at) = self.model.cell() {
            let (t, c) = (p.layout.table_of(at.row)?, p.layout.cell(at)?);
            (t.bounds.left(), t.bounds.bottom(), c.cell)
        } else if self.model.in_table_source() {
            let doc = self.model.doc();
            let rows = doc.tables().into_iter().find(|t| t.contains(&self.model.caret_row()))?;
            let last = p.layout.rows.get(*rows.end())?;
            let caret = p.layout.caret_at(doc, self.model.head(), None);
            (px(0.0), last.top + last.line_height + px(BAR_GAP), caret)
        } else {
            return None;
        };
        let (cell_top, cell_bottom) = (p.bounds.top() + cell.top(), p.bounds.top() + cell.bottom());
        if cell_bottom <= view.top() || cell_top >= view.bottom() {
            return None;
        }
        let (h, gap) = (px(BAR_H), px(BAR_GAP));
        let mut y = (p.bounds.top() + bottom + gap).min(view.bottom() - h - gap);
        if y < cell_bottom + gap {
            y = cell_bottom + gap;
            if y + h > view.bottom() {
                y = cell_top - h - gap;
            }
        }
        Some(point(p.bounds.left() + left, y))
    }

    /// The bar was drawn by where the table was in the last frame: draw it
    /// again if this one moved it.
    pub(super) fn settle_table_bar(&mut self, window: &Window, cx: &mut Context<Self>) {
        let at = self.table_bar_point(self.focus.is_focused(window));
        if at != self.table_bar_at {
            let editor = cx.entity().downgrade();
            cx.defer(move |cx| {
                editor.update(cx, |_, cx| cx.notify()).ok();
            });
        }
    }

    /// Scroll the table of the cell being edited sideways so the cell shows
    /// in its box (its caret, for a cell wider than that).
    pub(super) fn reveal_cell(&mut self, cx: &mut Context<Self>) {
        let (Some(p), Some(at)) = (&self.painted, self.model.cell()) else {
            return;
        };
        let (Some(t), Some(c)) = (p.layout.table_of(at.row), p.layout.cell(at)) else {
            return;
        };
        let (mut left, mut right) = (c.cell.left(), c.cell.right());
        if right - left > t.bounds.size.width {
            let caret = p.layout.caret_at(self.model.doc(), self.model.head(), Some(at));
            (left, right) = (caret.left() - px(8.0), caret.right() + px(8.0));
        }
        let by = if left < t.bounds.left() {
            t.bounds.left() - left
        } else if right > t.bounds.right() {
            t.bounds.right() - right
        } else {
            return;
        };
        let (block, max) = (t.block, t.max_scroll);
        let editor = cx.entity().downgrade();
        // (After the paint this is part of, which wouldn't draw it.)
        cx.defer(move |cx| {
            editor.update(cx, |e, cx| e.scroll_table(block, by, max, cx)).ok();
        });
    }

    /// The controls of the table being edited.
    pub(super) fn table_bar(
        &mut self,
        focused: bool,
        theme: &Theme,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        self.table_bar_at = self.table_bar_point(focused);
        let Some(at) = self.table_bar_at else {
            self.table_hint = None;
            return None;
        };
        let bar = div()
            .id("table-bar")
            .debug_selector(|| "table-bar".into())
            .role(Role::Toolbar)
            .aria_label("Table")
            .occlude()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(1.0))
            .h(px(BAR_H))
            .px(px(3.0))
            .border_1()
            .border_color(theme.divider)
            .on_mouse_down(MouseButton::Left, |_, window, cx| {
                window.prevent_default();
                cx.stop_propagation();
            });
        let rule = || div().w(px(1.0)).h(px(16.0)).mx(px(4.0)).bg(theme.divider);
        let bar = if self.model.in_table_source() {
            bar.child(self.table_button("table-grid", "Edit as table", "Edit the table in its grid", theme, cx, |e| {
                e.show_table_grid();
            }))
        } else {
            bar.child(self.table_group("Row", &ROW, theme, cx))
                .child(rule())
                .child(self.table_group("Column", &COLUMN, theme, cx))
                .child(rule())
                .child(self.table_button("table-markdown", "Markdown", "Edit the table as Markdown", theme, cx, |e| {
                    e.show_table_source();
                }))
        };
        let bar = style::popover(bar, theme);
        Some(
            deferred(anchored().position(at).snap_to_window().child(bar))
                .with_priority(1)
                .into_any_element(),
        )
    }

    /// "Row" or "Column" and its controls.
    fn table_group(&self, name: &'static str, of: &[Control], theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let column = of[0].2.is_column();
        let controls: Vec<AnyElement> = of
            .iter()
            .map(|&(id, label, edit, tip, why)| {
                if self.model.can_edit_table(edit) {
                    return self.table_button(id, label, tip, theme, cx, move |e| {
                        e.edit_table(edit);
                    });
                }
                shell(id, label, SharedString::from(format!("{tip}: {}", lower_first(why))))
                    .text_color(theme.muted)
                    .opacity(0.5)
                    .into_any_element()
            })
            .collect();
        div()
            .id(name)
            .flex()
            .items_center()
            .gap(px(1.0))
            .on_hover(cx.listener(move |this, over: &bool, _, cx| {
                let hint = if *over { Some(column) } else { this.table_hint.filter(|c| *c != column) };
                if this.table_hint != hint {
                    this.table_hint = hint;
                    cx.notify();
                }
            }))
            .child(
                div()
                    .px(px(6.0))
                    .type_style(Type::Small)
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme.muted)
                    .child(name),
            )
            .children(controls)
            .into_any_element()
    }

    fn table_button(
        &self,
        id: &'static str,
        label: &'static str,
        tip: &'static str,
        theme: &Theme,
        cx: &mut Context<Self>,
        run: impl Fn(&mut Editor) + 'static,
    ) -> AnyElement {
        let hover = theme.background_hover;
        shell(id, label, tip.into())
            .text_color(theme.foreground)
            .cursor_pointer()
            .hover(move |d| d.bg(hover))
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                this.goal_x = None;
                this.edit(cx, &run);
            }))
            .into_any_element()
    }
}

/// A control's box, its label in it, named in full by `tip`.
fn shell(id: &'static str, label: &'static str, tip: SharedString) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .debug_selector(move || id.into())
        .flex()
        .items_center()
        .h(px(22.0))
        .px(px(6.0))
        .rounded(px(5.0))
        .type_style(Type::Small)
        .role(Role::Button)
        .aria_label(tip.clone())
        .tooltip(style::tooltip(tip))
        .child(label)
}

/// `why` as the end of a sentence.
fn lower_first(why: &str) -> String {
    let mut chars = why.chars();
    chars.next().map_or(String::new(), |c| c.to_lowercase().chain(chars).collect())
}
