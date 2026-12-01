//! Settings ▸ Terminal on the Settings scaffold (`settings_ui`): Font
//! (family, size), Behavior (the Option key on the Mac, the scrollbar) and
//! Colors (the ANSI colors table) in a column, the live preview in a column
//! beside them, held in view while they scroll (the scaffold's aside).
//!
//! ```text
//!  Global                         ✓ Saved  ⋯   ┌─────────────────────────┐
//!  Terminal                                    │ the read-only preview,  │
//!  Font, colors and keys for every terminal…   │ from the header's top   │
//!                                              │ to the main area's foot │
//!  Font                                        │                         │
//!  Family [Select] · Size [14 pt][−][+]        │                         │
//!  Behavior                                    │                         │
//!  Option key [Select] · Scrollbar [segmented] │                         │
//!  Colors                      [Reset colors]  │                         │
//!  Color / Regular / Bold table                └─────────────────────────┘
//! ```
//!
//! The header (and its ⋯ menu) sits over the settings' column only. In a
//! main area too narrow for both columns (`settings_ui::aside_width`) the
//! page is one column: the header spans it, and the preview, 240 tall,
//! is pinned under it over the sections. The preview is untitled either
//! way.
//!
//! The state these controls edit, and its saves, belong to the settings
//! view ([`super`]); this draws the page, and keeps what only it needs
//! ([`TerminalPage`]): the Option key's Select, the colors table's state,
//! the header's save indicator and its ⋯ menu ("Open config.yaml").

use gpui::{
    deferred, div, prelude::*, px, AnyElement, App, Bounds, ClickEvent, Context, Entity, Focusable, MouseDownEvent,
    Pixels, ScrollHandle, SharedString, Subscription, Window,
};
use gpui_kit::component::input::{Input, MoveDown, MoveUp};
use shelbi_app::settings::general::SaveStatus;
use shelbi_state::{OptionAsMeta, TerminalScrollbar};

use crate::views::settings_ui::table::{Cell, Column, Row, Table, TableState};
use crate::views::settings_ui::{self as ui, CalloutTone};
use super::general::failure_parts;
use super::{step_size, SettingsView};
use crate::assets::{heroicon, icons};
use crate::elements::controls;
use crate::elements::placed::placed;
use crate::elements::select::{Search, Select, SelectEvent, SelectGroup, SelectOption};
use crate::elements::terminal::colors;
use crate::theme::motion;
use crate::theme::style::{self, ButtonContent, ButtonKind, ButtonSize, Type, Typography};
use crate::theme::{rgb_hsla, Theme};

/// The page's description under its title.
pub const DESCRIPTION: &str = "Font, colors and keys for every terminal in Shelbi.";

/// The Option key's description.
pub const OPTION_DESCRIPTION: &str = "Meta sends Esc and the key, for word motion in shells and Claude Code.";

/// The Option key Select's tooltip: the keys that are Meta whatever it says.
pub const OPTION_TOOLTIP: &str = "Option with Enter, the arrows, Backspace or Delete is always Meta.";

/// The scrollbar's description: what Automatic follows.
pub const SCROLLBAR_HELP: &str = if crate::keys::MAC {
    "Automatic follows System Settings."
} else {
    "Automatic follows your desktop's setting."
};

/// What a color field holding text that isn't a color says.
pub const COLOR_INVALID: &str = "Use six hex digits, like #E04F52.";

/// Reset colors' tooltip while there is nothing to reset.
pub const NOTHING_TO_RESET: &str = "No colors are customized";

/// The preview's height in one column, pinned under the header while the
/// sections scroll.
pub const PREVIEW_H: f32 = 240.0;

/// The Color column (the swatch and the name), so Regular and Bold sit
/// together left of center as the wireframe draws them.
const COLOR_COLUMN_W: f32 = 200.0;

/// The Color cell's swatch (the regular color), and its corners.
const NAME_SWATCH: f32 = 12.0;
const NAME_SWATCH_RADIUS: f32 = 4.0;
/// The swatch to the name.
const NAME_SWATCH_GAP: f32 = 8.0;

/// The ⋯ menu's width and its gap under the button (the table menus').
const MENU_W: f32 = 200.0;
const MENU_GAP: f32 = 4.0;

/// The Option key's choices, in the Select's order.
const OPTIONS: [OptionAsMeta; 4] = [OptionAsMeta::Off, OptionAsMeta::Both, OptionAsMeta::Left, OptionAsMeta::Right];

/// An Option-key choice's label.
pub(super) fn option_label(value: OptionAsMeta) -> &'static str {
    match value {
        OptionAsMeta::Off => "Types characters",
        OptionAsMeta::Both => "Acts as Meta",
        OptionAsMeta::Left => "Left acts as Meta",
        OptionAsMeta::Right => "Right acts as Meta",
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

/// The font row's error line: the family terminals can't find, and what
/// they use instead.
pub fn not_installed(family: &str) -> String {
    format!("{family} isn't installed. Shelbi uses Source Code Pro.")
}

/// Whether a failure is `config.yaml`'s own (a read, a write, Open
/// config.yaml), which Terminal shows as its callout. General's tool
/// pickers' refusals stay on General.
pub fn config_failure(status: &SaveStatus) -> Option<&str> {
    match status {
        SaveStatus::Failed(message)
            if ["read", "save", "open"].iter().any(|verb| message.starts_with(&format!("Couldn't {verb} config.yaml"))) =>
        {
            Some(message)
        }
        _ => None,
    }
}

/// What the Terminal page keeps for itself beside the settings view's
/// state (the save indicator, Open config.yaml and Retry are the view's,
/// shared with General).
pub struct TerminalPage {
    /// The Option key's Select, and the choice it was last handed.
    option_select: Entity<Select>,
    option_shown: Option<OptionAsMeta>,
    /// The ANSI colors table's state for the visit.
    colors: Entity<TableState>,
    /// The ⋯ menu: open, and where its button paints.
    menu_open: bool,
    menu_anchor: style::Anchor,
    /// The sections' scroll (the header and preview stay put).
    scroll: ScrollHandle,
    /// The main area's width, which puts the preview beside the sections
    /// or over them.
    width: ui::PageWidth,
}

impl TerminalPage {
    /// The page's state, and what the settings view keeps subscribed for
    /// it: the Option key's picks.
    pub fn new(cx: &mut Context<SettingsView>) -> (Self, Vec<Subscription>) {
        let option_select = cx.new(|cx| {
            let mut s = Select::new("settings-option", cx);
            s.set_search(Search::Never, "", cx);
            s.set_groups(
                vec![SelectGroup::new(OPTIONS.iter().map(|v| SelectOption::new(option_label(*v))).collect())],
                cx,
            );
            s.set_tooltip(Some(OPTION_TOOLTIP.into()), cx);
            s
        });
        let colors = cx.new(|cx| TableState::new("settings-colors", cx));
        let subscriptions = vec![
            cx.subscribe(&option_select, |this, _, event: &SelectEvent, cx| {
                if let SelectEvent::Picked(ix) = *event {
                    if let Some(value) = OPTIONS.get(ix) {
                        this.set_option_as_meta(*value, cx);
                    }
                }
            }),
            cx.observe(&colors, |_, _, cx| cx.notify()),
        ];
        let page = TerminalPage {
            option_select,
            option_shown: None,
            colors,
            menu_open: false,
            menu_anchor: Default::default(),
            scroll: ScrollHandle::new(),
            width: ui::PageWidth::default(),
        };
        (page, subscriptions)
    }
}

impl SettingsView {
    /// The Terminal page: its sections on their own scroll beside the
    /// preview (or under it, in a narrow main area).
    /// `scrollbar_chip_slide`: the Scrollbar's sliding selection while it
    /// moves to a new choice.
    pub(super) fn render_terminal(
        &mut self,
        scrollbar_chip_slide: Option<Bounds<Pixels>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = *cx.global::<Theme>();
        self.sync_terminal_page(cx);
        // A config that won't read leaves the page read-only (as General).
        let unreadable = !self.loaded && matches!(self.state, SaveStatus::Failed(_));

        let mut page = ui::page("settings-terminal", "Global", "Terminal", &theme)
            .description(DESCRIPTION)
            .save_indicator(self.save_indicator.clone())
            .menu(self.terminal_menu(&theme, cx))
            .aside(self.render_preview(&theme), PREVIEW_H, &self.terminal.width)
            .track_scroll(&self.terminal.scroll);
        if let Some(failure) = config_failure(&self.state).map(str::to_string) {
            let (message, detail) = failure_parts(&failure);
            let mut callout = ui::callout("settings-terminal-failed", CalloutTone::Error, message, &theme);
            if let Some(detail) = detail {
                callout = callout.detail(detail);
            }
            // A read or a write can be tried again; Open config.yaml is
            // the ⋯ menu's to try.
            if unreadable || failure.starts_with("Couldn't save") {
                callout = callout.action(
                    style::button("settings-terminal-retry", "Retry", ButtonKind::Secondary, ButtonSize::Small, false, &theme)
                        .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                            this.retry_general(unreadable, window, cx)
                        })),
                );
            }
            page = page.callout(callout);
        }
        page.child(self.render_font(unreadable, &theme, window, cx))
            .child(self.render_behavior(unreadable, scrollbar_chip_slide, &theme, cx))
            .child(self.render_colors(unreadable, &theme, window, cx))
            .into_any_element()
    }

    /// Hand the Option key's Select the choice the view holds now.
    fn sync_terminal_page(&mut self, cx: &mut Context<Self>) {
        let option = self.option_as_meta;
        if self.terminal.option_shown != Some(option) {
            self.terminal.option_shown = Some(option);
            let ix = OPTIONS.iter().position(|v| *v == option);
            self.terminal.option_select.update(cx, |s, cx| s.set_selected(ix, cx));
        }
    }

    /// The header's ⋯ button and, while open, its menu: Open config.yaml.
    fn terminal_menu(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let page = &self.terminal;
        let button = ui::menu_button("settings-terminal-menu", page.menu_open, theme).on_click(cx.listener(
            |this, _: &ClickEvent, _, cx| {
                this.terminal.menu_open = !this.terminal.menu_open;
                cx.notify();
            },
        ));
        let menu = page.menu_open.then(|| {
            let item = style::menu_item("settings-terminal-open-file", false, theme)
                .child(div().flex_1().min_w_0().truncate().child("Open config.yaml"))
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                    cx.stop_propagation();
                    this.terminal.menu_open = false;
                    this.open_config(cx);
                }));
            let panel = style::menu_panel("settings-terminal-menu-panel", MENU_W, theme).child(item);
            deferred(
                placed(&page.menu_anchor, panel)
                    .gap(MENU_GAP)
                    .align_right()
                    .on_dismiss(cx.listener(|this, _: &MouseDownEvent, _, cx| {
                        this.terminal.menu_open = false;
                        cx.notify();
                    })),
            )
            .with_priority(1)
        });
        div()
            .relative()
            .child(button)
            .child(style::anchor_probe(&page.menu_anchor))
            .children(menu)
            .into_any_element()
    }

    /// The preview: the read-only terminal, filling the box the page gives
    /// it (the aside's column, or 240 tall over the sections), in a 1px
    /// `divider` edge over the terminal's own background.
    fn render_preview(&self, theme: &Theme) -> impl IntoElement {
        div()
            .debug_selector(|| "settings-terminal-preview".into())
            .flex()
            .size_full()
            .p(px(super::PREVIEW_INSET))
            .rounded(px(ui::CARD_RADIUS))
            .border_1()
            .border_color(theme.divider)
            // The terminal's background, as a terminal pane on the page
            // shows it (the page's own glass while translucent).
            .bg(theme.nested(rgb_hsla(theme.terminal.background)))
            .overflow_hidden()
            .child(self.preview.clone())
    }

    /// Font: the family's Select and the size's stepper (the typed field,
    /// then − and +, each dimmed and inert at its end of the range; ↑ / ↓
    /// step it too).
    fn render_font(&self, unreadable: bool, theme: &Theme, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let size = self.font_size;
        let step = |id: &'static str, icon, delta: i32, cx: &mut Context<Self>| {
            let inert = step_size(size, delta).is_none();
            controls::form_icon_button(id, icon, inert, theme)
                .on_click(cx.listener(move |this, _, window, cx| this.step(delta, window, cx)))
        };
        let focused = self.font_size_input.read(cx).focus_handle(cx).is_focused(window);
        let input = Input::new(&self.font_size_input)
            .appearance(false)
            .h_full()
            .px_0()
            .type_style(Type::Base)
            .text_color(theme.form_text);
        let field = controls::number_field(input, "pt", focused, false, theme)
            .id("settings-font-size")
            .debug_selector(|| "settings-font-size".into())
            .capture_action(cx.listener(|this, _: &MoveUp, window, cx| {
                this.step(1, window, cx);
                cx.stop_propagation();
            }))
            .capture_action(cx.listener(|this, _: &MoveDown, window, cx| {
                this.step(-1, window, cx);
                cx.stop_propagation();
            }));
        let stepper = controls::stepper(
            field,
            step("settings-font-size-down", icons::MINUS, -1, cx),
            step("settings-font-size-up", icons::PLUS, 1, cx),
        );
        let picker = self.font_family.read(cx);
        let missing = picker.not_installed().then(|| not_installed(picker.family()));
        ui::section("settings-terminal-font", theme).title("Font").child(
            ui::card("settings-terminal-font-card", theme)
                .child(
                    ui::row_inline("settings-font-row", "Family", theme)
                        .control(self.font_family.clone())
                        .error(missing)
                        .disabled(unreadable),
                )
                .child(ui::row_inline("settings-font-size-row", "Size", theme).control(stepper).disabled(unreadable)),
        )
    }

    /// Behavior: the Option key (the Mac's: Linux's Alt is always Meta in a
    /// terminal) and when the scrollbar shows.
    fn render_behavior(
        &self,
        unreadable: bool,
        scrollbar_chip_slide: Option<Bounds<Pixels>>,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let scrollbar = self.scrollbar;
        let chip = |value: TerminalScrollbar, cx: &mut Context<Self>| {
            let label = scrollbar_label(value);
            let id = SharedString::from(format!("settings-scrollbar-{label}"));
            controls::segment(id.clone(), label, value == scrollbar, scrollbar_chip_slide.is_none(), theme)
                .child(motion::probe(&self.scrollbar_track, id))
                .on_click(cx.listener(move |this, _, _, cx| this.set_scrollbar(value, cx)))
        };
        let floating = |bounds| motion::floating_chip(bounds, |d| controls::selected_segment(d, theme));
        let segmented = controls::segmented_track(theme)
            .child(motion::origin_probe(&self.scrollbar_track))
            .children(scrollbar_chip_slide.map(floating))
            .child(chip(TerminalScrollbar::Auto, cx))
            .child(chip(TerminalScrollbar::Scrolling, cx))
            .child(chip(TerminalScrollbar::Always, cx));
        let mut card = ui::card("settings-terminal-behavior-card", theme);
        if crate::keys::MAC {
            card = card.child(
                ui::row_inline("settings-option-row", "Option key", theme)
                    .description(OPTION_DESCRIPTION)
                    .control(self.terminal.option_select.clone())
                    .disabled(unreadable),
            );
        }
        ui::section("settings-terminal-behavior", theme).title("Behavior").child(
            card.child(
                ui::row_inline("settings-scrollbar-row", "Scrollbar", theme)
                    .description(SCROLLBAR_HELP)
                    .control(segmented)
                    .disabled(unreadable),
            ),
        )
    }

    /// Colors: Reset colors as the section's action, then the table, a row
    /// per color with its regular and bold fields, and the error line while
    /// a field holds text that isn't a color.
    fn render_colors(&self, unreadable: bool, theme: &Theme, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let content = ButtonContent::label("Reset colors").left(icons::ARROW_UTURN_LEFT);
        let reset = if self.colors_customized() && !unreadable {
            style::content_button("settings-ansi-reset", content, ButtonKind::Secondary, ButtonSize::Small, false, theme)
                .on_click(cx.listener(|this, _, window, cx| this.reset_colors(window, cx)))
        } else {
            style::disabled_content_button("settings-ansi-reset", content, ButtonKind::Secondary, ButtonSize::Small, theme)
                .tooltip(style::tooltip(NOTHING_TO_RESET))
        };
        let columns = vec![
            Column::fixed("color", "Color", COLOR_COLUMN_W),
            Column::fixed("regular", "Regular", controls::COLOR_W),
            // Fixed rather than growing (a growing column is at least
            // `table::NAME_MIN_W`), so the table fits the sections' column
            // beside the preview; it draws the same either way.
            Column::fixed("bold", "Bold", controls::COLOR_W),
        ];
        let rows = colors::NAMES
            .iter()
            .enumerate()
            .map(|(color, name)| {
                let swatch = div()
                    .flex_none()
                    .size(px(NAME_SWATCH))
                    .rounded(px(NAME_SWATCH_RADIUS))
                    .border_1()
                    .border_color(theme.ring)
                    .bg(rgb_hsla(self.color(color, cx)));
                let label = div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(NAME_SWATCH_GAP))
                    .type_style(Type::Base)
                    .text_color(theme.foreground)
                    .child(swatch)
                    .child(*name);
                let cell = |slot: usize| Cell::Element {
                    element: self.color_field(slot, theme, window, cx).into_any_element(),
                    text: colors::hex(self.color(slot, cx)).into(),
                };
                Row::new(
                    name.to_lowercase(),
                    vec![
                        Cell::Element { element: label.into_any_element(), text: (*name).into() },
                        cell(color),
                        cell(color + 8),
                    ],
                )
                .inert()
            })
            .collect();
        let table = Table::new(&self.terminal.colors, columns).rows(rows).keep_columns();
        let invalid = self.ansi_invalid.contains(&true);
        let section = ui::section("settings-terminal-colors", theme)
            .title("Colors")
            .action(reset)
            .child(table);
        if invalid {
            section.footnote_element(
                div()
                    .debug_selector(|| "settings-ansi-invalid".into())
                    .flex()
                    .flex_row()
                    .items_start()
                    .gap(px(ui::ERROR_ICON_GAP))
                    .type_style(Type::Small)
                    .text_color(theme.error)
                    .child(
                        div()
                            .flex_none()
                            .py(px(1.0))
                            .child(heroicon(icons::EXCLAMATION_TRIANGLE).size(px(ui::ERROR_ICON)).text_color(theme.error)),
                    )
                    .child(COLOR_INVALID),
            )
        } else {
            section
        }
    }

    /// Color field `slot`: the swatch inside the left of the mono hex field,
    /// in the error edge while its text isn't a color.
    fn color_field(&self, slot: usize, theme: &Theme, window: &Window, cx: &App) -> impl IntoElement {
        let input = &self.ansi_inputs[slot];
        let focus = input.read(cx).focus_handle(cx);
        let focused = focus.is_focused(window);
        let invalid = self.ansi_invalid[slot];
        let content = Input::new(input)
            .appearance(false)
            .h_full()
            .px_0()
            .text_color(theme.form_text);
        let (name, weight) = (colors::NAMES[slot % 8], if slot < 8 { "regular" } else { "bold" });
        let id = format!("settings-ansi-{}-{weight}", name.to_lowercase());
        let color = (!invalid).then(|| rgb_hsla(self.color(slot, cx)));
        controls::color_field(id, color, content, &focus, focused, invalid, theme)
    }
}

#[cfg(any(test, feature = "visual-check"))]
impl SettingsView {
    /// The size field's text (tests).
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn font_size_text(&self, cx: &App) -> String {
        self.font_size_input.read(cx).value().to_string()
    }

    /// Scroll the Terminal page's sections to their end (tests, and
    /// `--visual-figma`'s scrolled frame).
    pub(crate) fn scroll_terminal_to_end(&mut self, cx: &mut Context<Self>) {
        self.terminal.scroll.set_offset(gpui::point(px(0.0), px(-10_000.0)));
        cx.notify();
    }

    /// A customized blue and a red still being typed (neither saved), the
    /// sections scrolled to the colors (`--visual-figma`'s
    /// `state-settings-terminal-scrolled`).
    #[cfg(feature = "visual-check")]
    pub(crate) fn offscreen_terminal_edited(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.ansi[4] = Some(shelbi_term::render::Rgb::hex(0x5893d6));
        self.ansi_invalid[1] = true;
        self.ansi_inputs[1].update(cx, |s, cx| s.set_value("#E04F5", window, cx));
        self.show_colors(window, cx);
        self.scroll_terminal_to_end(cx);
    }

    /// Open the Option key's Select (`state-settings-terminal-option`).
    #[cfg(feature = "visual-check")]
    pub(crate) fn offscreen_open_option_select(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.terminal.option_select.update(cx, |s, cx| s.open(window, cx));
    }
}
