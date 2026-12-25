//! The form bar: a draft's Save row, pinned to the foot of the main area
//! while the draft differs from what's on disk (Settings ▸ Issues). Nothing
//! writes until its action runs.
//!
//! ```text
//!  ═══════════════════════════════════════════════════════════════════  1px divider
//!        Unsaved changes            [Switch anyway] [Cancel] [Connect]   56 tall
//!        └────────────── the page's content column ──────────────┘
//! ```
//!
//! "Unsaved changes" says why the bar appeared. On the right, Ghost Cancel
//! and the Primary action (Save, Connect or Use local board), and after a
//! refusal the Danger "Switch anyway" left of them. The bar's row lines up
//! with the page's content column (800 wide, 40 either side at least), and
//! its fill is the opaque canvas whatever the window's opacity, so the
//! page scrolling under it never shows through.
//!
//! [`with_form_bar`] stacks a page over its bar, so the page's scroll ends
//! at the bar rather than under it.

use gpui::{div, prelude::*, px, App, ClickEvent, Div, SharedString, Window};
use shelbi_app::settings::tracker::SWITCH_ANYWAY;

use super::{PAGE_MAX_W, PAGE_PAD_X};
use crate::elements::spinner;
use crate::theme::style::{self, tooltip, ButtonKind, ButtonSize, Type, Typography};
use crate::theme::{card, Theme};

/// What the bar says.
pub const UNSAVED_CHANGES: &str = "Unsaved changes";
/// The bar's height: its 32pt buttons with 12 above and below.
pub const FORM_BAR_H: f32 = 56.0;
/// Between the bar's buttons.
const BUTTON_GAP: f32 = 8.0;
/// A pending action's spinner.
const BUTTON_SPINNER: f32 = 16.0;

/// A button's click handler.
type Handler = Box<dyn Fn(&ClickEvent, &mut Window, &mut App) + 'static>;

/// The form bar, its Primary action labelled `action` ("Save", "Connect",
/// "Use local board"). `id` is its debug selector, and its parts' prefix
/// (`{id}-message`, `{id}-switch`, `{id}-cancel`, `{id}-action`).
pub fn form_bar(id: impl Into<SharedString>, action: impl Into<SharedString>, theme: &Theme) -> FormBar {
    FormBar {
        id: id.into(),
        action: action.into(),
        on_cancel: None,
        on_action: None,
        on_switch: None,
        disabled: None,
        busy: None,
        theme: *theme,
    }
}

/// The form bar under construction. See [`form_bar`].
#[derive(IntoElement)]
pub struct FormBar {
    id: SharedString,
    action: SharedString,
    on_cancel: Option<Handler>,
    on_action: Option<Handler>,
    /// Switch anyway's handler: set only after the action was refused.
    on_switch: Option<Handler>,
    disabled: Option<SharedString>,
    busy: Option<SharedString>,
    theme: Theme,
}

impl FormBar {
    /// What Cancel does: put the draft back on what's on disk (the bar
    /// goes with it).
    pub fn on_cancel(mut self, f: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static) -> Self {
        self.on_cancel = Some(Box::new(f));
        self
    }

    /// What the Primary action does.
    pub fn on_action(mut self, f: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static) -> Self {
        self.on_action = Some(Box::new(f));
        self
    }

    /// After a refusal: show the Danger "Switch anyway", which runs `f`
    /// (`None` hides it, as before a refusal).
    pub fn switch_anyway(mut self, f: Option<impl Fn(&ClickEvent, &mut Window, &mut App) + 'static>) -> Self {
        self.on_switch = f.map(|f| Box::new(f) as Handler);
        self
    }

    /// Hold the action at 40%, inert, with `why` as its tooltip (`None`
    /// enables it).
    pub fn action_disabled(mut self, why: Option<impl Into<SharedString>>) -> Self {
        self.disabled = why.map(Into::into);
        self
    }

    /// While the action runs: its busy label ("Connecting…") after a
    /// spinner, inert, and Switch anyway with it (`None` when idle).
    pub fn busy(mut self, label: Option<impl Into<SharedString>>) -> Self {
        self.busy = label.map(Into::into);
        self
    }
}

impl RenderOnce for FormBar {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        let theme = self.theme;
        let id = self.id;
        let part = |name: &str| -> SharedString { format!("{id}-{name}").into() };
        let selector = |name: SharedString| move || name.to_string();
        let size = ButtonSize::Base;
        let busy = self.busy.is_some();

        let switch = self.on_switch.map(|f| {
            if busy {
                style::disabled_button(part("switch"), SWITCH_ANYWAY, ButtonKind::Danger, size, &theme)
            } else {
                style::button(part("switch"), SWITCH_ANYWAY, ButtonKind::Danger, size, false, &theme).on_click(f)
            }
        });
        let cancel = style::button(part("cancel"), "Cancel", ButtonKind::Ghost, size, false, &theme)
            .when_some(self.on_cancel, |b, f| b.on_click(f));
        let action = if let Some(label) = self.busy {
            let color = style::button_colors(ButtonKind::Primary, &theme).text;
            let spinner = spinner::spinner_sized(part("spinner"), color, BUTTON_SPINNER);
            style::pending_button(part("action"), label, spinner, ButtonKind::Primary, size, &theme)
        } else if let Some(why) = self.disabled {
            style::disabled_button(part("action"), self.action, ButtonKind::Primary, size, &theme).tooltip(tooltip(why))
        } else {
            style::button(part("action"), self.action, ButtonKind::Primary, size, false, &theme)
                .when_some(self.on_action, |b, f| b.on_click(f))
        };

        let row = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(BUTTON_GAP))
            .w_full()
            .max_w(px(PAGE_MAX_W))
            .child(
                div()
                    .debug_selector(selector(part("message")))
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .type_style(Type::Base)
                    .text_color(theme.foreground)
                    .child(UNSAVED_CHANGES),
            )
            .children(switch)
            .child(cancel)
            .child(action);
        div()
            .id(id.clone())
            .debug_selector(selector(id.clone()))
            .flex()
            .flex_row()
            .flex_none()
            .justify_center()
            .items_center()
            .w_full()
            .h(px(FORM_BAR_H))
            .px(px(PAGE_PAD_X))
            .border_t_1()
            .border_color(theme.divider)
            .bg(theme.solid().canvas)
            .relative()
            .children(card::ground(&theme))
            // Clicks on the bar never reach the page under it.
            .occlude()
            .child(row)
    }
}

/// `page` over its form `bar` (while there is one): the page fills what the
/// bar leaves, so its scroll ends at the bar.
pub fn with_form_bar(page: impl IntoElement, bar: Option<FormBar>) -> Div {
    div()
        .flex()
        .flex_col()
        .size_full()
        .child(div().flex_1().min_h_0().child(page))
        .children(bar)
}

#[cfg(test)]
mod tests {
    use gpui::{div, px, size, Context, TestAppContext, VisualTestContext, Window, WindowAppearance};
    use shelbi_app::theme::ThemePreference;

    use super::*;
    use crate::views::settings_ui::{page, section};

    struct Fixture {
        refused: bool,
        width: f32,
    }

    impl Render for Fixture {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let theme = *cx.global::<Theme>();
            let noop = |_: &ClickEvent, _: &mut Window, _: &mut App| {};
            let page = page("test-page", "My project", "Issues", &theme)
                .child(section("test-section", &theme).title("Tracker").child(div().h(px(2000.0))));
            let bar = form_bar("test-bar", "Connect", &theme)
                .on_cancel(noop)
                .on_action(noop)
                .switch_anyway(self.refused.then_some(noop));
            div().w(px(self.width)).h_full().child(with_form_bar(page, Some(bar)))
        }
    }

    fn open(cx: &mut TestAppContext, refused: bool, width: f32) -> VisualTestContext {
        cx.update(|cx| cx.set_global(Theme::resolve(ThemePreference::Dark, WindowAppearance::Dark)));
        let window = cx.add_window(move |_, _| Fixture { refused, width });
        let vcx = VisualTestContext::from_window(window.into(), cx);
        vcx.simulate_resize(size(px(width), px(900.0)));
        vcx.run_until_parked();
        vcx
    }

    #[gpui::test]
    fn the_bar_pins_to_the_foot_and_lines_up_with_the_column(cx: &mut TestAppContext) {
        let mut vcx = open(cx, false, 1160.0);
        let bar = vcx.debug_bounds("test-bar").expect("the bar draws");
        assert_eq!(bar.size.height, px(FORM_BAR_H));
        assert_eq!(bar.origin.y + bar.size.height, px(900.0), "pinned to the main area's foot");
        assert_eq!(bar.size.width, px(1160.0));
        // The page scrolls in what's left, so nothing hides under the bar.
        let scroll = vcx.debug_bounds("test-page").unwrap();
        assert_eq!(scroll.origin.y + scroll.size.height, bar.origin.y);
        // The message and the buttons line up with the column's edges.
        let column = vcx.debug_bounds("test-page-column").unwrap();
        let message = vcx.debug_bounds("test-bar-message").unwrap();
        let action = vcx.debug_bounds("test-bar-action").unwrap();
        assert_eq!(message.origin.x, column.origin.x);
        assert_eq!(action.origin.x + action.size.width, column.origin.x + column.size.width);
        assert!(vcx.debug_bounds("test-bar-switch").is_none(), "Switch anyway waits for a refusal");
    }

    #[gpui::test]
    fn after_a_refusal_switch_anyway_sits_left_of_cancel(cx: &mut TestAppContext) {
        let mut vcx = open(cx, true, 660.0);
        let switch = vcx.debug_bounds("test-bar-switch").expect("Switch anyway draws");
        let cancel = vcx.debug_bounds("test-bar-cancel").unwrap();
        let action = vcx.debug_bounds("test-bar-action").unwrap();
        assert!(switch.origin.x + switch.size.width <= cancel.origin.x);
        assert!(cancel.origin.x + cancel.size.width <= action.origin.x);
        assert_eq!(action.origin.x + action.size.width, px(660.0 - PAGE_PAD_X));
    }
}
