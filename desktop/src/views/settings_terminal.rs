//! Settings ▸ Terminal: the font, its size, the ANSI colors, the Option
//! key and the scrollbar, beside a preview drawn with them. The state these
//! controls edit, and its saves, belong to the settings view ([`super`]);
//! this draws the page.

use gpui::{div, prelude::*, px, App, Bounds, Context, Div, Focusable, Pixels, SharedString, Stateful, Window};
use gpui_kit::component::input::{Input, MoveDown, MoveUp};
use shelbi_state::{OptionAsMeta, TerminalScrollbar};

use super::{step_size, SettingsView, PREVIEW_INSET};
use crate::assets::icons;
use crate::elements::controls;
use crate::elements::terminal::colors;
use crate::theme::motion;
use crate::theme::style::{self, ButtonKind, ButtonSize, Type, Typography};
use crate::theme::{rgb_hsla, Theme};

/// Terminal's Show scrollbar help: what Automatic follows.
const SCROLLBAR_HELP: &str = if crate::keys::MAC {
    "Automatic follows Show scroll bars in System Settings ▸ Appearance."
} else {
    "Automatic follows the desktop’s overlay scroll bars setting."
};

/// The size field's width (the frame's, room for `32pt`).
const SIZE_FIELD_W: f32 = 76.0;

/// The ANSI colors table's color-name column (`2263:4841`).
const ANSI_NAME_W: f32 = 80.0;

/// The gap between the Terminal page's controls and its preview (`2264:7447`).
const PREVIEW_GAP: f32 = 32.0;

/// The Terminal frame's controls column, top to bottom (`2269:4844`): the
/// preview is never shorter.
const TERMINAL_COLUMN_H: f32 = 694.0;

/// An Option-key choice's segment label.
pub(super) fn option_label(value: OptionAsMeta) -> &'static str {
    match value {
        OptionAsMeta::Off => "Types characters",
        OptionAsMeta::Both => "Meta",
        OptionAsMeta::Left => "Left is Meta",
        OptionAsMeta::Right => "Right is Meta",
    }
}

/// A scrollbar choice's segment label.
pub(super) fn scrollbar_label(value: TerminalScrollbar) -> &'static str {
    match value {
        TerminalScrollbar::Auto => "Automatic",
        TerminalScrollbar::Scrolling => "When scrolling",
        TerminalScrollbar::Always => "Always",
    }
}

impl SettingsView {
    /// The Terminal page under `page` (the Terminal frame, 2252:28494): the
    /// controls in a column the picker's width, the Option helper a line per
    /// sentence; the preview fills the rest of the page beside them.
    /// `option_chip_slide` / `scrollbar_chip_slide`: the Option key's and Show
    /// scrollbar's sliding selections while they move to a new choice.
    pub(super) fn render_terminal(
        &self,
        page: Stateful<Div>,
        option_chip_slide: Option<Bounds<Pixels>>,
        scrollbar_chip_slide: Option<Bounds<Pixels>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let theme = *cx.global::<Theme>();
        let option_as_meta = self.option_as_meta;
        let option_chip = |label: &'static str, value: OptionAsMeta, cx: &mut Context<Self>| {
            let id = SharedString::from(format!("settings-option-{label}"));
            controls::segment(id.clone(), label, value == option_as_meta, option_chip_slide.is_none(), &theme)
                .child(motion::probe(&self.option_track, id))
                .on_click(cx.listener(move |this, _, _, cx| this.set_option_as_meta(value, cx)))
        };
        let scrollbar = self.scrollbar;
        let scrollbar_chip = |value: TerminalScrollbar, cx: &mut Context<Self>| {
            let label = scrollbar_label(value);
            let id = SharedString::from(format!("settings-scrollbar-{label}"));
            controls::segment(id.clone(), label, value == scrollbar, scrollbar_chip_slide.is_none(), &theme)
                .child(motion::probe(&self.scrollbar_track, id))
                .on_click(cx.listener(move |this, _, _, cx| this.set_scrollbar(value, cx)))
        };
        let floating = |bounds| motion::floating_chip(bounds, |d| controls::selected_segment(d, &theme));
        // The size stepper: the typed field, then − and +, each dimmed (and
        // inert) at its end of the range; ↑ / ↓ step it too.
        let size = self.font_size;
        let step = |id: &'static str, icon, delta: i32, cx: &mut Context<Self>| {
            let inert = step_size(size, delta).is_none();
            controls::form_icon_button(id, icon, inert, &theme)
                .on_click(cx.listener(move |this, _, window, cx| this.step(delta, window, cx)))
        };
        let size_focused = self.font_size_input.read(cx).focus_handle(cx).is_focused(window);
        let size_field = controls::textbox(
            div().flex_1().min_w_0().child(
                Input::new(&self.font_size_input)
                    .appearance(false)
                    .h_full()
                    .px_0()
                    .type_style(Type::Base)
                    .text_color(theme.form_text),
            ),
            size_focused,
            &theme,
        )
        .id("settings-font-size")
        .debug_selector(|| "settings-font-size".into())
        .w(px(SIZE_FIELD_W))
        .capture_action(cx.listener(|this, _: &MoveUp, window, cx| {
            this.step(1, window, cx);
            cx.stop_propagation();
        }))
        .capture_action(cx.listener(|this, _: &MoveDown, window, cx| {
            this.step(-1, window, cx);
            cx.stop_propagation();
        }));
        let stepper = div()
            .flex()
            .flex_row()
            .gap(px(controls::CONTROL_GAP))
            .child(size_field)
            .child(step("settings-font-size-down", icons::MINUS, -1, cx))
            .child(step("settings-font-size-up", icons::PLUS, 1, cx));
        page.child(
            div()
                .flex()
                .flex_row()
                .flex_1()
                .gap(px(PREVIEW_GAP))
                .min_h(px(TERMINAL_COLUMN_H))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_none()
                        .gap_6()
                        .w(px(controls::CONTROL_W))
                        .child(controls::labeled_control("Terminal font", self.font_family.clone(), None, &theme))
                        .child(controls::labeled_control("Terminal font size", stepper, None, &theme))
                        .child(self.render_ansi(&theme, window, cx))
                        // Linux has no Option key setting: Alt is always Meta
                        // in a terminal (`option_as_meta` is macOS's).
                        .when(crate::keys::MAC, |column| column.child(
                            controls::labeled_control(
                                "Option key in terminals",
                                controls::segmented_track(&theme)
                                    .child(motion::origin_probe(&self.option_track))
                                    .children(option_chip_slide.map(floating))
                                    .child(option_chip("Types characters", OptionAsMeta::Off, cx))
                                    .child(option_chip("Meta", OptionAsMeta::Both, cx))
                                    .child(option_chip("Left is Meta", OptionAsMeta::Left, cx))
                                    .child(option_chip("Right is Meta", OptionAsMeta::Right, cx)),
                                None,
                                &theme,
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .child(controls::helper(
                                        "Characters: Option+E, E types é, as in other Mac apps.",
                                        &theme,
                                    ))
                                    .child(
                                        controls::helper(
                                            "Meta: Option+B sends Esc B, for shell word motion and Claude Code’s \
                                             Option shortcuts.",
                                            &theme,
                                        )
                                        .mb(px(4.0)),
                                    )
                                    .child(controls::helper(
                                        "Option with Enter, the arrows, Backspace, or Delete is Meta either way.",
                                        &theme,
                                    )),
                            ),
                        ))
                        .child(controls::labeled_control(
                            "Show scrollbar",
                            controls::segmented_track(&theme)
                                .child(motion::origin_probe(&self.scrollbar_track))
                                .children(scrollbar_chip_slide.map(floating))
                                .child(scrollbar_chip(TerminalScrollbar::Auto, cx))
                                .child(scrollbar_chip(TerminalScrollbar::Scrolling, cx))
                                .child(scrollbar_chip(TerminalScrollbar::Always, cx)),
                            Some(SCROLLBAR_HELP.into()),
                            &theme,
                        )),
                )
                .child(self.render_preview(&theme)),
        )
    }

    /// The ANSI colors editor (`2263:4808`): the title with Reset, the
    /// helper, then a row per color with its regular and bold fields.
    fn render_ansi(&self, theme: &Theme, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let reset = if self.colors_customized() {
            style::button("settings-ansi-reset", "Reset", ButtonKind::Secondary, ButtonSize::Small, false, theme)
                .on_click(cx.listener(|this, _, window, cx| this.reset_colors(window, cx)))
        } else {
            style::disabled_button("settings-ansi-reset", "Reset", ButtonKind::Secondary, ButtonSize::Small, theme)
        };
        let header = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(controls::CONTROL_GAP))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .type_style(Type::BaseMedium)
                    .text_color(theme.text_loud)
                    .child("ANSI colors"),
            )
            .child(reset);
        let column = |label: &'static str| div().flex_1().min_w_0().child(label);
        let labels = div()
            .flex()
            .flex_row()
            .gap(px(12.0))
            .type_style(Type::XSmallMedium)
            .text_color(theme.muted)
            .child(div().w(px(ANSI_NAME_W)).flex_none().child("Color"))
            .child(column("Regular"))
            .child(column("Bold"));
        let rows = colors::NAMES.iter().enumerate().map(|(color, name)| {
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(12.0))
                .child(
                    div()
                        .w(px(ANSI_NAME_W))
                        .flex_none()
                        .type_style(Type::Base)
                        .text_color(theme.foreground)
                        .child(*name),
                )
                .child(self.color_field(color, theme, window, cx))
                .child(self.color_field(color + 8, theme, window, cx))
        });
        let invalid = self.ansi_invalid.contains(&true);
        div()
            .flex()
            .flex_col()
            .gap(px(12.0))
            .w_full()
            .child(header)
            .child(
                div()
                    .type_style(Type::XSmall)
                    .text_color(theme.muted)
                    .child("Regular and bold colors used by terminal applications."),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.0))
                    .child(labels)
                    .child(div().flex().flex_col().gap(px(4.0)).children(rows)),
            )
            .when(invalid, |d| {
                d.child(
                    div()
                        .debug_selector(|| "settings-ansi-invalid".into())
                        .type_style(Type::XSmall)
                        .text_color(theme.error)
                        .child("A color is six hex digits, like #E04F52."),
                )
            })
    }

    /// Color field `slot`: the Textbox with the color's swatch before its
    /// hex (`2264:4775`), in the error edge while its text isn't a color.
    fn color_field(&self, slot: usize, theme: &Theme, window: &Window, cx: &App) -> impl IntoElement {
        let input = &self.ansi_inputs[slot];
        let focused = input.read(cx).focus_handle(cx).is_focused(window);
        let swatch = div()
            .flex_none()
            .size(px(16.0))
            .rounded(px(2.0))
            .border_1()
            .border_color(theme.divider_strong)
            .bg(rgb_hsla(self.color(slot, cx)));
        let content = div()
            .flex()
            .flex_row()
            .flex_1()
            .min_w_0()
            .items_center()
            .gap(px(8.0))
            .child(swatch)
            .child(
                div().flex_1().min_w_0().child(
                    Input::new(input)
                        .appearance(false)
                        .h_full()
                        .px_0()
                        .type_style(Type::Base)
                        .text_color(theme.foreground),
                ),
            );
        let field = if self.ansi_invalid[slot] {
            controls::invalid_textbox(content, focused, theme)
        } else {
            controls::textbox(content, focused, theme)
        };
        let (name, weight) = (colors::NAMES[slot % 8], if slot < 8 { "regular" } else { "bold" });
        let selector = format!("settings-ansi-{}-{weight}", name.to_lowercase());
        field.debug_selector(move || selector.clone()).flex_1().min_w_0()
    }

    /// The preview (`2264:7445`): its label over the read-only terminal, in
    /// a 1px border 24px around the grid.
    fn render_preview(&self, theme: &Theme) -> impl IntoElement {
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .gap(px(6.0))
            .child(
                div()
                    .type_style(Type::BaseMedium)
                    .text_color(theme.text_loud)
                    .child("Preview"),
            )
            .child(
                div()
                    .debug_selector(|| "settings-terminal-preview".into())
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .p(px(PREVIEW_INSET))
                    .rounded(px(6.0))
                    .border_1()
                    .border_color(theme.divider_strong)
                    // The terminal's background, as a terminal pane on the
                    // page shows it (the page's own glass while translucent).
                    .bg(theme.nested(rgb_hsla(theme.terminal.background)))
                    .overflow_hidden()
                    .child(self.preview.clone()),
            )
    }
}
