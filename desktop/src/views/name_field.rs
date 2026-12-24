//! The field a tab's or a project's name is edited in, in place of the name
//! (a rename: a double click on it, or its context menu's Rename). It is drawn
//! where the name was, in the name's own type; the window owns its text and
//! what it saves (`app_rename.rs`).

use gpui::{div, prelude::*, px, Context, Div, Entity};
use gpui_kit::component::input::{Escape, Input, InputState};

use super::sidebar::{SidebarEvent, SidebarHost};
use crate::theme::style::{Type, Typography};
use crate::theme::Theme;

/// Where a name is edited: where it was double-clicked or right-clicked.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum NamePlace {
    /// On its tab.
    #[default]
    Tab,
    /// In the sidebar's header, which names the shown project.
    Header,
}

/// The field's height: it fits a tab's 40pt pill and the header's 28pt row.
const FIELD_H: f32 = 28.0;

/// The field, filling the room its row leaves it. Esc drops the edit; Return
/// and leaving the field are the window's, from the input's own events.
pub fn render<H: SidebarHost>(
    input: &Entity<InputState>,
    selector: &'static str,
    type_: Type,
    theme: &Theme,
    cx: &mut Context<H>,
) -> Div {
    div()
        .debug_selector(move || selector.into())
        .flex()
        .flex_1()
        .items_center()
        .min_w_0()
        .h(px(FIELD_H))
        .px(px(6.0))
        .rounded(px(4.0))
        .border_1()
        .border_color(theme.accent)
        .bg(theme.background)
        .child(
            div()
                .debug_selector(|| "name-field-text".into())
                .flex()
                .flex_1()
                .min_w_0()
                .h_full()
                .items_center()
                .child(
                    Input::new(input)
                        .appearance(false)
                        .px(px(0.0))
                        .py(px(0.0))
                        .h_full()
                        .type_style(type_),
                ),
        )
        .capture_action(cx.listener(|this, _: &Escape, window, cx| {
            cx.stop_propagation();
            this.sidebar_event(SidebarEvent::CancelRename, window, cx)
        }))
}
