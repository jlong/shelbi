//! Settings ▸ Issues' Board rules card (`Plans/tracker-matching-rules.md`
//! §4.1), between Connection and Agent rules, over the shared
//! [`BoardRulesList`].
//!
//! ```text
//!  Board rules                          38 issues on the board  [Add rule ▾]
//!  Which open issues are on the board. An issue is on it when an include
//!  rule matches it and no exclude rule does.
//!  ┌──────────────────────────────────────────────────────────────────┐
//!  │ ( ●) My work   New issues ★                                 24  ⋮ │
//!  │      Assignee is me.                                              │
//!  │      New issues get: assigned to you                              │
//!  ├──────────────────────────────────────────────────────────────────┤
//!  │ ( ●) Private   Exclude                                  hides 2  ⋮ │
//!  │      Label has any of private.                                    │
//!  ├──────────────────────────────────────────────────────────────────┤
//!  │ ( ●) Hide spam Exclude                                           ⋮ │
//!  │      ⚠ Ignored: names label `spam`, which doesn't exist.          │
//!  └──────────────────────────────────────────────────────────────────┘
//!  3 issues match more than one rule
//! ```
//!
//! Unlike the rest of the page, the list saves itself: each switch and menu
//! item is written at once (shown before the write lands, put back if it's
//! refused), and the rule builder ([`RuleSheet`]) writes on its own Save.
//! Delete asks first, naming what leaves the board.

use gpui::{
    deferred, div, prelude::*, px, AnyElement, ClickEvent, Context, Entity, Focusable, KeyDownEvent, MouseDownEvent, Role,
    SharedString, Window,
};
use shelbi_app::settings::board_rules::{copy, BoardRulesList, Counts, ListEdit, RuleRow, RulesReply, RulesRequest};

use super::{TrackerEvent, TrackerSection};
use crate::assets::{heroicon, icons};
use crate::elements::controls;
use crate::elements::placed::placed;
use crate::views::rule_sheet::{RuleSheet, SheetEvent};
use crate::views::settings_ui::table::{pill, Pill, Tone};
use crate::views::settings_ui::{self as ui, CalloutTone, DialogFocus};
use crate::theme::style::{self, ButtonContent, ButtonKind, ButtonSize, Type, Typography};
use crate::theme::Theme;

/// A row menu's width.
const ROW_MENU_W: f32 = 180.0;
/// A row's switch column (the switch and the gap after it).
const SWITCH_COL: f32 = 52.0;

/// The card's state on the section.
#[derive(Default)]
pub(super) struct BoardRulesUi {
    pub list: BoardRulesList,
    /// The row whose ⋯ menu is open.
    menu: Option<usize>,
    menu_anchor: style::Anchor,
    /// The Add rule menu is open.
    add_menu: bool,
    add_anchor: style::Anchor,
    /// The rule Delete waits on.
    delete: Option<usize>,
    dialog_button: Option<DialogFocus>,
    /// The rule builder, while open.
    sheet: Option<(Entity<RuleSheet>, gpui::Subscription)>,
    /// A row switch's keyboard focus, per row.
    focus: Vec<gpui::FocusHandle>,
}

impl TrackerSection {
    /// The rule list, for the visual check.
    #[cfg(feature = "visual-check")]
    pub fn board_rules(&self) -> &BoardRulesList {
        &self.board.list
    }

    /// The open rule builder, for tests and the visual check.
    #[cfg(any(test, feature = "visual-check"))]
    pub fn rule_sheet(&self) -> Option<Entity<RuleSheet>> {
        self.board.sheet.as_ref().map(|(s, _)| s.clone())
    }

    /// Whether the Board rules card shows: the project's GitHub or Linear
    /// board, while the form shows that board.
    pub(super) fn board_shown(&self) -> bool {
        self.form.loaded() && self.board.list.shown() && Some(self.form.tracker()) == self.form.current_tracker()
    }

    /// Run the counts read when due.
    pub(super) fn run_board(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(request) = self.board.list.counts_due() else { return };
        let rules = self.service.rules.clone();
        let task = cx.background_executor().spawn(async move { rules(request) });
        cx.spawn_in(window, async move |this, cx| {
            let reply = task.await;
            this.update_in(cx, |this, _, cx| {
                if let RulesReply::Preview(result) = reply {
                    this.board.list.counted(result);
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// A row's switch or menu item.
    pub fn board_edit(&mut self, edit: ListEdit, window: &mut Window, cx: &mut Context<Self>) {
        self.board.menu = None;
        if let Some(request) = self.board.list.edit(edit) {
            self.write_rules(request, window, cx);
        }
        cx.notify();
    }

    /// Ask before deleting the rule at `i`.
    pub fn board_ask_delete(&mut self, i: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.board.menu = None;
        self.board.delete = Some(i);
        self.board.dialog_button = Some(DialogFocus::Confirm);
        window.focus(&self.dialog_focus, cx);
        cx.notify();
    }

    pub fn board_confirm_delete(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(i) = self.board.delete.take() {
            self.board_edit(ListEdit::Delete(i), window, cx);
        }
    }

    fn board_cancel_delete(&mut self, cx: &mut Context<Self>) {
        self.board.delete = None;
        cx.notify();
    }

    fn delete_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        match event.keystroke.key.as_str() {
            "escape" => self.board_cancel_delete(cx),
            "enter" => match self.board.dialog_button {
                Some(DialogFocus::Cancel) => self.board_cancel_delete(cx),
                _ => self.board_confirm_delete(window, cx),
            },
            "tab" | "left" | "right" => {
                self.board.dialog_button = Some(match self.board.dialog_button {
                    Some(DialogFocus::Cancel) => DialogFocus::Confirm,
                    _ => DialogFocus::Cancel,
                });
                cx.notify();
            }
            _ => return,
        }
        cx.stop_propagation();
    }

    /// Open the rule builder: the rule at `index`, or a new one.
    pub fn board_open(&mut self, index: Option<usize>, exclude: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.board.menu = None;
        self.board.add_menu = false;
        let builder = match index {
            Some(i) => match self.board.list.edit_rule(i) {
                Some(b) => b,
                None => return,
            },
            None => self.board.list.new_rule(exclude),
        };
        let service = self.service.clone();
        let host = self.host.clone();
        let sheet = cx.new(|cx| RuleSheet::new(builder, service, host, window, cx));
        let sub = cx.subscribe_in(&sheet, window, |this, _, event: &SheetEvent, window, cx| match event {
            SheetEvent::Cancel => this.board_close(window, cx),
            SheetEvent::EditYaml => cx.emit(TrackerEvent::OpenFile),
            SheetEvent::Save(request) => {
                if let RulesRequest::Save { rules, touched } = request.clone() {
                    let request = this.board.list.save(rules, touched);
                    this.write_rules(request, window, cx);
                }
            }
        });
        let focus = sheet.read(cx).focus_handle(cx);
        window.focus(&focus, cx);
        self.board.sheet = Some((sheet, sub));
        cx.notify();
    }

    fn board_close(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.board.sheet = None;
        cx.notify();
    }

    /// Write the list off the UI thread; its answer goes to the list (and
    /// the builder, when its Save started it).
    fn write_rules(&mut self, request: RulesRequest, window: &mut Window, cx: &mut Context<Self>) {
        let rules = self.service.rules.clone();
        let task = cx.background_executor().spawn(async move { rules(request) });
        cx.spawn_in(window, async move |this, cx| {
            let reply = task.await;
            this.update_in(cx, |this, window, cx| {
                let RulesReply::Saved(result) = reply else { return };
                let close = match &this.board.sheet {
                    Some((sheet, _)) if sheet.read(cx).builder().saving() => {
                        sheet.update(cx, |s, cx| s.saved(&result, cx))
                    }
                    _ => false,
                };
                let ok = result.is_ok();
                this.board.list.saved(result);
                if close {
                    this.board.sheet = None;
                }
                this.run_board(window, cx);
                // The page reads the project again, so the rest of the form
                // (and a Linear draft) sees the rules as written.
                if ok {
                    cx.emit(TrackerEvent::Connected);
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    // ---- drawing --------------------------------------------------------------

    /// The Board rules section.
    pub(super) fn board_section(&mut self, theme: &Theme, window: &Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.board_shown() {
            return None;
        }
        let rows = self.board.list.rows();
        while self.board.focus.len() < rows.len() {
            self.board.focus.push(cx.focus_handle().tab_stop(true));
        }
        let saving = self.board.list.saving();
        let mut card = ui::card("board-rules", theme);
        for (i, row) in rows.iter().enumerate() {
            card = card.child(self.board_row(i, row, rows.len(), saving, theme, window, cx));
        }
        let total = self.board.list.total_line().or_else(|| match self.board.list.counts() {
            Counts::Loading => Some(copy::COUNTING.to_string()),
            _ => None,
        });
        let add = style::content_button(
            "board-rules-add",
            ButtonContent::label(copy::ADD).left(icons::PLUS).dropdown(),
            ButtonKind::Secondary,
            ButtonSize::Small,
            false,
            theme,
        )
        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
            this.board.add_menu = !this.board.add_menu;
            cx.notify();
        }));
        let add_menu = self.board.add_menu.then(|| {
            let item = |id: &'static str, label: &'static str, exclude: bool, cx: &mut Context<Self>| {
                style::menu_item(id, false, theme)
                    .child(label)
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| this.board_open(None, exclude, window, cx)))
            };
            let panel = style::menu_panel("board-rules-add-menu", ROW_MENU_W, theme)
                .child(item("board-rules-add-include", copy::ADD, false, cx))
                .child(item("board-rules-add-exclude", copy::ADD_EXCLUDE, true, cx));
            deferred(
                placed(&self.board.add_anchor, panel)
                    .gap(4.0)
                    .align_right()
                    .on_dismiss(cx.listener(|this, _: &MouseDownEvent, _, cx| {
                        this.board.add_menu = false;
                        cx.notify();
                    })),
            )
            .with_priority(1)
        });
        let action = div()
            .flex()
            .items_center()
            .gap(px(12.0))
            .children(total.map(|t| {
                div()
                    .debug_selector(|| "board-rules-total".into())
                    .type_style(Type::Small)
                    .text_color(theme.muted)
                    .child(t)
            }))
            .child(div().relative().child(add).child(style::anchor_probe(&self.board.add_anchor)).children(add_menu));
        let mut section = ui::section("board-rules-section", theme).title(copy::TITLE).description(copy::HELP).action(action);
        if let Some(e) = self.board.list.error() {
            section = section.child(ui::callout("board-rules-error", CalloutTone::Error, e.to_string(), theme));
        }
        if let Counts::Failed(e) = self.board.list.counts() {
            section = section.child(
                ui::callout("board-rules-counts-error", CalloutTone::Warning, "Couldn't count the rules' issues.", theme)
                    .detail(e.clone()),
            );
        }
        if let Some((title, detail)) = self.board.list.older_filters_note() {
            section = section
                .child(ui::callout("board-rules-older-filters", CalloutTone::Warning, title, theme).detail(detail));
        }
        if !rows.is_empty() {
            section = section.child(card);
        }
        let notes: Vec<String> = self
            .board
            .list
            .empty_line()
            .into_iter()
            .chain(self.board.list.overlap_line())
            .chain(self.board.list.warnings().iter().cloned())
            .collect();
        if !notes.is_empty() {
            section = section.footnote_element(
                ui::footnote(notes.join(" "), theme).debug_selector(|| "board-rules-footnote".into()),
            );
        }
        Some(section.into_any_element())
    }

    #[allow(clippy::too_many_arguments)]
    fn board_row(
        &self,
        i: usize,
        row: &RuleRow,
        len: usize,
        saving: bool,
        theme: &Theme,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let id = |part: &str| -> SharedString { format!("board-rule-{i}-{part}").into() };
        let focus = &self.board.focus[i];
        let switch = controls::settings_switch(id("switch"), row.enabled, focus.is_focused(window), None, theme);
        let toggle = div()
            .id(id("toggle"))
            .debug_selector({
                let s = id("toggle");
                move || s.to_string()
            })
            .role(Role::Switch)
            .aria_label(SharedString::from(row.name.clone()))
            .aria_selected(row.enabled)
            .flex_none()
            .w(px(SWITCH_COL))
            .pt(px(2.0))
            .when(!saving, |d| {
                d.cursor_pointer()
                    .track_focus(focus)
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        this.board_edit(ListEdit::Toggle(i), window, cx)
                    }))
                    .on_key_down(cx.listener(move |this, e: &KeyDownEvent, window, cx| {
                        if e.keystroke.key == "space" {
                            this.board_edit(ListEdit::Toggle(i), window, cx);
                            cx.stop_propagation();
                        }
                    }))
            })
            .child(switch);
        let name_color = if row.enabled { theme.text_loud } else { theme.muted };
        let mut head = div()
            .flex()
            .items_center()
            .gap(px(8.0))
            .child(
                div()
                    .debug_selector({
                        let s = id("name");
                        move || s.to_string()
                    })
                    .type_style(Type::BaseMedium)
                    .text_color(name_color)
                    .truncate()
                    .child(row.name.clone()),
            );
        if row.exclude {
            head = head.child(
                div()
                    .debug_selector({
                        let s = id("exclude");
                        move || s.to_string()
                    })
                    .child(pill(&Pill::new(copy::EXCLUDE_CHIP, Tone::Warning), theme)),
            );
        }
        if row.creates {
            head = head.child(pill(&Pill::new(copy::NEW_ISSUES_STAR, Tone::Accent), theme));
        }
        let line = |part: &str, text: String, color| {
            let s = id(part);
            div().debug_selector(move || s.to_string()).type_style(Type::Small).text_color(color).child(text)
        };
        let mut text = div().flex().flex_col().flex_1().min_w_0().gap(px(2.0)).child(head);
        text = text.child(line("summary", row.summary.clone(), theme.muted));
        if let Some(attrs) = &row.attrs {
            text = text.child(line("attrs", attrs.clone(), theme.muted));
        }
        if let Some(creation) = &row.creation {
            text = text.child(line("creation", creation.clone(), theme.muted));
        }
        if let Some(broken) = &row.broken {
            let words = if row.ignored {
                format!("Ignored: {}.", broken.trim_end_matches('.'))
            } else {
                format!("Broken: {}.", broken.trim_end_matches('.'))
            };
            let s = id("broken");
            text = text.child(
                div()
                    .debug_selector(move || s.to_string())
                    .flex()
                    .items_center()
                    .gap(px(4.0))
                    .type_style(Type::Small)
                    .text_color(theme.warning)
                    .child(heroicon(icons::EXCLAMATION_TRIANGLE).size(px(14.0)).text_color(theme.warning))
                    .child(words),
            );
        }
        let body = div()
            .id(id("body"))
            .flex()
            .flex_1()
            .min_w_0()
            .cursor_pointer()
            .child(text)
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| this.board_open(Some(i), false, window, cx)));
        let count = row.count.clone().map(|c| {
            let s = id("count");
            div()
                .debug_selector(move || s.to_string())
                .flex_none()
                .type_style(Type::Small)
                .text_color(theme.muted)
                .child(c)
        });
        let open = self.board.menu == Some(i);
        let button = ui::menu_button(id("menu"), open, theme).on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
            this.board.menu = if this.board.menu == Some(i) { None } else { Some(i) };
            this.board.add_menu = false;
            cx.notify();
        }));
        let menu = open.then(|| self.row_menu(i, row, len, theme, cx));
        let mut more = div().relative().flex_none().child(button);
        if open {
            more = more.child(style::anchor_probe(&self.board.menu_anchor)).children(menu);
        }
        let s = id("row");
        div()
            .debug_selector(move || s.to_string())
            .flex()
            .items_start()
            .gap(px(12.0))
            .px(px(16.0))
            .py(px(12.0))
            .child(toggle)
            .child(body)
            .children(count)
            .child(more)
            .into_any_element()
    }

    fn row_menu(&self, i: usize, row: &RuleRow, len: usize, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let item = |part: &str, label: &'static str, cx: &mut Context<Self>, f: fn(&mut Self, usize, &mut Window, &mut Context<Self>)| {
            style::menu_item(format!("board-rule-{i}-{part}"), false, theme)
                .child(label)
                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| f(this, i, window, cx)))
        };
        let mut panel = style::menu_panel("board-rule-menu", ROW_MENU_W, theme)
            .child(item("edit", copy::EDIT, cx, |this, i, w, cx| this.board_open(Some(i), false, w, cx)))
            .child(item("duplicate", copy::DUPLICATE, cx, |this, i, w, cx| this.board_edit(ListEdit::Duplicate(i), w, cx)))
            .child(item(
                "toggle-item",
                if row.enabled { copy::TURN_OFF } else { copy::TURN_ON },
                cx,
                |this, i, w, cx| this.board_edit(ListEdit::Toggle(i), w, cx),
            ));
        if i > 0 {
            panel = panel.child(item("up", copy::MOVE_UP, cx, |this, i, w, cx| this.board_edit(ListEdit::MoveUp(i), w, cx)));
        }
        if i + 1 < len {
            panel = panel.child(item("down", copy::MOVE_DOWN, cx, |this, i, w, cx| this.board_edit(ListEdit::MoveDown(i), w, cx)));
        }
        panel = panel
            .child(style::menu_divider(theme))
            .child(item("delete", copy::DELETE, cx, |this, i, w, cx| this.board_ask_delete(i, w, cx)).text_color(theme.error));
        deferred(
            placed(&self.board.menu_anchor, panel)
                .gap(4.0)
                .align_right()
                .on_dismiss(cx.listener(|this, _: &MouseDownEvent, _, cx| {
                    this.board.menu = None;
                    cx.notify();
                })),
        )
        .with_priority(1)
        .into_any_element()
    }

    /// The builder sheet or the delete confirm, over the page.
    pub(super) fn board_overlay(&self, theme: &Theme, cx: &mut Context<Self>) -> Option<AnyElement> {
        if let Some(i) = self.board.delete {
            let name = self.board.list.rules().get(i).map(|r| r.name.clone()).unwrap_or_default();
            let dialog = ui::confirm_dialog(
                "board-rule-delete",
                format!("Delete {name}?"),
                self.board.list.delete_body(i),
                copy::DELETE_CONFIRM,
                theme,
            )
            .focus(self.board.dialog_button)
            .on_cancel(cx.listener(|this, _: &ClickEvent, _, cx| this.board_cancel_delete(cx)))
            .on_confirm(cx.listener(|this, _: &ClickEvent, window, cx| this.board_confirm_delete(window, cx)));
            return Some(
                ui::region_scrim("board-rule-delete-scrim", theme)
                    .track_focus(&self.dialog_focus)
                    .on_key_down(cx.listener(|this, e: &KeyDownEvent, window, cx| this.delete_key(e, window, cx)))
                    .child(dialog)
                    .into_any_element(),
            );
        }
        let (sheet, _) = self.board.sheet.as_ref()?;
        Some(ui::region_scrim("rule-sheet-scrim", theme).child(sheet.clone()).into_any_element())
    }
}
