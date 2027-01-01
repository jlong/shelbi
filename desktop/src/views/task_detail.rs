//! The task pane: an issue's properties and its Markdown body, floating over
//! the right of the main area, after the Figma Task pane frames (In progress
//! 2172:722, Ready to start 2573:10737).
//!
//! The pane's chrome is the shared floating pane ([`super::floating_pane`],
//! the job sheet's too): it isn't modal, sits [`EDGE`](super::floating_pane::EDGE) in from the main
//! area's top, right and bottom at the user's width (640pt until they drag
//! its left edge; see [`super::pane_width`]), on an overlay layer over the
//! board. The board runs at its full width under the pane (it shows in the
//! pane's margins too), keeps its scroll and selection, and stays usable
//! where the pane doesn't cover it: a click on another card shows that card
//! here. The pane is opaque in every window, with Figma's `shadow/hard` drop
//! over the board, and slides in from the right as it opens and back out
//! when it closes by any path ([`PaneMotion`]; Reduce Motion shows it in
//! place). The same pane shows over Review and Workspace (their More), drawn
//! by a floating board ([`IssuesView::open_task_over`]).
//!
//! Inside, a 12pt-cornered canvas with a divider edge and the frame's drop
//! (gpui clips children to a rectangle, so the Header and the session area
//! round their own outer corners to match):
//! the Header (52pt, `Workflow / id`, More, Close), then a scroll of the
//! title (Desktop/Title), the Status / Workflow / Priority / Branch
//! properties (and, when the task has them, its tracker owner, dependencies
//! and pull request), a divider, the Markdown body, and the created /
//! updated dates. The task operations the old modal put on its action row
//! are in More ([`PaneAction`]) and keep their keys.
//!
//! Dragged wide (at [`SPLIT_W`](super::pane_width::SPLIT_W) or past it, by
//! the width it shows: [`PaneLayout`]), the details split
//! (`pane-responsive-props`): the title, body and dates scroll on the left,
//! and the same property table, in the same order with the same pickers,
//! sits in a [`SIDE_W`] column on the right behind its own divider, the way
//! Linear's issue view has it. The column has height to spare but not
//! width, so each label sits on its own line over its value
//! (`pane-side-props-stacked`), the value the column's full width. Only the details split: the Header and the
//! session area stay full width. The switch follows a drag of the edge
//! live, and a reader in the body keeps their line across it
//! ([`body_probe`]).
//!
//! The PR property is the task's pull request: its number links to the page
//! (`p` opens it too, and More has it), then its state and CI when known
//! (`task-pr-metadata`).
//!
//! Status, Workflow and Priority are edited in place, with no edit mode
//! (`dt-task-inline-properties`): each value is the Button at Small in the
//! Ghost style, and a click (or Tab to it, then Enter) opens a picker
//! anchored under it of what the task can be set to now
//! (`shelbi_app::task_properties`): the workflow's statuses with their
//! glyphs, the configured workflows, the places in the status's queue. A
//! choice is sent at once as the board's own command (a move runs the
//! workflow's gates), the value shows where it is headed while it settles,
//! and a refusal shows under the title. Branch is selectable text, and More
//! copies it.
//!
//! The title and the body are edited where they're read, with no edit mode
//! ([`super::doc_editor`], `dt-task-wysiwyg-editor`): a click puts the caret
//! in the formatted text. Both work on the issue's draft
//! (`shelbi_app::issue_edit`), which saves itself a moment after typing
//! stops (Cmd+S saves at once; leaving the field, Esc and Close save too,
//! never reverting). More > Edit description (`e`, the palette's Edit) puts
//! the keys in the body. A quiet line under the title says where the save
//! stands, with Retry for a failed one and both choices for a change made
//! elsewhere at the same place.
//!
//! A task an agent is working shows that agent's live session at the
//! pane's bottom (`dt-task-pane-session`, [`super::pane_session`]): a 17pt
//! resize handle under the details (a 32 x 4 grip, dragged, or ↑ / ↓ once
//! it has the keys, ⌥↑ / ⌥↓ from the pane), then the 356pt session area: a
//! 44pt header with the workspace's state glyph, its name and Open
//! Workspace, over the terminal itself. The details and the terminal
//! scroll on their own. An idle task's details fill the pane.
//!
//! Loading, a task no longer on the board, and a board that failed to read
//! show in the same shell.

use gpui::{
    canvas, deferred, div, prelude::*, px, AnyElement, ClickEvent, Context, CursorStyle, Div, ElementId, KeyDownEvent,
    MouseButton, MouseDownEvent, ScrollHandle, SharedString, Stateful,
};
use gpui_kit::base::TextView;
use shelbi_app::issue_edit::{Field, Resolution, SaveStatus};
use shelbi_app::task_session::{TaskSession, TaskSessionState};
use shelbi_app::TaskDetailModel;
use shelbi_core::StatusCategory;
use shelbi_state::keymap::PopoverAction;

use super::board_state::{BoardState, Intent, Mode, PaneAction, PaneProperties, Property, PropertyRow};
use super::floating_pane::{
    self, header_button, property_beside, property_label, property_over, property_value, value_text, wrapping_value_text,
    PaneIds, INSET, RADIUS,
};
use super::pane_width::{keep_body_line, PaneLayout, SIDE_W};
use super::issues::IssuesView;
use super::pane_session::PaneSession;
use super::pane_split::{GRIP_H, GRIP_RADIUS, GRIP_W, HANDLE_H, SESSION_H, SESSION_HEADER_H};
use super::sidebar::{render_glyph, review_glyph, workspace_glyph};
use super::task_panel;
use super::tab_bar::CONTEXT_GAP;
use super::workflow_editor::{dropdown, menu_dropdown, MENU_W};
use crate::assets::{heroicon, icons};
use crate::elements::edge_drag;
use crate::elements::placed::{placed, MenuScroll};
use crate::elements::terminal::metrics::PRIMARY_FAMILY;
use crate::theme::style::{self, ButtonContent, ButtonKind, ButtonSize, Type, Typography};
use crate::theme::Theme;

pub use super::floating_pane::PaneMotion;


/// What the pane shows.
pub enum PaneContent<'a> {
    Task(&'a TaskDetailModel),
    /// The board hasn't read the task yet.
    Loading,
    /// The board has read, and the task isn't on it.
    Missing,
    /// The board's read failed.
    Failed(String),
}

/// What the pane shows, kept by the view while a closed pane slides out.
pub enum PaneSnapshot {
    Task(Box<TaskDetailModel>),
    Loading,
    Missing,
    Failed(String),
}

impl PaneSnapshot {
    pub fn content(&self) -> PaneContent<'_> {
        match self {
            PaneSnapshot::Task(d) => PaneContent::Task(d),
            PaneSnapshot::Loading => PaneContent::Loading,
            PaneSnapshot::Missing => PaneContent::Missing,
            PaneSnapshot::Failed(e) => PaneContent::Failed(e.clone()),
        }
    }
}

/// The pane for task `id`, on its overlay layer over the main area.
pub fn render(
    view: &IssuesView,
    id: &str,
    content: PaneContent<'_>,
    motion: PaneMotion,
    theme: &Theme,
    cx: &mut Context<IssuesView>,
) -> AnyElement {
    // The pane floats over what it covers (the board, or a live session
    // over Review and Workspace), so it is solid: on a translucent window
    // the board would otherwise show through it. It is part of the main
    // area, on that surface.
    let theme = &theme.solid();
    let title = match &content {
        PaneContent::Task(d) => format!("{} / {}", workflow_label(&d.workflow_name), d.id),
        _ => format!("Task / {id}"),
    };
    let body: AnyElement = match content {
        PaneContent::Task(d) => {
            let details = details(view, d, theme, cx);
            match view.pane_session.as_ref().and_then(|p| p.attached().map(|s| (p, s.clone()))) {
                Some((p, session)) => with_session(details, p, &session, theme, cx),
                None => details.into_any_element(),
            }
        }
        PaneContent::Loading => state_note(theme, "Loading the task…", None).into_any_element(),
        PaneContent::Missing => {
            state_note(theme, "This task is no longer on the board.", Some("It may have been deleted or archived.".into()))
                .into_any_element()
        }
        PaneContent::Failed(e) => {
            state_note(theme, "The board couldn't be read.", Some(e)).into_any_element()
        }
    };
    let header = header(view, title, theme, cx);
    floating_pane::render(&view.pane_frame, IDS, motion, header, body, |pane, cx| view.pane_focus(pane, cx), theme, cx)
}

/// The task pane's ids: tests and the visual check find it by them.
const IDS: PaneIds = PaneIds {
    pane: "task-pane",
    closing: "task-pane-closing",
    resize: "task-pane-resize",
    inert: "task-pane-inert",
    slide_in: "task-pane-in",
    slide_out: "task-pane-out",
};

/// A workflow's name as the pane spells it (`task` → `Task`).
fn workflow_label(name: &str) -> String {
    let mut chars = name.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => "Task".to_string(),
    }
}

/// The Header: `Workflow / id`, then More and Close.
fn header(view: &IssuesView, title: String, theme: &Theme, cx: &mut Context<IssuesView>) -> Div {
    let km = view.state.keymaps();
    let close_hint = view.hint(km.popover.first_chord_for(PopoverAction::Close));
    let (menu_open, cursor) = match view.state.mode {
        Mode::PaneMenu { cursor } => (true, cursor),
        _ => (false, None),
    };
    // What the menu lists, read now (its rows are built while this view
    // renders, so they can't read it then).
    let rows = match (menu_open, view.state.detail_id()) {
        (true, Some(id)) => menu_rows(view, id),
        _ => Vec::new(),
    };
    view.pane_menu_scroll.follow(cursor);
    let scroll = view.pane_menu_scroll.clone();
    let more = menu_dropdown(
        menu_open,
        &view.pane_menu_anchor,
        "pane-menu",
        header_button("pane-more", icons::ELLIPSIS_VERTICAL, menu_open, theme).tooltip(style::tooltip("More")),
        move |cx| menu_items("pane-menu", rows, cursor, scroll, BoardState::choose_pane_action, cx),
        style::MENU_WIDTH,
        true,
        |this: &mut IssuesView, cx| {
            this.state.toggle_pane_menu();
            cx.notify();
        },
        |this: &mut IssuesView, _| {
            if matches!(this.state.mode, Mode::PaneMenu { .. }) {
                this.state.close_overlay();
            }
        },
        cx,
    );
    let close = header_button("pane-close", icons::X_MARK, false, theme)
        .tooltip(style::tooltip(format!("Close ({close_hint})")))
        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.close_pane(cx)));
    floating_pane::header("pane-heading", title, vec![more.into_any_element(), close.into_any_element()], theme)
}

/// A card's context menu (a right-click on the card), while it is open: the
/// More menu's rows for that card, drawn as the More menu draws them, at
/// the pointer and over everything (`deferred`). A press outside it closes
/// it and goes no further.
pub(super) fn render_card_menu(view: &IssuesView, cx: &mut Context<IssuesView>) -> Option<AnyElement> {
    let Mode::CardMenu { id, cursor } = &view.state.mode else {
        view.card_menu_scroll.follow(None);
        return None;
    };
    let rows = menu_rows(view, id);
    view.card_menu_scroll.follow(*cursor);
    let theme = Theme::of(cx);
    let items = menu_items("card-menu", rows, *cursor, view.card_menu_scroll.clone(), BoardState::choose_card_action, cx);
    let menu = placed(&view.card_menu_anchor, style::menu_panel("card-menu", style::MENU_WIDTH, &theme).children(items))
        .gap(CONTEXT_GAP)
        .on_dismiss(cx.listener(|this, _: &MouseDownEvent, _, cx| {
            if matches!(this.state.mode, Mode::CardMenu { .. }) {
                this.state.close_overlay();
                this.needs_focus = true;
                cx.notify();
            }
        }));
    Some(deferred(menu).with_priority(1).into_any_element())
}

/// Task `id`'s action rows, as both its menus list them: the one list
/// ([`BoardState::actions`]), each row's label, key and refusal.
fn menu_rows(view: &IssuesView, id: &str) -> Vec<MenuRow> {
    view.state
        .actions(id)
        .into_iter()
        .map(|a| MenuRow {
            action: a,
            label: view.state.pane_action_label(id, a),
            hint: action_hint(view, a),
            refusal: view.state.action_refusal(id, a),
        })
        .collect()
}

/// One row of the More menu (or a card's context menu), read while the
/// view renders.
struct MenuRow {
    action: PaneAction,
    label: &'static str,
    hint: String,
    /// Why it can't run now: drawn dimmed, with this on hover.
    refusal: Option<String>,
}

/// An action menu's rows in one scroll (the More menu's, a card menu's):
/// each action and the key that does the same, the keyboard's row kept in
/// view (`scroll` follows it). Delete comes last, under a rule, in the
/// danger color. Rows are `<prefix>-<slug>`; a click runs `choose` on its
/// row.
fn menu_items(
    prefix: &'static str,
    rows: Vec<MenuRow>,
    cursor: Option<usize>,
    scroll: MenuScroll,
    choose: fn(&mut BoardState, usize) -> Vec<Intent>,
    cx: &mut Context<IssuesView>,
) -> Vec<AnyElement> {
    let theme = Theme::of(cx).opaque();
    let mut items: Vec<AnyElement> = Vec::new();
    for (ix, row) in rows.into_iter().enumerate() {
        let danger = row.action == PaneAction::Delete;
        if danger && ix > 0 {
            items.push(style::menu_divider(&theme).debug_selector(move || format!("{prefix}-rule")).into_any_element());
        }
        let id = format!("{prefix}-{}", row.action.slug());
        let base = match &row.refusal {
            Some(why) => style::disabled_menu_item(id, &theme).tooltip(style::tooltip(why.clone())),
            None => style::menu_item(id, cursor == Some(ix), &theme).on_click(cx.listener(
                move |this, _: &ClickEvent, window, cx| {
                    let intents = choose(&mut this.state, ix);
                    this.apply_intents(intents, window, cx);
                    cx.notify();
                },
            )),
        };
        let base = if danger { base.text_color(theme.error) } else { base };
        items.push(
            base.child(div().flex_1().min_w_0().truncate().child(row.label))
                .child(div().flex_none().type_style(Type::XSmall).text_color(theme.muted).child(row.hint))
                .into_any_element(),
        );
    }
    vec![div()
        .id(SharedString::from(format!("{prefix}-scroll")))
        .flex()
        .flex_col()
        .overflow_y_scroll()
        .track_scroll(scroll.handle())
        .children(items)
        .into_any_element()]
}

/// A loading, missing or failed pane's note, at the content's inset.
fn state_note(theme: &Theme, title: &'static str, detail: Option<String>) -> Div {
    div()
        .debug_selector(|| "pane-state".into())
        .flex()
        .flex_col()
        .gap(px(8.0))
        .p(px(INSET))
        .child(div().type_style(Type::BaseMedium).text_color(theme.text_loud).child(title))
        .children(detail.map(|d| div().type_style(Type::Small).text_color(theme.muted).child(d)))
}

/// A loaded task: the scrolling details.
fn details(view: &IssuesView, d: &TaskDetailModel, theme: &Theme, cx: &mut Context<IssuesView>) -> Stateful<Div> {
    let pending = view.state.pending(&d.id).map(|p| p.label.clone());
    let notice = view.state.notice(&d.id).map(str::to_string);
    // The title and body are their editors, read and typed into in place
    // (each shows the draft while there is one).
    let editors = view.pane_editors.as_ref().filter(|e| e.id == d.id);

    let title = div()
        .debug_selector(|| "pane-title".into())
        .w_full()
        .min_w_0()
        .type_style(Type::Title)
        .text_color(theme.text_loud)
        .map(|t| match editors {
            Some(e) => t.child(e.title.clone()),
            None => t.child(d.title.clone()),
        });

    let save_row = save_row(view, &d.id, theme, cx);
    let status_rows = (pending.is_some() || notice.is_some() || save_row.is_some()).then(|| {
        div()
            .flex()
            .flex_col()
            .gap_1()
            .children(save_row)
            .when_some(pending, |d, p| d.child(div().type_style(Type::XSmall).text_color(theme.muted).child(p)))
            .when_some(notice, |d, n| {
                d.child(
                    div()
                        .flex()
                        .flex_row()
                        .items_start()
                        .gap_1()
                        .type_style(Type::XSmall)
                        .text_color(theme.error)
                        .child(heroicon(icons::EXCLAMATION_TRIANGLE).text_color(theme.error))
                        .child(n),
                )
            })
    });

    let layout = view.pane_layout();
    let properties = properties(view, d, layout, theme, cx);

    let body = div()
        .debug_selector(|| "pane-body".into())
        .relative()
        .w_full()
        .min_w_0()
        .children(editors.map(|e| e.body.clone()))
        .child(body_probe(&d.id, layout, &view.detail_scroll, cx));

    let dates = div()
        .debug_selector(|| "pane-dates".into())
        .type_style(Type::XSmall)
        .text_color(theme.muted)
        .child(format!("Created {}  ·  Updated {}", short_date(&d.created), short_date(&d.updated)));

    let heading = div()
        .flex()
        .flex_col()
        .gap(px(16.0))
        .w_full()
        .min_w_0()
        .child(title)
        .children(status_rows);

    let scroll = div()
        .id("pane-scroll")
        .debug_selector(|| "pane-scroll".into())
        .flex_1()
        .min_h_0()
        .overflow_y_scroll()
        .track_scroll(&view.detail_scroll);
    let column = div().flex().flex_col().gap(px(INSET)).p(px(INSET)).w_full().min_w_0();
    match layout {
        // The frame's: the properties under the title, a divider, the body.
        PaneLayout::Stacked => scroll.w_full().child(
            column
                .child(heading.child(properties))
                .child(div().flex_none().h(px(1.0)).w_full().bg(theme.divider))
                .child(body)
                .child(dates),
        ),
        // The title and body take the room the properties' column leaves,
        // and each side scrolls on its own (a long body leaves the
        // properties in view). The dates stay under the body, as stacked.
        PaneLayout::Split => div()
            .id("pane-details")
            .debug_selector(|| "pane-details".into())
            .flex()
            .flex_row()
            .flex_1()
            .min_h_0()
            .w_full()
            .child(scroll.min_w_0().h_full().child(column.child(heading).child(body).child(dates)))
            .child(
                div()
                    .id("pane-side")
                    .debug_selector(|| "pane-side".into())
                    .flex_none()
                    .w(px(SIDE_W))
                    .h_full()
                    .border_l_1()
                    .border_color(theme.divider)
                    .overflow_y_scroll()
                    .child(div().flex().flex_col().p(px(INSET)).w_full().min_w_0().child(properties)),
            ),
    }
}

/// Measures where task `id`'s body starts in the details' scroll, and when
/// the layout has changed since it last did on the same task (a drag across the breakpoint, a
/// window that shrank the pane) keeps a reader in the body on their line
/// ([`keep_body_line`]): the scroll moves with the body, and the pane
/// repaints at the kept place.
fn body_probe(id: &str, layout: PaneLayout, scroll: &ScrollHandle, cx: &mut Context<IssuesView>) -> impl IntoElement {
    let this = cx.entity().downgrade();
    let id = id.to_string();
    let scroll = scroll.clone();
    canvas(
        move |bounds, _, cx| {
            let viewport = scroll.bounds();
            let mut offset = scroll.offset();
            let top = (bounds.origin.y - viewport.origin.y - offset.y).as_f32();
            let _ = this.update(cx, |this, cx| {
                let now = BodyAnchor { id: id.clone(), layout, top };
                if let Some(BodyAnchor { id: was_id, layout: was, top: was_top }) = this.body_anchor.replace(now) {
                    if was_id == id && was != layout {
                        let kept = keep_body_line(offset.y.as_f32(), scroll.max_offset().y.as_f32(), was_top, top);
                        if kept != offset.y.as_f32() {
                            offset.y = px(kept);
                            scroll.set_offset(offset);
                            cx.notify();
                        }
                    }
                }
            });
        },
        |_, _, _, _| {},
    )
    .absolute()
    .top_0()
    .left_0()
    .size_full()
}

/// Where the pane's body started in the details' scroll at the last paint,
/// and in which layout.
pub struct BodyAnchor {
    id: String,
    layout: PaneLayout,
    top: f32,
}

/// The details over the task's live session: the details' scroll, the
/// resize handle, and the session area, in the column under the Header
/// (measured for the drag and the clamp).
fn with_session(
    details: Stateful<Div>,
    p: &PaneSession,
    session: &TaskSession,
    theme: &Theme,
    cx: &mut Context<IssuesView>,
) -> AnyElement {
    let session_h = p.bounds.map_or(SESSION_H, |b| p.split.session_height(b.size.height.as_f32()));
    let this = cx.entity().downgrade();
    div()
        .id("pane-split")
        .debug_selector(|| "pane-split".into())
        .relative()
        .flex()
        .flex_col()
        .flex_1()
        .min_h_0()
        .w_full()
        .child(details)
        .child(split_handle(p, theme, cx))
        .child(
            div()
                .id("pane-session")
                .debug_selector(|| "pane-session".into())
                .flex()
                .flex_col()
                .flex_none()
                .h(px(session_h))
                .w_full()
                .overflow_hidden()
                // The pane's bottom corners, which this fills.
                .rounded_b(px(RADIUS))
                // The pane's canvas, which the terminal sits on too
                // ([`super::pane_session`]).
                .bg(theme.canvas)
                .child(session_header(session, theme, cx))
                .child(div().flex().flex_1().min_h_0().w_full().child(p.view().clone())),
        )
        // Measures the column for the drag and the clamp; repaints once
        // when its size first becomes known or changes.
        .child(
            canvas(
                move |bounds, _, cx| {
                    let _ = this.update(cx, |this, cx| {
                        if let Some(p) = this.pane_session.as_mut() {
                            if p.bounds != Some(bounds) {
                                p.bounds = Some(bounds);
                                cx.notify();
                            }
                        }
                    });
                },
                |_, _, _, _| {},
            )
            .absolute()
            .size_full(),
        )
        .child(edge_drag::follow(
            "pane-split-edge",
            p.drag.is_some().then_some(CursorStyle::ResizeUpDown),
            |this: &mut IssuesView| this.pane_session.as_ref().is_some_and(|p| p.drag.is_some()),
            |this, to, _, cx| {
                if let Some(p) = this.pane_session.as_mut() {
                    if let (Some(grab), Some(b)) = (p.drag, p.bounds) {
                        p.split.drag_to((to.y - b.origin.y).as_f32() - grab, b.size.height.as_f32());
                        cx.notify();
                    }
                }
            },
            |this, cx| {
                if let Some(p) = this.pane_session.as_mut() {
                    p.drag = None;
                }
                cx.notify();
            },
            cx,
        ))
        .into_any_element()
}

/// The resize handle (Figma 2570:10583): a 17pt band with the 1pt divider
/// at its foot and the 32 x 4 grip centered over it. Drag it, or give it the
/// keys (a click) and step it with ↑ / ↓.
fn split_handle(p: &PaneSession, theme: &Theme, cx: &mut Context<IssuesView>) -> Stateful<Div> {
    let grip = if p.drag.is_some() { theme.icon } else { theme.divider };
    let hover = theme.icon;
    div()
        .id("pane-split-handle")
        .debug_selector(|| "pane-split-handle".into())
        .group("pane-split-handle")
        .track_focus(&p.handle_focus)
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .h(px(HANDLE_H))
        .w_full()
        .border_b_1()
        .border_color(theme.divider)
        .cursor(CursorStyle::ResizeUpDown)
        .focus(|s| s.bg(theme.background_hover))
        .tooltip(style::tooltip(if crate::keys::MAC {
            "Drag to resize the session (⌥↑ ⌥↓)"
        } else {
            "Drag to resize the session (Alt+↑ Alt+↓)"
        }))
        .child(
            div()
                .w(px(GRIP_W))
                .h(px(GRIP_H))
                .rounded(px(GRIP_RADIUS))
                .bg(grip)
                .group_hover("pane-split-handle", move |s| s.bg(hover)),
        )
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|this, ev: &MouseDownEvent, window, cx| {
                if let Some(p) = this.pane_session.as_mut() {
                    p.drag = Some(p.bounds.map_or(0.0, |b| {
                        (ev.position.y - b.origin.y).as_f32() - p.split.handle_middle(b.size.height.as_f32())
                    }));
                    window.focus(&p.handle_focus, cx);
                }
                window.prevent_default();
                cx.stop_propagation();
                cx.notify();
            }),
        )
        .on_key_down(cx.listener(|this, ev: &KeyDownEvent, _, cx| {
            let m = &ev.keystroke.modifiers;
            if m.platform || m.control || m.shift {
                return;
            }
            let stepped = match ev.keystroke.key.as_str() {
                "up" => this.step_split(true, cx),
                "down" => this.step_split(false, cx),
                _ => false,
            };
            if stepped {
                cx.stop_propagation();
            }
        }))
}

/// The session's header (Figma 2570:10586): 44pt, 12pt in, the workspace's
/// state glyph and name, then Open Workspace (Small, Default) at the
/// trailing edge, over a divider.
fn session_header(session: &TaskSession, theme: &Theme, cx: &mut Context<IssuesView>) -> Div {
    let glyph = match session.state {
        TaskSessionState::Workspace(badge) => workspace_glyph(badge, theme),
        TaskSessionState::Review(state) => review_glyph(state, theme),
    };
    let open = style::content_button(
        "pane-open-workspace",
        ButtonContent::label("Open Workspace"),
        ButtonKind::Secondary,
        ButtonSize::Small,
        false,
        theme,
    )
    .tooltip(style::tooltip(if session.is_review() { "Open the review" } else { "Open the workspace" }))
    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.open_session_workspace(cx)));
    div()
        .debug_selector(|| "pane-session-header".into())
        .flex()
        .flex_row()
        .flex_none()
        .items_center()
        .gap(px(8.0))
        .h(px(SESSION_HEADER_H))
        .w_full()
        .px(px(12.0))
        .border_b_1()
        .border_color(theme.divider)
        .child(div().flex().flex_none().items_center().child(render_glyph(glyph)))
        .child(
            div()
                .debug_selector(|| "pane-session-name".into())
                .min_w_0()
                .truncate()
                .type_style(Type::BaseMedium)
                .text_color(theme.text_loud)
                .child(session.workspace.clone()),
        )
        .child(div().flex_1())
        .child(open)
}

/// The property table: Status, Workflow, Priority, the estimate while the
/// issue has one, and Branch, then the task's tracker owner, dependencies and
/// pull request where it has them.
fn properties(
    view: &IssuesView,
    d: &TaskDetailModel,
    layout: PaneLayout,
    theme: &Theme,
    cx: &mut Context<IssuesView>,
) -> Div {
    let mut rows = div()
        .debug_selector(|| "pane-properties".into())
        .flex()
        .flex_col()
        .gap(px(match layout {
            PaneLayout::Stacked => 6.0,
            // Wider than a label's gap over its value, so each pair reads
            // as one.
            PaneLayout::Split => 12.0,
        }))
        .w_full()
        .min_w_0();
    let shown = view.state.pane_properties(&d.id).unwrap_or_else(|| PaneProperties {
        status_name: d.status_name.clone(),
        category: d.category,
        workflow_name: d.workflow_name.clone(),
        queue: None,
        pending: None,
    });
    let priority = match shown.queue {
        Some(q) => format!("{} in queue", q.position),
        None => "Done".to_string(),
    };
    let values = [
        (Property::Status, "Status", Some(shown.category), shown.status_name.clone()),
        (Property::Workflow, "Workflow", None, workflow_label(&shown.workflow_name)),
        (Property::Priority, "Priority", None, priority),
    ];
    for (property, label, icon, value) in values {
        let pending = shown.pending == Some(property);
        let value = value_picker(view, property, icon, value, pending, theme, cx);
        rows = rows.child(property_at(layout, theme, property.slug(), label, value));
    }
    // The estimate, while the issue has one: `2h · 1h 12m elapsed (60%)`,
    // in the warning color once overdue. Read against the clock at this
    // paint, so it advances as the board repaints.
    if let Some(est) = d.estimate {
        let progress = est.progress(chrono::Utc::now());
        let color = if progress.overdue() { theme.warning } else { theme.foreground };
        rows = rows.child(property_at(
            layout,
            theme,
            "estimate",
            "Estimate",
            value_text(theme)
                .debug_selector(|| "pane-estimate".into())
                .text_color(color)
                .child(progress.label()),
        ));
    }
    rows = rows.child(property_at(
        layout,
        theme,
        "branch",
        "Branch",
        match &d.branch {
            // Selectable and copyable (More copies it too); not an editor:
            // the branch is derived, and made when work starts.
            Some(b) => value_text(theme)
                .debug_selector(|| "pane-branch".into())
                .font_family(PRIMARY_FAMILY)
                .text_size(px(12.0))
                .line_height(px(18.0))
                .text_color(theme.foreground)
                .child(TextView::markdown(ElementId::Name(SharedString::from(format!("branch-{}", d.id))), plain(b)).selectable(true)),
            None => value_text(theme).text_color(theme.muted).child("Created when work starts"),
        },
    ));
    // What its agent runs, while a slot holds the issue: the session, to copy,
    // over what a relaunch does with it.
    if let Some(session) = &d.agent_session {
        let id = ElementId::Name(SharedString::from(format!("session-{}", d.id)));
        let name = text_value(layout, theme)
            .debug_selector(|| "pane-session".into())
            .child(TextView::markdown(id, plain(&session.name())).selectable(true));
        let relaunch = text_value(layout, theme)
            .debug_selector(|| "pane-session-relaunch".into())
            .text_color(theme.muted)
            .child(session.relaunch.label());
        let value = div().flex().flex_col().min_w_0().child(name).child(relaunch);
        rows = rows.child(property_at(layout, theme, "session", "Session", value));
    }
    // Tracker ownership, on a remote tracker only: whose the issue is, and for
    // one that isn't the user's, how to claim it (Start isn't offered).
    if let Some(owner) = &d.tracker_owner {
        let text = match shelbi_app::view::owner_note(&d.id, owner) {
            None => "Me".to_string(),
            Some(note) => format!("{}  ·  {note}", owner.label()),
        };
        rows = rows.child(property_at(layout, theme, "owner", "Owner", text_value(layout, theme).child(text)));
    }
    if !d.depends_on.is_empty() {
        let deps = d.depends_on.iter().map(dep_text).collect::<Vec<_>>().join(", ");
        let label = if d.blocked { "Blocked by" } else { "Depends on" };
        let value = text_value(layout, theme).debug_selector(|| "pane-deps".into()).child(deps);
        rows = rows.child(property_at(layout, theme, "deps", label, value));
    }
    if let Some(reason) = &d.board_reason {
        rows = rows.child(board_reason(view, reason, layout, theme, cx));
    }
    if let Some(pr) = &d.pr {
        let mut link = task_panel::pr_link("pr-link", pr, false, theme);
        if let Some(url) = pr.url.clone() {
            link = link.on_click(move |_, _, cx| cx.open_url(&url));
        }
        rows = rows.child(property_at(
            layout,
            theme,
            "pr",
            "PR",
            div().flex().flex_row().items_center().min_w_0().px(px(8.0)).child(
                // In the side column, the CI goes under the number and state
                // when they don't all fit on one line, rather than cut off.
                task_panel::pr_value(link, pr, theme)
                    .when(layout == PaneLayout::Split, |d| d.flex_1().flex_wrap().gap_y(px(2.0))),
            ),
        ));
    }
    rows
}

/// The Board property (`Plans/tracker-matching-rules.md` §5): why the issue
/// is on the board, in the warning color while it's held, and a Why toggle
/// that opens each rule's conditions under it, aligned in the mono face as
/// `shelbi issue why` prints them.
fn board_reason(
    view: &IssuesView,
    reason: &shelbi_app::view::BoardReason,
    layout: PaneLayout,
    theme: &Theme,
    cx: &mut Context<IssuesView>,
) -> Div {
    let open = view.state.why_open();
    let color = if reason.held { theme.warning } else { theme.foreground };
    let line = text_value(layout, theme)
        .debug_selector(|| "pane-board-reason".into())
        .text_color(color)
        .child(reason.line.clone());
    let mut value = div().flex().flex_col().min_w_0().gap(px(4.0)).child(line);
    if !reason.rows.is_empty() {
        let toggle = style::button_base("pane-board-why", ButtonKind::Ghost, ButtonSize::Small, false, theme)
            .debug_selector(|| "pane-board-why".into())
            .child(if open { "Hide why" } else { "Why" })
            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                this.state.toggle_why();
                cx.notify();
            }));
        value = value.child(div().flex().flex_row().child(toggle));
    }
    if open && !reason.rows.is_empty() {
        let mut text = shelbi_core::matching::render_rows(&reason.rows);
        if let Some(attrs) = &reason.attrs {
            text.push_str(&format!("  {attrs}\n"));
        }
        value = value.child(
            div()
                .debug_selector(|| "pane-board-trace".into())
                .px(px(8.0))
                .font_family(PRIMARY_FAMILY)
                .text_size(px(12.0))
                .line_height(px(18.0))
                .text_color(theme.muted)
                .overflow_x_hidden()
                .children(text.lines().map(|l| div().whitespace_nowrap().child(l.to_string())).collect::<Vec<_>>()),
        );
    }
    property_at(layout, theme, "board", "Board", value)
}

/// A property as the pane's `layout` draws it: its label in the muted
/// column beside its value under the title (as the frame does), or on its
/// own line over its value in the side column, which has height to spare
/// but not width. `slug` names its selectors: `pane-row-<slug>`, and
/// `pane-label-<slug>` and `pane-value-<slug>` for its pieces.
fn property_at(
    layout: PaneLayout,
    theme: &Theme,
    slug: &'static str,
    label: &'static str,
    value: impl IntoElement,
) -> Div {
    let label = property_label(theme, label).debug_selector(move || format!("pane-label-{slug}"));
    let value = property_value(value).debug_selector(move || format!("pane-value-{slug}"));
    match layout {
        PaneLayout::Stacked => property_beside(label, value),
        PaneLayout::Split => property_over(label, value),
    }
    .debug_selector(move || format!("pane-row-{slug}"))
}

/// A prose value (the owner, the dependencies): cut off beside its label,
/// wrapped to the side column's width under it.
fn text_value(layout: PaneLayout, theme: &Theme) -> Div {
    match layout {
        PaneLayout::Stacked => value_text(theme),
        PaneLayout::Split => wrapping_value_text(theme),
    }
}

/// A property's value as the frames draw it (`2565:13093`): the Button at
/// Small in the Ghost style, the status glyph for Status, the value and the
/// chevron, opening its picker under it. It draws Select while the picker is
/// open, the focus ring while the keyboard is on it, and Disable when the
/// property can't change now (a change still unanswered, a done queue), with
/// the reason on hover. `pending` dims the value while a choice settles.
fn value_picker(
    view: &IssuesView,
    property: Property,
    icon: Option<StatusCategory>,
    value: String,
    pending: bool,
    theme: &Theme,
    cx: &mut Context<IssuesView>,
) -> AnyElement {
    let size = ButtonSize::Small;
    let id = SharedString::from(format!("pane-{}", property.slug()));
    let cursor = match view.state.mode {
        Mode::PropertyPicker { property: open, cursor } if open == property => Some(cursor),
        _ => None,
    };
    let open = cursor.is_some();
    let refusal = view.state.property_refusal(property).filter(|_| !open);
    let kind = if open { ButtonKind::Select } else { ButtonKind::Ghost };
    let c = style::button_colors(kind, theme);
    let face = |b: Stateful<Div>| {
        b.min_w_0()
            .children(icon.map(|cat| style::left_slot(size, style::status_icon(cat, theme))))
            .child(div().min_w_0().truncate().when(pending, |d| d.opacity(0.6)).child(value))
            .child(style::dropdown_slot(size, c.icon))
    };
    if let Some(why) = refusal {
        return face(style::disabled_button_base(id, kind, size, theme))
            .tooltip(style::tooltip(why))
            .into_any_element();
    }
    let focused = !open && view.state.pane_focus() == Some(property);
    let trigger = face(style::button_base(id, kind, size, focused, theme));
    // The rows, read now (they're built while this view renders).
    let rows: Vec<(PropertyRow, String, Option<String>)> = if open {
        view.state
            .property_rows(property)
            .into_iter()
            .map(|row| {
                let (label, hint) = row_text(&row);
                (row, label, hint)
            })
            .collect()
    } else {
        Vec::new()
    };
    let width = match property {
        Property::Priority => PRIORITY_MENU_W,
        Property::Status | Property::Workflow => MENU_W,
    };
    let scroll = view.picker_scroll.clone();
    dropdown(
        open,
        &view.property_anchor,
        "property-picker",
        trigger,
        move |cx| picker_rows(property, rows, cursor, scroll, cx),
        width,
        false,
        move |this: &mut IssuesView, cx| {
            this.state.toggle_property(property);
            this.scroll_picker_to_cursor();
            cx.notify();
        },
        move |this: &mut IssuesView, _| {
            if matches!(this.state.mode, Mode::PropertyPicker { property: p, .. } if p == property) {
                this.state.close_overlay();
            }
        },
        cx,
    )
    .into_any_element()
}

/// A picker's widest: the Priority picker names the task at each place.
const PRIORITY_MENU_W: f32 = 320.0;
/// The tallest a picker grows before it scrolls (ten rows).
const PICKER_MAX_H: f32 = 10.0 * 36.0 + 8.0;

/// A picker row's label and its muted hint.
fn row_text(row: &PropertyRow) -> (String, Option<String>) {
    match row {
        PropertyRow::Status(c) => (c.name.clone(), c.merge.then(|| "merges".to_string())),
        PropertyRow::Workflow(c) => (workflow_label(&c.name), c.default.then(|| "Default".to_string())),
        PropertyRow::Priority(c) => (c.position.to_string(), Some(c.occupant.clone().unwrap_or_else(|| "this task".to_string()))),
    }
}

/// A picker's rows in one scroll: the keyboard's row on the selection fill,
/// the current value checked, a row that can't be chosen dimmed with why on
/// hover.
fn picker_rows(
    property: Property,
    rows: Vec<(PropertyRow, String, Option<String>)>,
    cursor: Option<usize>,
    scroll: ScrollHandle,
    cx: &mut Context<IssuesView>,
) -> Vec<AnyElement> {
    let theme = Theme::of(cx).opaque();
    let items: Vec<AnyElement> = rows
        .into_iter()
        .enumerate()
        .map(|(ix, (row, label, hint))| {
            let id = format!("picker-{}-{ix}", property.slug());
            let refusal = row.refusal().map(str::to_string);
            let base = match &refusal {
                Some(why) => style::disabled_menu_row(id, &theme).tooltip(style::tooltip(why.clone())),
                None => style::menu_row(id, cursor == Some(ix), &theme).on_click(cx.listener(
                    move |this, _: &ClickEvent, window, cx| {
                        let intents = this.state.choose_property(property, ix);
                        this.apply_intents(intents, window, cx);
                        cx.notify();
                    },
                )),
            };
            let glyph = match &row {
                PropertyRow::Status(c) => Some(style::status_icon(c.category, &theme)),
                _ => None,
            };
            let check = row
                .current()
                .then(|| heroicon(icons::CHECK).text_color(theme.accent).debug_selector(move || format!("picker-current-{ix}")));
            base.children(glyph)
                .child(div().flex_none().child(label))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .type_style(Type::XSmall)
                        .text_color(theme.muted)
                        .children(hint),
                )
                .children(check)
                .into_any_element()
        })
        .collect();
    vec![div()
        .id("property-picker-scroll")
        .flex()
        .flex_col()
        .max_h(px(PICKER_MAX_H))
        .overflow_y_scroll()
        .track_scroll(&scroll)
        .children(items)
        .into_any_element()]
}

/// `text` as Markdown that shows it as typed: every ASCII punctuation mark
/// escaped (a branch name's `_`, `*` and `#`).
fn plain(text: &str) -> String {
    let mut out = String::with_capacity(text.len() * 2);
    for c in text.chars() {
        if c.is_ascii_punctuation() {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// Where task `id`'s draft save stands (none while nothing is unsaved), with
/// Retry for a failed save and both choices for a conflicting change.
fn save_row(view: &IssuesView, id: &str, theme: &Theme, cx: &mut Context<IssuesView>) -> Option<Div> {
    let save = view.state.save_status(id);
    let label = save.label()?;
    let alarm = matches!(save, SaveStatus::Failed(_) | SaveStatus::Invalid { .. } | SaveStatus::Conflict(_));
    let id = id.to_string();
    let row = div()
        .flex()
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap_2()
        .type_style(Type::XSmall)
        .text_color(if alarm { theme.error } else { theme.muted })
        .debug_selector(|| "pane-save-status".into())
        .child(label)
        .when(matches!(save, SaveStatus::Failed(_)), |row| {
            let id = id.clone();
            row.child(
                action(theme, "pane-save-retry", ButtonContent::label("Retry"), ButtonKind::Ghost).on_click(
                    cx.listener(move |this, _: &ClickEvent, window, cx| {
                        let intents = this.state.retry_save(&id);
                        this.apply_intents(intents, window, cx);
                        cx.notify();
                    }),
                ),
            )
        })
        .when(matches!(save, SaveStatus::Conflict(Field::Body | Field::Title)), |row| {
            let (mine, theirs) = (id.clone(), id.clone());
            row.child(
                action(theme, "pane-keep-mine", ButtonContent::label("Keep mine"), ButtonKind::Ghost)
                    .tooltip(style::tooltip("Save your version over the other change"))
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.state.resolve_conflict(&mine, Resolution::KeepMine);
                        cx.notify();
                    })),
            )
            .child(
                action(theme, "pane-take-theirs", ButtonContent::label("Use theirs"), ButtonKind::Ghost)
                    .tooltip(style::tooltip("Show the saved version; yours is set aside"))
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.state.resolve_conflict(&theirs, Resolution::TakeTheirs);
                        cx.notify();
                    })),
            )
        });
    Some(row)
}

/// A compact action under the body editor.
fn action(theme: &Theme, id: &'static str, content: ButtonContent, kind: ButtonKind) -> Stateful<Div> {
    style::content_button(id, content, kind, ButtonSize::XSmall, false, theme)
}

/// A `YYYY-MM-DD HH:MM UTC` stamp as the pane shows it: `Oct 26`, with the
/// year when it isn't this one. A stamp that doesn't parse shows as it is.
pub fn short_date(stamp: &str) -> String {
    short_date_in(stamp, this_year())
}

fn short_date_in(stamp: &str, this_year: i32) -> String {
    const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    let date = stamp.split_whitespace().next().unwrap_or(stamp);
    let mut parts = date.split('-');
    let (Some(y), Some(m), Some(d)) = (parts.next(), parts.next(), parts.next()) else {
        return stamp.to_string();
    };
    let (Ok(y), Ok(m), Ok(d)) = (y.parse::<i32>(), m.parse::<usize>(), d.parse::<u32>()) else {
        return stamp.to_string();
    };
    let Some(month) = m.checked_sub(1).and_then(|i| MONTHS.get(i)) else {
        return stamp.to_string();
    };
    if y == this_year {
        format!("{month} {d}")
    } else {
        format!("{month} {d}, {y}")
    }
}

/// The current UTC year.
fn this_year() -> i32 {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64);
    // Days since the epoch to a civil year (Howard Hinnant's algorithm).
    let z = secs.div_euclid(86_400) + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(month <= 2)) as i32
}

/// One dependency as the pane lists it: `id [status]`, a `✓` once it's
/// done (the TUI colors a done dependency green; the desktop is
/// monochrome, so the mark carries it), `[missing]` for a dependency the
/// board doesn't have.
fn dep_text(dep: &shelbi_app::view::DepBadge) -> String {
    match (&dep.status, dep.done) {
        (Some(status), true) => format!("{} [{status}] ✓", dep.id),
        (Some(status), false) => format!("{} [{status}]", dep.id),
        (None, _) => format!("{} [missing]", dep.id),
    }
}

/// The hint the More menu shows beside `action`.
pub(super) fn action_hint(view: &IssuesView, action: PaneAction) -> String {
    let km = view.state.keymaps();
    match action {
        PaneAction::MoveLeft => view.hint(km.popover.first_chord_for(PopoverAction::MoveLeft)),
        PaneAction::MoveRight => view.hint(km.popover.first_chord_for(PopoverAction::MoveRight)),
        PaneAction::OpenWorkspace => view.hint(km.popover.first_chord_for(PopoverAction::OpenWorkspace)),
        PaneAction::OpenPr => view.hint(km.popover.first_chord_for(PopoverAction::OpenPr)),
        PaneAction::Start => "s".into(),
        PaneAction::Assign => "a".into(),
        PaneAction::EditDescription => "e".into(),
        PaneAction::OpenInEditor => "⇧E".into(),
        PaneAction::CopyBranch | PaneAction::MoveHome => String::new(),
        // ⌘P where the pane is what prints (`keys.yaml`'s `global.print`).
        PaneAction::Print => view.hint(km.global.first_chord_for(shelbi_state::keymap::GlobalAction::Print)),
        PaneAction::Delete => crate::keys::app_label("super-backspace"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stamp_shows_its_month_and_day_and_an_old_one_its_year() {
        assert_eq!(short_date_in("2026-10-26 14:02 UTC", 2026), "Oct 26");
        assert_eq!(short_date_in("2026-01-03 00:00 UTC", 2026), "Jan 3");
        assert_eq!(short_date_in("2025-12-31 23:59 UTC", 2026), "Dec 31, 2025");
        assert_eq!(short_date_in("yesterday", 2026), "yesterday");
        assert_eq!(short_date_in("2026-13-01 00:00 UTC", 2026), "2026-13-01 00:00 UTC");
    }

    #[test]
    fn this_year_is_a_plausible_year() {
        assert!((2024..2200).contains(&this_year()));
    }

    #[test]
    fn a_branch_shows_as_typed() {
        assert_eq!(plain("jlong/my_task-1"), "jlong\\/my\\_task\\-1");
    }

    #[test]
    fn a_workflow_name_is_capitalized_for_the_header() {
        assert_eq!(workflow_label("task"), "Task");
        assert_eq!(workflow_label("Subtask"), "Subtask");
        assert_eq!(workflow_label(""), "Task");
    }
}
