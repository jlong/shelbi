//! The rule builder (`Plans/tracker-matching-rules.md` §4.2): a sheet over
//! Settings ▸ Issues that edits one board rule, over the shared
//! [`RuleBuilder`].
//!
//! ```text
//!  ┌ Edit rule ──────────────────────────────────────────────────────────┐
//!  │ Which issues this rule brings onto the board.                        │
//!  │ Name [ My work            ]  Kind [ Include ▾ ]  On ( ●)             │
//!  │ Match [ all ▾ ] of these                                             │
//!  │  [ Assignee ▾ ] [ is ▾          ] (Me ×) [ Add… ▾ ]             (−)  │
//!  │  [ Label    ▾ ] [ has none of ▾ ] (wontfix ×) [ Add… ▾ ]        (−)  │
//!  │  ┌ [ any ▾ ] of these ─────────────────────────────────────── (−) ┐ │
//!  │  │ [ Label ▾ ] [ has any of ▾ ] (bug ×) [ Add… ▾ ]             (−) │ │
//!  │  │ [+ Condition]                                                  │ │
//!  │  └────────────────────────────────────────────────────────────────┘ │
//!  │  [+ Condition] [+ Group]                                             │
//!  │ For issues this rule brings in                                       │
//!  │   Workflow (issues Shelbi didn't create)     [ Project default ▾ ]   │
//!  │   Require review before work starts          [ Project default ▾ ]   │
//!  │   Only issues assigned to me                 [ Project default ▾ ]   │
//!  │ New issues created under this rule get: assigned to you              │
//!  │ ┌──────────────────────────────────────────────────────────────────┐ │
//!  │ │ This rule matches 24 issues · with your other rules: 38 on the … │ │
//!  │ │ #2412  Tracker per workflow                          My work     │ │
//!  │ └──────────────────────────────────────────────────────────────────┘ │
//!  │ [Edit as YAML]                                    [Cancel] [Save]    │
//!  └──────────────────────────────────────────────────────────────────────┘
//! ```
//!
//! The pickers list the tracker's real values, read once through the
//! section's [`TrackerService`] ([`RuleBuilder::choices_due`]). The preview
//! reruns 400ms after the last change, off the UI thread; an answer for an
//! older draft is dropped. Save hands the list with the draft to the section
//! ([`SheetEvent::Save`]), which writes it as it writes the list's own edits
//! and answers with [`RuleSheet::saved`].

use std::rc::Rc;
use std::time::Duration;

use gpui::{
    div, prelude::*, px, AnyElement, ClickEvent, Context, Entity, EventEmitter, FocusHandle, Focusable, Hsla,
    KeyDownEvent, Role, ScrollHandle, SharedString, Subscription, Window,
};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use shelbi_app::settings::board_rules::draft::{field_title, op_title, ops_for, DraftItem, RowPath, ValueOption};
use shelbi_app::settings::board_rules::{copy, Counts, Join, Op, RuleBuilder, RulesReply, RulesRequest, Saved};
use shelbi_app::settings::tracker::TrackerService;
use shelbi_core::matching::{describe_condition, Field};

use super::settings_ui::{self as ui, CalloutTone};
use crate::assets::{heroicon, icons};
use crate::elements::controls;
use crate::elements::select::{Leading, Search, Select, SelectEvent, SelectGroup, SelectOption, SelectWidth};
use crate::theme::style::{self, ButtonContent, ButtonKind, ButtonSize, IconButtonSize, Type, Typography};
use crate::theme::Theme;

/// The sheet's width: four controls to a row.
pub const SHEET_W: f32 = 760.0;
/// How long the preview waits for typing to settle.
const PREVIEW_DEBOUNCE: Duration = Duration::from_millis(400);
/// A row's field and operator pickers.
const FIELD_SELECT_W: f32 = 132.0;
const OP_SELECT_W: f32 = 140.0;
const ADD_SELECT_W: f32 = 120.0;
/// The attribute pickers.
const ATTR_SELECT_W: f32 = 220.0;
/// A chip: 24 tall.
const CHIP_H: f32 = 24.0;

/// What the sheet asks of the section.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SheetEvent {
    Cancel,
    /// Write this list (the draft in its place).
    Save(RulesRequest),
    /// Edit as YAML: open the project's file.
    EditYaml,
}

/// A row's pickers and what each lists.
struct RowUi {
    path: RowPath,
    field: Entity<Select>,
    op: Entity<Select>,
    add: Entity<Select>,
    fields: Vec<Field>,
    ops: Vec<Op>,
    values: Vec<ValueOption>,
}

/// The rule builder sheet.
pub struct RuleSheet {
    builder: RuleBuilder,
    service: TrackerService,
    /// The project's machine, for a far project (Grant access runs there).
    host: Option<String>,
    name: Entity<InputState>,
    kind: Entity<Select>,
    join: Entity<Select>,
    rows: Vec<RowUi>,
    groups: Vec<(usize, Entity<Select>)>,
    workflow: Entity<Select>,
    review: Entity<Select>,
    assigned: Entity<Select>,
    /// The workflows the Workflow picker lists, after Project default.
    workflows: Vec<String>,
    /// Grant access ran (or can't from here): what to do next.
    grant_note: Option<String>,
    focus: FocusHandle,
    enabled_focus: FocusHandle,
    scroll: ScrollHandle,
    _subscriptions: Vec<Subscription>,
    row_subscriptions: Vec<Subscription>,
}

impl EventEmitter<SheetEvent> for RuleSheet {}

impl Focusable for RuleSheet {
    fn focus_handle(&self, _: &gpui::App) -> FocusHandle {
        self.focus.clone()
    }
}

/// Project default, Yes, No.
const TRI: [Option<bool>; 3] = [None, Some(true), Some(false)];

fn tri_label(v: Option<bool>) -> &'static str {
    match v {
        None => copy::PROJECT_DEFAULT,
        Some(true) => copy::YES,
        Some(false) => copy::NO,
    }
}

fn options(labels: impl IntoIterator<Item = impl Into<SharedString>>) -> Vec<SelectGroup> {
    vec![SelectGroup::new(labels.into_iter().map(SelectOption::new).collect())]
}

/// `rrggbb` as a color.
pub fn hex_color(hex: &str) -> Option<Hsla> {
    let n = u32::from_str_radix(hex.trim().trim_start_matches('#'), 16).ok()?;
    Some(gpui::rgb(n).into())
}

impl RuleSheet {
    pub fn new(
        builder: RuleBuilder,
        service: TrackerService,
        host: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let name = cx.new(|cx| InputState::new(window, cx).placeholder(copy::NAME));
        let initial = builder.draft().name.clone();
        name.update(cx, |s, cx| s.set_value(initial, window, cx));
        let select = |id: &'static str, w: f32, cx: &mut Context<Self>| {
            cx.new(|cx| {
                let mut s = Select::new(id, cx);
                s.set_width(SelectWidth::Fixed(w), cx);
                s
            })
        };
        let kind = select("rule-sheet-kind", 140.0, cx);
        let join = select("rule-sheet-join", 84.0, cx);
        let workflow = select("rule-sheet-workflow", ATTR_SELECT_W, cx);
        let review = select("rule-sheet-review", ATTR_SELECT_W, cx);
        let assigned = select("rule-sheet-assigned", ATTR_SELECT_W, cx);
        let subscriptions = vec![
            cx.subscribe_in(&name, window, |this, input, event: &InputEvent, window, cx| {
                if let InputEvent::Change = event {
                    let text = input.read(cx).value().to_string();
                    this.builder.set_name(&text);
                    this.changed(false, window, cx);
                }
            }),
            cx.subscribe_in(&kind, window, |this, _, event: &SelectEvent, window, cx| {
                if let SelectEvent::Picked(ix) = event {
                    this.builder.set_exclude(*ix == 1);
                    this.changed(false, window, cx);
                }
            }),
            cx.subscribe_in(&join, window, |this, _, event: &SelectEvent, window, cx| {
                if let SelectEvent::Picked(ix) = event {
                    this.builder.set_join(if *ix == 0 { Join::All } else { Join::Any });
                    this.changed(false, window, cx);
                }
            }),
            cx.subscribe_in(&workflow, window, |this, _, event: &SelectEvent, window, cx| {
                if let SelectEvent::Picked(ix) = event {
                    let wf = ix.checked_sub(1).and_then(|i| this.workflows.get(i).cloned());
                    this.builder.set_workflow(wf);
                    this.changed(false, window, cx);
                }
            }),
            cx.subscribe_in(&review, window, |this, _, event: &SelectEvent, window, cx| {
                if let SelectEvent::Picked(ix) = event {
                    this.builder.set_require_review(TRI.get(*ix).copied().flatten());
                    this.changed(false, window, cx);
                }
            }),
            cx.subscribe_in(&assigned, window, |this, _, event: &SelectEvent, window, cx| {
                if let SelectEvent::Picked(ix) = event {
                    this.builder.set_assigned_only(TRI.get(*ix).copied().flatten());
                    this.changed(false, window, cx);
                }
            }),
        ];
        let mut sheet = RuleSheet {
            builder,
            service,
            host,
            name,
            kind,
            join,
            rows: Vec::new(),
            groups: Vec::new(),
            workflow,
            review,
            assigned,
            workflows: Vec::new(),
            grant_note: None,
            focus: cx.focus_handle(),
            enabled_focus: cx.focus_handle(),
            scroll: ScrollHandle::new(),
            _subscriptions: subscriptions,
            row_subscriptions: Vec::new(),
        };
        sheet.sync(window, cx);
        sheet.run_choices(window, cx);
        // The first preview runs at once; later ones wait for typing.
        sheet.run_preview(window, cx);
        sheet
    }

    pub fn builder(&self) -> &RuleBuilder {
        &self.builder
    }

    /// The Name field (a test types into it).
    #[cfg(test)]
    pub fn name_input(&self) -> Entity<InputState> {
        self.name.clone()
    }

    /// Save's answer: `true` when the sheet can close.
    pub fn saved(&mut self, result: &Result<Saved, String>, cx: &mut Context<Self>) -> bool {
        let done = self.builder.saved(result);
        cx.notify();
        done
    }

    /// The draft changed: redraw its pickers (all of them for a change of
    /// shape) and rerun the preview once typing settles.
    fn changed(&mut self, shape: bool, window: &mut Window, cx: &mut Context<Self>) {
        if shape {
            self.sync(window, cx);
        } else {
            self.sync_selected(cx);
        }
        self.schedule_preview(window, cx);
        cx.notify();
    }

    fn schedule_preview(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let generation = self.builder.generation();
        cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(PREVIEW_DEBOUNCE).await;
            this.update_in(cx, |this, window, cx| {
                if this.builder.generation() == generation {
                    this.run_preview(window, cx);
                }
            })
            .ok();
        })
        .detach();
    }

    fn run_preview(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((generation, request)) = self.builder.preview_due() else { return };
        let rules = self.service.rules.clone();
        let task = cx.background_executor().spawn(async move { rules(request) });
        cx.spawn_in(window, async move |this, cx| {
            let reply = task.await;
            this.update_in(cx, |this, _, cx| {
                if let RulesReply::Preview(result) = reply {
                    this.builder.previewed(generation, result);
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    fn run_choices(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(request) = self.builder.choices_due() else { return };
        let rules = self.service.rules.clone();
        let task = cx.background_executor().spawn(async move { rules(request) });
        cx.spawn_in(window, async move |this, cx| {
            let reply = task.await;
            this.update_in(cx, |this, window, cx| {
                if let RulesReply::Choices(result) = reply {
                    this.builder.choices_answer(result);
                }
                this.sync(window, cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Grant access: `gh auth refresh -s read:project` in a terminal on this
    /// machine (a far project's machine says where to run it instead).
    fn grant(&mut self, cx: &mut Context<Self>) {
        self.grant_note = Some(match &self.host {
            Some(host) => format!("Run `{}` on {host}, then check again.", copy::GRANT_COMMAND),
            None if cfg!(test) => "Finish in the terminal, then check again.".to_string(),
            None => match crate::platform::os::run_in_terminal(copy::GRANT_COMMAND) {
                Ok(()) => "Finish in the terminal, then check again.".to_string(),
                Err(e) => format!("Couldn't open a terminal ({e}). Run `{}`, then check again.", copy::GRANT_COMMAND),
            },
        });
        cx.notify();
    }

    fn check_again(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.builder.reload_choices();
        self.grant_note = None;
        self.run_choices(window, cx);
        cx.notify();
    }

    fn save(&mut self, cx: &mut Context<Self>) {
        if self.builder.saving() {
            return;
        }
        if let Ok(request) = self.builder.save() {
            cx.emit(SheetEvent::Save(request));
        }
        cx.notify();
    }

    /// The pickers' lists and picks from the draft (every row's pickers made
    /// anew).
    fn sync(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let backend = self.builder.backend();
        self.row_subscriptions.clear();
        self.rows.clear();
        self.groups.clear();
        let draft = self.builder.draft().clone();
        for (n, path) in draft.paths().into_iter().enumerate() {
            let Some(row) = draft.row(path) else { continue };
            let mut fields = self.builder.fields_offered();
            if !fields.contains(&row.field) {
                fields.push(row.field);
            }
            let ops = ops_for(row.field, backend);
            let values = self.builder.value_options(row.field);
            let make = |id: String, w: f32, cx: &mut Context<Self>| {
                cx.new(|cx| {
                    let mut s = Select::new(SharedString::from(id), cx);
                    s.set_width(SelectWidth::Fixed(w), cx);
                    s
                })
            };
            let field = make(format!("rule-row-{n}-field"), FIELD_SELECT_W, cx);
            let op = make(format!("rule-row-{n}-op"), OP_SELECT_W, cx);
            let add = make(format!("rule-row-{n}-add"), ADD_SELECT_W, cx);
            field.update(cx, |s, cx| {
                s.set_groups(options(fields.iter().map(|f| field_title(*f))), cx);
                s.set_selected(fields.iter().position(|f| *f == row.field), cx);
            });
            op.update(cx, |s, cx| {
                s.set_groups(options(ops.iter().map(|o| op_title(*o, row.field, backend))), cx);
                s.set_selected(ops.iter().position(|o| *o == row.op), cx);
            });
            let groups = vec![SelectGroup::new(
                values
                    .iter()
                    .map(|v| {
                        let opt = SelectOption::new(v.label.clone());
                        match v.color.as_deref().and_then(hex_color) {
                            Some(color) => opt.leading(Leading::Custom(Rc::new(move |_| swatch(color).into_any_element()))),
                            None => opt,
                        }
                    })
                    .collect(),
            )];
            add.update(cx, |s, cx| {
                s.set_groups(groups, cx);
                s.set_selected(None, cx);
                s.set_placeholder(copy::PICK_VALUE, cx);
                s.set_search(Search::Auto, "Search", cx);
                s.set_empty(if self.builder.choices().loaded().is_some() { "Nothing to pick" } else { "Loading…" }, cx);
                s.set_menu_width(260.0, cx);
            });
            self.row_subscriptions.push(cx.subscribe_in(&field, window, move |this, _, e: &SelectEvent, window, cx| {
                if let SelectEvent::Picked(ix) = e {
                    let Some(f) = this.rows.iter().find(|r| r.path == path).and_then(|r| r.fields.get(*ix).copied()) else { return };
                    this.builder.set_field(path, f);
                    this.changed(true, window, cx);
                }
            }));
            self.row_subscriptions.push(cx.subscribe_in(&op, window, move |this, _, e: &SelectEvent, window, cx| {
                if let SelectEvent::Picked(ix) = e {
                    let Some(o) = this.rows.iter().find(|r| r.path == path).and_then(|r| r.ops.get(*ix).copied()) else { return };
                    this.builder.set_op(path, o);
                    this.changed(false, window, cx);
                }
            }));
            self.row_subscriptions.push(cx.subscribe_in(&add, window, move |this, _, e: &SelectEvent, window, cx| {
                if let SelectEvent::Picked(ix) = e {
                    let Some(v) = this.rows.iter().find(|r| r.path == path).and_then(|r| r.values.get(*ix).cloned()) else { return };
                    this.builder.add_value(path, v.value);
                    this.changed(false, window, cx);
                }
            }));
            self.rows.push(RowUi { path, field, op, add, fields, ops, values });
        }
        for (i, item) in draft.items.iter().enumerate() {
            if let DraftItem::Group(g) = item {
                let select = cx.new(|cx| {
                    let mut s = Select::new(SharedString::from(format!("rule-group-{i}-join")), cx);
                    s.set_width(SelectWidth::Fixed(84.0), cx);
                    s.set_groups(options(["all", "any"]), cx);
                    s.set_selected(Some(if g.join == Join::All { 0 } else { 1 }), cx);
                    s
                });
                self.row_subscriptions.push(cx.subscribe_in(&select, window, move |this, _, e: &SelectEvent, window, cx| {
                    if let SelectEvent::Picked(ix) = e {
                        this.builder.set_group_join(i, if *ix == 0 { Join::All } else { Join::Any });
                        this.changed(false, window, cx);
                    }
                }));
                self.groups.push((i, select));
            }
        }
        self.workflows = self.builder.workflows();
        if let Some(w) = draft.workflow.as_ref().filter(|w| !self.workflows.contains(w)) {
            self.workflows.push(w.clone());
        }
        let wf_labels: Vec<SharedString> = std::iter::once(SharedString::from(copy::PROJECT_DEFAULT))
            .chain(self.workflows.iter().map(|w| SharedString::from(w.clone())))
            .collect();
        self.workflow.update(cx, |s, cx| s.set_groups(options(wf_labels), cx));
        self.kind.update(cx, |s, cx| s.set_groups(options([copy::INCLUDE, copy::EXCLUDE]), cx));
        self.join.update(cx, |s, cx| s.set_groups(options(["all", "any"]), cx));
        for select in [&self.review, &self.assigned] {
            select.update(cx, |s, cx| s.set_groups(options(TRI.iter().map(|v| tri_label(*v))), cx));
        }
        self.sync_selected(cx);
    }

    /// The single pickers' current picks.
    fn sync_selected(&mut self, cx: &mut Context<Self>) {
        let d = self.builder.draft().clone();
        let wf = match &d.workflow {
            None => Some(0),
            Some(w) => self.workflows.iter().position(|x| x == w).map(|i| i + 1),
        };
        let tri = |v: Option<bool>| TRI.iter().position(|t| *t == v);
        self.kind.update(cx, |s, cx| s.set_selected(Some(usize::from(d.exclude)), cx));
        self.join.update(cx, |s, cx| s.set_selected(Some(usize::from(d.join == Join::Any)), cx));
        self.workflow.update(cx, |s, cx| s.set_selected(wf, cx));
        self.review.update(cx, |s, cx| s.set_selected(tri(d.require_review), cx));
        self.assigned.update(cx, |s, cx| s.set_selected(tri(d.assigned_only), cx));
        for row in &self.rows {
            if let Some(r) = d.row(row.path) {
                let ix = row.ops.iter().position(|o| *o == r.op);
                row.op.update(cx, |s, cx| s.set_selected(ix, cx));
            }
        }
    }

    // ---- drawing ------------------------------------------------------------

    fn chips(&self, path: RowPath, n: usize, theme: &Theme, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let Some(row) = self.builder.draft().row(path) else { return Vec::new() };
        row.values
            .iter()
            .enumerate()
            .map(|(vi, v)| {
                let label = self.builder.value_label(row.field, v);
                let color = self.builder.value_color(row.field, v).as_deref().and_then(hex_color);
                let remove = div()
                    .id(SharedString::from(format!("rule-row-{n}-value-{vi}-remove")))
                    .debug_selector(move || format!("rule-row-{n}-value-{vi}-remove"))
                    .flex_none()
                    .cursor_pointer()
                    .child(heroicon(icons::X_MARK).size(px(12.0)).text_color(theme.icon))
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        this.builder.remove_value(path, vi);
                        this.changed(false, window, cx);
                    }));
                div()
                    .debug_selector(move || format!("rule-row-{n}-value-{vi}"))
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(6.0))
                    .h(px(CHIP_H))
                    .px(px(8.0))
                    .rounded(px(6.0))
                    .bg(theme.background)
                    .type_style(Type::Small)
                    .text_color(theme.form_text)
                    .children(color.map(swatch))
                    .child(label)
                    .child(remove)
                    .into_any_element()
            })
            .collect()
    }

    fn row(&self, n: usize, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let row = &self.rows[n];
        let path = row.path;
        let remove = style::icon_button(format!("rule-row-{n}-remove"), icons::MINUS, IconButtonSize::Small, false, theme)
            .aria_label("Remove condition")
            .tooltip(style::tooltip("Remove condition"))
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                this.builder.remove_row(path);
                this.changed(true, window, cx);
            }));
        let values = div()
            .flex()
            .flex_1()
            .min_w_0()
            .flex_wrap()
            .items_center()
            .gap(px(6.0))
            .children(self.chips(path, n, theme, cx))
            .child(row.add.clone());
        div()
            .debug_selector(move || format!("rule-row-{n}"))
            .flex()
            .items_start()
            .gap(px(8.0))
            .child(row.field.clone())
            .child(row.op.clone())
            .child(values)
            .child(div().pt(px(4.0)).child(remove))
            .into_any_element()
    }

    fn add_button(id: String, label: &'static str, theme: &Theme) -> gpui::Stateful<gpui::Div> {
        style::content_button(id, ButtonContent::label(label).left(icons::PLUS), ButtonKind::Ghost, ButtonSize::Small, false, theme)
    }

    fn conditions(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        if self.builder.too_deep() {
            let rule = self.builder.rule().ok();
            return div()
                .flex()
                .flex_col()
                .gap(px(8.0))
                .child(ui::callout("rule-sheet-too-deep", CalloutTone::Warning, copy::TOO_DEEP, theme))
                .children(rule.map(|r| {
                    div()
                        .debug_selector(|| "rule-sheet-too-deep-summary".into())
                        .type_style(Type::Small)
                        .text_color(theme.foreground)
                        .child(describe_condition(&r.matcher))
                }))
                .into_any_element();
        }
        let draft = self.builder.draft().clone();
        let head = div()
            .flex()
            .items_center()
            .gap(px(8.0))
            .type_style(Type::BaseMedium)
            .text_color(theme.text_loud)
            .child(copy::MATCH)
            .child(self.join.clone())
            .child(div().type_style(Type::Base).text_color(theme.muted).child(copy::OF_THESE));
        let mut body: Vec<AnyElement> = Vec::new();
        let mut n = 0usize;
        for (i, item) in draft.items.iter().enumerate() {
            match item {
                DraftItem::Condition(_) => {
                    body.push(self.row(n, theme, cx));
                    n += 1;
                }
                DraftItem::Group(g) => {
                    let join = self.groups.iter().find(|(gi, _)| *gi == i).map(|(_, s)| s.clone());
                    let remove = style::icon_button(format!("rule-group-{i}-remove"), icons::MINUS, IconButtonSize::Small, false, theme)
                        .aria_label("Remove group")
                        .tooltip(style::tooltip("Remove group"))
                        .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                            this.builder.remove_group(i);
                            this.changed(true, window, cx);
                        }));
                    let head = div()
                        .flex()
                        .items_center()
                        .gap(px(8.0))
                        .children(join)
                        .child(div().flex_1().type_style(Type::Small).text_color(theme.muted).child(copy::OF_THESE))
                        .child(remove);
                    let mut rows = Vec::new();
                    for _ in &g.conditions {
                        rows.push(self.row(n, theme, cx));
                        n += 1;
                    }
                    let add = Self::add_button(format!("rule-group-{i}-add"), "Condition", theme).on_click(cx.listener(
                        move |this, _: &ClickEvent, window, cx| {
                            this.builder.add_condition(Some(i));
                            this.changed(true, window, cx);
                        },
                    ));
                    body.push(
                        div()
                            .debug_selector(move || format!("rule-group-{i}"))
                            .flex()
                            .flex_col()
                            .gap(px(8.0))
                            .p(px(12.0))
                            .rounded(px(8.0))
                            .border_1()
                            .border_color(theme.divider)
                            .child(head)
                            .children(rows)
                            .child(div().child(add))
                            .into_any_element(),
                    );
                }
            }
        }
        if draft.items.is_empty() {
            body.push(
                div()
                    .debug_selector(|| "rule-sheet-every-issue".into())
                    .type_style(Type::Small)
                    .text_color(theme.muted)
                    .child(copy::EVERY_ISSUE)
                    .into_any_element(),
            );
        }
        let add_row = Self::add_button("rule-sheet-add-condition".into(), copy::ADD_CONDITION, theme)
            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                this.builder.add_condition(None);
                this.changed(true, window, cx);
            }));
        let add_group = Self::add_button("rule-sheet-add-group".into(), copy::ADD_GROUP, theme)
            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                this.builder.add_group();
                this.changed(true, window, cx);
            }));
        div()
            .debug_selector(|| "rule-sheet-conditions".into())
            .flex()
            .flex_col()
            .gap(px(10.0))
            .child(head)
            .children(body)
            .child(div().flex().gap(px(8.0)).child(add_row).child(add_group))
            .into_any_element()
    }

    fn grant_callout(&self, theme: &Theme, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.builder.offers_grant() {
            return None;
        }
        let grant = style::button("rule-sheet-grant", copy::GRANT, ButtonKind::Secondary, ButtonSize::Small, false, theme)
            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.grant(cx)));
        let again = style::button("rule-sheet-check-again", copy::CHECK_AGAIN, ButtonKind::Ghost, ButtonSize::Small, false, theme)
            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.check_again(window, cx)));
        let detail = self.grant_note.clone().unwrap_or_else(|| copy::GRANT_BODY.to_string());
        Some(
            ui::callout("rule-sheet-grant-callout", CalloutTone::Warning, copy::GRANT_TITLE, theme)
                .detail(detail)
                .action(div().flex().gap(px(8.0)).child(grant).child(again))
                .into_any_element(),
        )
    }

    fn attrs(&self, theme: &Theme) -> Option<AnyElement> {
        if self.builder.draft().exclude {
            return None;
        }
        let row = |id: &'static str, label: &'static str, select: &Entity<Select>| {
            div()
                .debug_selector(move || id.to_string())
                .flex()
                .items_center()
                .justify_between()
                .gap(px(16.0))
                .child(div().type_style(Type::Base).text_color(theme.foreground).child(label))
                .child(select.clone())
        };
        Some(
            div()
                .debug_selector(|| "rule-sheet-attrs".into())
                .flex()
                .flex_col()
                .gap(px(8.0))
                .child(div().type_style(Type::BaseMedium).text_color(theme.text_loud).child(copy::ATTRS))
                .child(row("rule-sheet-workflow-row", copy::WORKFLOW, &self.workflow))
                .child(row("rule-sheet-review-row", copy::REQUIRE_REVIEW, &self.review))
                .child(row("rule-sheet-assigned-row", copy::ASSIGNED_ONLY, &self.assigned))
                .into_any_element(),
        )
    }

    fn preview(&self, theme: &Theme) -> AnyElement {
        let body: Vec<AnyElement> = match (self.builder.preview(), self.builder.preview_lines()) {
            (_, Some(lines)) => {
                let mut out = vec![div()
                    .debug_selector(|| "rule-sheet-preview-headline".into())
                    .type_style(Type::SmallMedium)
                    .text_color(theme.text_loud)
                    .child(lines.headline)
                    .into_any_element()];
                for (i, (reference, title, rules)) in lines.sample.into_iter().enumerate() {
                    out.push(
                        div()
                            .debug_selector(move || format!("rule-sheet-sample-{i}"))
                            .flex()
                            .gap(px(12.0))
                            .type_style(Type::Small)
                            .child(controls::mono(div().flex_none().w(px(72.0)).text_color(theme.muted).child(reference)))
                            .child(div().flex_1().min_w_0().truncate().text_color(theme.foreground).child(title))
                            .child(div().flex_none().text_color(theme.muted).child(rules))
                            .into_any_element(),
                    );
                }
                let tail: Vec<String> = lines.more.into_iter().chain(lines.hidden).collect();
                if !tail.is_empty() {
                    out.push(
                        div().type_style(Type::Small).text_color(theme.muted).child(tail.join(" · ")).into_any_element(),
                    );
                }
                for b in lines.broken {
                    out.push(
                        div()
                            .debug_selector(|| "rule-sheet-preview-broken".into())
                            .type_style(Type::Small)
                            .text_color(theme.warning)
                            .child(format!("This rule {b}."))
                            .into_any_element(),
                    );
                }
                out
            }
            (Counts::Failed(e), _) => vec![div()
                .debug_selector(|| "rule-sheet-preview-error".into())
                .type_style(Type::Small)
                .text_color(theme.error)
                .child(format!("Couldn't preview: {e}"))
                .into_any_element()],
            _ => vec![div().type_style(Type::Small).text_color(theme.muted).child(copy::COUNTING).into_any_element()],
        };
        div()
            .debug_selector(|| "rule-sheet-preview".into())
            .flex()
            .flex_col()
            .gap(px(6.0))
            .p(px(12.0))
            .rounded(px(8.0))
            .bg(theme.background)
            .children(body)
            .into_any_element()
    }
}

/// A label's color dot.
fn swatch(color: Hsla) -> gpui::Div {
    // A hairline edge, so a white label's dot shows on a pale chip.
    div().flex_none().size(px(8.0)).rounded_full().bg(color).border_1().border_color(gpui::black().opacity(0.2))
}

impl Render for RuleSheet {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(cx).opaque();
        let b = &self.builder;
        let name_focused = self.name.read(cx).focus_handle(cx).is_focused(window);
        let name = div().w(px(300.0)).child(
            controls::field(
                div().flex_1().min_w_0().child(Input::new(&self.name).appearance(false).h_full().px_0().text_color(theme.form_text)),
                name_focused,
                &theme,
            )
            .debug_selector(|| "rule-sheet-name".into()),
        );
        let enabled = b.draft().enabled;
        let switch = controls::settings_switch("rule-sheet-enabled", enabled, self.enabled_focus.is_focused(window), None, &theme);
        let toggle = div()
            .id("rule-sheet-enabled-toggle")
            .debug_selector(|| "rule-sheet-enabled-toggle".into())
            .role(Role::Switch)
            .aria_label(copy::ON)
            .aria_selected(enabled)
            .flex()
            .items_center()
            .gap(px(8.0))
            .cursor_pointer()
            .track_focus(&self.enabled_focus)
            .child(div().type_style(Type::BaseMedium).text_color(theme.text_loud).child(copy::ON))
            .child(switch)
            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                let on = !this.builder.draft().enabled;
                this.builder.set_enabled(on);
                this.changed(false, window, cx);
            }));
        let labelled = |label: &'static str, control: AnyElement| {
            div()
                .flex()
                .flex_col()
                .gap(px(6.0))
                .child(div().type_style(Type::BaseMedium).text_color(theme.text_loud).child(label))
                .child(control)
        };
        let top = div()
            .flex()
            .items_end()
            .gap(px(16.0))
            .child(labelled(copy::NAME, name.into_any_element()))
            .child(labelled(copy::KIND, self.kind.clone().into_any_element()))
            .child(div().h(px(32.0)).flex().items_center().child(toggle));
        let creation = b.creation_line().map(|line| {
            div()
                .debug_selector(|| "rule-sheet-creation".into())
                .type_style(Type::Small)
                .text_color(theme.muted)
                .child(line)
        });
        let saving = b.saving();
        let edit_yaml = style::button("rule-sheet-edit-yaml", copy::EDIT_AS_YAML, ButtonKind::Ghost, ButtonSize::Base, false, &theme)
            .on_click(cx.listener(|_, _: &ClickEvent, _, cx| cx.emit(SheetEvent::EditYaml)));
        let cancel = style::button("rule-sheet-cancel", copy::CANCEL, ButtonKind::Ghost, ButtonSize::Base, false, &theme)
            .on_click(cx.listener(|_, _: &ClickEvent, _, cx| cx.emit(SheetEvent::Cancel)));
        let save = if saving {
            style::disabled_button("rule-sheet-save", copy::SAVING, ButtonKind::Primary, ButtonSize::Base, &theme)
        } else {
            style::button("rule-sheet-save", copy::SAVE, ButtonKind::Primary, ButtonSize::Base, false, &theme)
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.save(cx)))
        };
        let footer = div()
            .flex()
            .items_center()
            .justify_between()
            .child(edit_yaml)
            .child(div().flex().gap(px(8.0)).child(cancel).child(save));
        let error = b.error().map(str::to_string);
        let dialog = ui::form_dialog("rule-sheet", b.title(), copy::SAVE, &theme)
            .width(SHEET_W)
            .description(b.help())
            .scroll(&self.scroll)
            .child(top)
            .children(self.grant_callout(&theme, cx))
            .child(self.conditions(&theme, cx))
            .children(self.attrs(&theme))
            .children(creation)
            .child(self.preview(&theme))
            .error(error)
            .footer(footer);
        div()
            .id("rule-sheet-root")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|_, e: &KeyDownEvent, _, cx| {
                if e.keystroke.key == "escape" {
                    cx.emit(SheetEvent::Cancel);
                }
            }))
            .child(dialog)
    }
}
