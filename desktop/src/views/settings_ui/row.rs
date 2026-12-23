//! The setting row's two patterns.
//!
//! ```text
//!  inline (default)                                         stacked
//!  ┌───────────────────────────────────────────────────┐    ┌───────────────────────────┐
//!  │ Label                             [ control    ▾] │    │ Label                     │
//!  │ Description, at most two lines.                   │    │ Description.              │
//!  └───────────────────────────────────────────────────┘    │            ↕ 12           │
//!   ↑ 16, 12 above and below, min 56 tall           16 ↑    │ [ control, full width   ] │
//!                                                           └───────────────────────────┘
//! ```
//!
//! A row stacks only when its control needs more than 320pt:
//! a textarea, a slider with marks, the app icon tiles, a long path with
//! buttons, an option list whose options carry descriptions. A disabled
//! row dims only its control; its label and description stay at full
//! strength, and the description says why. An error goes under the
//! description, and the row grows rather than anything moving sideways. A
//! warning takes the description's place, whole, with a button under it when
//! there's something to do about it.

use gpui::{div, prelude::*, px, AnyElement, App, Hsla, SharedString, Window};

use super::{
    DISABLED_OPACITY, ERROR_ICON, ERROR_ICON_GAP, LABEL_DESCRIPTION_GAP, ROW_CONTROL_GAP, ROW_MIN_H, ROW_PAD_X,
    ROW_PAD_Y, ROW_TEXT_MAX_W, STACK_GAP,
};
use crate::assets::{heroicon, icons};
use crate::elements::clamped_text::clamped_text;
use crate::theme::style::{Type, Typography};
use crate::theme::Theme;

/// Where a row puts its control.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowLayout {
    /// Right of the text, vertically centered on the row.
    Inline,
    /// Under the text, full width, 12 below it.
    Stacked,
}

/// An inline row: `label` on the left, its control on the right. `id` is
/// its debug selector, and its parts' prefix (`{id}-label`,
/// `{id}-description`, `{id}-control`, `{id}-error`).
pub fn row_inline(id: impl Into<SharedString>, label: impl Into<SharedString>, theme: &Theme) -> SettingRow {
    SettingRow::new(id.into(), label.into(), RowLayout::Inline, theme)
}

/// A stacked row: `label` over its control, which takes the row's width.
pub fn row_stacked(id: impl Into<SharedString>, label: impl Into<SharedString>, theme: &Theme) -> SettingRow {
    SettingRow::new(id.into(), label.into(), RowLayout::Stacked, theme)
}

/// A setting row under construction. See [`row_inline`] and
/// [`row_stacked`].
#[derive(IntoElement)]
pub struct SettingRow {
    id: SharedString,
    label: SharedString,
    description: Option<SharedString>,
    control: Option<AnyElement>,
    leading: Option<AnyElement>,
    error: Option<SharedString>,
    warning: Option<(SharedString, Option<AnyElement>)>,
    disabled: bool,
    layout: RowLayout,
    theme: Theme,
}

impl SettingRow {
    fn new(id: SharedString, label: SharedString, layout: RowLayout, theme: &Theme) -> Self {
        Self {
            id,
            label,
            description: None,
            control: None,
            leading: None,
            error: None,
            warning: None,
            disabled: false,
            layout,
            theme: *theme,
        }
    }

    /// The line under the label (`Small`, `muted`, at most two lines at
    /// 440): what the label doesn't say, when it takes effect, or why the
    /// control is disabled.
    pub fn description(mut self, text: impl Into<SharedString>) -> Self {
        self.description = Some(text.into());
        self
    }

    /// The row's control, at its width (`control_w`).
    pub fn control(mut self, control: impl IntoElement) -> Self {
        self.control = Some(control.into_any_element());
        self
    }

    /// What sits before the label in an inline row (a reorder handle).
    pub fn leading(mut self, leading: impl IntoElement) -> Self {
        self.leading = Some(leading.into_any_element());
        self
    }

    /// The error line under the description (`None` clears it). The
    /// control draws its own error edge.
    pub fn error(mut self, error: Option<impl Into<SharedString>>) -> Self {
        self.error = error.map(Into::into);
        self
    }

    /// What's wrong with the control's value, in the description's place
    /// (`{id}-warning`), and the button that does something about it.
    pub fn warning(mut self, text: impl Into<SharedString>, action: Option<AnyElement>) -> Self {
        self.warning = Some((text.into(), action));
        self
    }

    /// Dim the control to 40% and make it inert. The label and description
    /// stay as they are.
    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }
}

impl RenderOnce for SettingRow {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        let theme = self.theme;
        let id = self.id;
        let sel = |part: &str| -> SharedString { format!("{id}-{part}").into() };
        let selector = |name: SharedString| move || name.to_string();

        let problem = |part: &str, color: Hsla, text: SharedString| {
            div()
                .debug_selector(selector(sel(part)))
                .flex()
                .flex_row()
                .items_start()
                .gap(px(ERROR_ICON_GAP))
                .mt(px(LABEL_DESCRIPTION_GAP))
                .type_style(Type::Small)
                .text_color(color)
                .child(
                    // The 16pt icon centered on the first 18pt line.
                    div().flex_none().py(px(1.0)).child(
                        heroicon(icons::EXCLAMATION_TRIANGLE).size(px(ERROR_ICON)).text_color(color),
                    ),
                )
                .child(div().flex_1().min_w_0().child(text))
        };
        let error = self.error.map(|error| problem("error", theme.error, error));
        let warned = self.warning.is_some();
        let warning = self.warning.map(|(text, action)| {
            div()
                .flex()
                .flex_col()
                .gap(px(ROW_PAD_Y))
                .child(problem("warning", theme.warning, text))
                .children(action.map(|action| div().flex().flex_row().child(action)))
        });
        let text = div()
            .flex()
            .flex_col()
            .min_w_0()
            .gap(px(LABEL_DESCRIPTION_GAP))
            .child(
                div()
                    .debug_selector(selector(sel("label")))
                    .type_style(Type::BaseMedium)
                    .text_color(theme.text_loud)
                    .child(self.label),
            )
            .children(self.description.filter(|_| !warned).map(|text| {
                div()
                    .debug_selector(selector(sel("description")))
                    .type_style(Type::Small)
                    .text_color(theme.muted)
                    .child(clamped_text(text, 2))
            }))
            .children(warning)
            .children(error);

        let disabled = self.disabled;
        let control = self.control.map(|control| {
            div()
                .debug_selector(selector(sel("control")))
                .relative()
                .when(self.layout == RowLayout::Inline, |d| d.flex_none())
                .when(self.layout == RowLayout::Stacked, |d| d.w_full())
                .when(disabled, |d| d.opacity(DISABLED_OPACITY))
                .child(control)
                // Inert while disabled: a cover over the control takes the
                // pointer before it does.
                .when(disabled, |d| {
                    d.child(
                        div()
                            .id(sel("inert"))
                            .absolute()
                            .top_0()
                            .left_0()
                            .size_full()
                            .occlude(),
                    )
                })
        });

        let row = div()
            .debug_selector(selector(id.clone()))
            .flex()
            .w_full()
            .px(px(ROW_PAD_X))
            .py(px(ROW_PAD_Y))
            .min_h(px(ROW_MIN_H));
        match self.layout {
            RowLayout::Inline => row
                .flex_row()
                .items_center()
                .gap(px(ROW_CONTROL_GAP))
                .children(self.leading)
                .child(text.flex_1().max_w(px(ROW_TEXT_MAX_W)))
                .children(control.map(|c| c.ml_auto())),
            RowLayout::Stacked => row
                .flex_col()
                .gap(px(STACK_GAP))
                .child(text.max_w(px(ROW_TEXT_MAX_W)))
                .children(control),
        }
    }
}
