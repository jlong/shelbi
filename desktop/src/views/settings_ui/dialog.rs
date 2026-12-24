//! Settings' two dialog shapes, drawn over the [`scrim`].
//!
//! The **confirm dialog** asks before a destructive action (Delete agent,
//! Remove workspace, Delete workflow):
//!
//! ```text
//!  ┌──────────────────── 400 ────────────────────┐
//!  │ Delete reviewer?                             │  BaseSemibold, text_loud
//!  │ Its instructions and skills are deleted.     │  Base, foreground
//!  │ This can't be undone.                        │
//!  │                      [Cancel] [Delete agent] │  Ghost, then Danger (the verb)
//!  └──────────────────────────────────────────────┘  24 padding
//! ```
//!
//! The **form dialog** holds a short draft (a workspace, a machine, a
//! skill):
//!
//! ```text
//!  ┌──────────────────────── 560 ───────────────────────┐
//!  │ Edit charlie                                        │  Heading
//!  │ Where an agent works: its machine and worktree.     │  Base, muted
//!  │                         ↕ 24                        │
//!  │ Name                                                │  BaseMedium label
//!  │ [ charlie                                       ]   │  control, full width
//!  │                         ↕ 20                        │
//!  │ Tags                                                │
//!  │ Comma-separated. Agents route by tag.               │  Small, muted helper
//!  │ [ review, gpu                                   ]   │
//!  │                         ↕ 32                        │
//!  │ [Remove workspace]               [Cancel] [Save]    │  Danger left; Ghost, Primary right
//!  └─────────────────────────────────────────────────────┘  32 padding
//! ```
//!
//! Both paint from the opaque theme (a dialog stays readable over a
//! translucent window), with the raised surface and the dialog shadow. Their
//! footers' buttons are Base (32 tall). A disabled confirm stays visible at
//! 40% with a tooltip saying why; a pending one shows its busy label after a
//! spinner. Keys (Esc cancels, Return confirms) are the host view's: it
//! holds the focus, and passes which button the keyboard is on to draw its
//! ring ([`DialogFocus`]).

use gpui::{
    div, prelude::*, px, AnyElement, App, ClickEvent, Div, ScrollHandle, SharedString, Stateful, Window,
};

use super::ERROR_ICON;
use crate::assets::{heroicon, icons};
use crate::elements::spinner;
use crate::theme::style::{self, tooltip, ButtonKind, ButtonSize, Type, Typography};
use crate::theme::Theme;

/// The confirm dialog's width.
pub const CONFIRM_W: f32 = 400.0;
/// The confirm dialog's padding.
pub const CONFIRM_PAD: f32 = 24.0;
/// The confirm dialog's title to its body.
const CONFIRM_TITLE_BODY_GAP: f32 = 8.0;
/// The form dialog's width.
pub const FORM_W: f32 = 560.0;
/// The form dialog's padding.
pub const FORM_PAD: f32 = 32.0;
/// The form dialog's title to its description.
const FORM_TITLE_DESCRIPTION_GAP: f32 = 4.0;
/// The form dialog's header to its first field.
const FORM_HEADER_GAP: f32 = 24.0;
/// Between a form dialog's fields.
pub const FIELD_GAP: f32 = 20.0;
/// A field's label to its helper.
const LABEL_HELPER_GAP: f32 = 2.0;
/// A field's text (label, helper) to its control.
const FIELD_CONTROL_GAP: f32 = 8.0;
/// A field's control to its error line, and a dialog's body to its error.
const ERROR_GAP: f32 = 8.0;
/// The error line's icon to its text.
const ERROR_ICON_GAP: f32 = 6.0;
/// A dialog's content to its footer.
const FOOTER_GAP: f32 = 24.0;
/// The form dialog's fields to its footer.
const FORM_FOOTER_GAP: f32 = 32.0;
/// A focused field's ring, outside the field.
const RING_ROOM: f32 = 4.0;
/// Between a footer's buttons.
const BUTTON_GAP: f32 = 8.0;
/// A pending button's spinner.
const BUTTON_SPINNER: f32 = 16.0;
/// The least room the scrim keeps around a dialog.
pub const SCRIM_PAD: f32 = 40.0;

/// A footer button's click handler.
type Handler = Box<dyn Fn(&ClickEvent, &mut Window, &mut App) + 'static>;

/// The footer button the keyboard is on, drawn with its focus ring.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DialogFocus {
    Cancel,
    Confirm,
}

/// The scrim a dialog sits on: the whole of its layer, the dialog centered,
/// with at least 40 of scrim around it. It takes the pointer, so nothing
/// under it is clickable while the dialog is up. `id` is its debug
/// selector; the dialog goes in as its child.
pub fn scrim(id: impl Into<SharedString>, theme: &Theme) -> Stateful<Div> {
    let id: SharedString = id.into();
    let selector = id.clone();
    div()
        .id(id)
        .debug_selector(move || selector.to_string())
        .absolute()
        .top_0()
        .left_0()
        .size_full()
        .flex()
        .items_center()
        .justify_center()
        .p(px(SCRIM_PAD))
        .bg(theme.opaque().scrim)
        .occlude()
        .child(crate::theme::surface::dialog_shown())
}

/// [`scrim`] over one region of the window (a Settings page), whose corners
/// it takes, instead of all of it.
pub fn region_scrim(id: impl Into<SharedString>, theme: &Theme) -> Stateful<Div> {
    scrim(id, theme).rounded(px(crate::theme::card::RADIUS))
}

/// A confirm dialog: `title` (a question: "Delete reviewer?"), `body` (what
/// happens) and the Danger `confirm` button labelled with the verb ("Delete
/// agent"). `id` is its debug selector, and its parts' prefix
/// (`{id}-title`, `{id}-body`, `{id}-error`, `{id}-cancel`,
/// `{id}-confirm`).
pub fn confirm_dialog(
    id: impl Into<SharedString>,
    title: impl Into<SharedString>,
    body: impl Into<SharedString>,
    confirm: impl Into<SharedString>,
    theme: &Theme,
) -> ConfirmDialog {
    let id: SharedString = id.into();
    ConfirmDialog {
        actions: Actions::new(id.clone(), confirm.into(), ButtonKind::Danger),
        id,
        title: title.into(),
        body: body.into(),
        error: None,
        theme: theme.opaque(),
    }
}

/// A confirm dialog under construction. See [`confirm_dialog`].
#[derive(IntoElement)]
pub struct ConfirmDialog {
    id: SharedString,
    title: SharedString,
    body: SharedString,
    error: Option<SharedString>,
    actions: Actions,
    theme: Theme,
}

/// A form dialog: `title` (Heading) over its fields ([`form_field`]) and a
/// Primary `confirm` button ("Save", "Add machine"). `id` is its debug
/// selector, and its parts' prefix (`{id}-title`, `{id}-description`,
/// `{id}-fields`, `{id}-error`, `{id}-destructive`, `{id}-cancel`,
/// `{id}-confirm`).
pub fn form_dialog(
    id: impl Into<SharedString>,
    title: impl Into<SharedString>,
    confirm: impl Into<SharedString>,
    theme: &Theme,
) -> FormDialog {
    let id: SharedString = id.into();
    FormDialog {
        actions: Actions::new(id.clone(), confirm.into(), ButtonKind::Primary),
        id,
        title: title.into(),
        description: None,
        fields: Vec::new(),
        error: None,
        scroll: None,
        footer: None,
        width: FORM_W,
        theme: theme.opaque(),
    }
}

/// A form dialog under construction. See [`form_dialog`]. Its fields go in
/// as children, 20 apart.
#[derive(IntoElement)]
pub struct FormDialog {
    id: SharedString,
    title: SharedString,
    description: Option<SharedString>,
    fields: Vec<AnyElement>,
    error: Option<SharedString>,
    scroll: Option<ScrollHandle>,
    footer: Option<AnyElement>,
    actions: Actions,
    width: f32,
    theme: Theme,
}

/// The footer's buttons, which both dialogs share.
struct Actions {
    id: SharedString,
    confirm: SharedString,
    kind: ButtonKind,
    on_cancel: Option<Handler>,
    on_confirm: Option<Handler>,
    /// Why the confirm can't run yet (its tooltip), when it can't.
    disabled: Option<SharedString>,
    /// The confirm's busy label while its action runs.
    busy: Option<SharedString>,
    focus: Option<DialogFocus>,
    destructive: Option<AnyElement>,
}

macro_rules! footer_builders {
    ($ty:ty) => {
        impl $ty {
            /// What Cancel does (close the dialog, keep the draft's page as
            /// it was).
            pub fn on_cancel(mut self, f: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static) -> Self {
                self.actions.on_cancel = Some(Box::new(f));
                self
            }

            /// What the confirm button does.
            pub fn on_confirm(mut self, f: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static) -> Self {
                self.actions.on_confirm = Some(Box::new(f));
                self
            }

            /// Hold the confirm at 40%, inert, with `why` as its tooltip
            /// (`None` enables it). Only a form dialog holds its confirm
            /// today; a confirm dialog's always runs.
            #[allow(dead_code)]
            pub fn confirm_disabled(mut self, why: Option<impl Into<SharedString>>) -> Self {
                self.actions.disabled = why.map(Into::into);
                self
            }

            /// While the confirm's action runs: its busy label ("Removing…")
            /// after a spinner, inert (`None` when idle).
            pub fn busy(mut self, label: Option<impl Into<SharedString>>) -> Self {
                self.actions.busy = label.map(Into::into);
                self
            }

            /// The footer button the keyboard is on.
            pub fn focus(mut self, focus: Option<DialogFocus>) -> Self {
                self.actions.focus = focus;
                self
            }

            /// A line under the content saying why the action failed or was
            /// refused (`None` clears it): `Small`, `error`, with its icon.
            pub fn error(mut self, error: Option<impl Into<SharedString>>) -> Self {
                self.error = error.map(Into::into);
                self
            }
        }
    };
}

footer_builders!(ConfirmDialog);
footer_builders!(FormDialog);

impl FormDialog {
    /// The line under the title (`Base`, `muted`): what the draft is for.
    pub fn description(mut self, text: impl Into<SharedString>) -> Self {
        self.description = Some(text.into());
        self
    }

    /// Follows the fields' scroll, each field an item of it.
    pub fn scroll(mut self, scroll: &ScrollHandle) -> Self {
        self.scroll = Some(scroll.clone());
        self
    }

    /// A wider dialog than [`FORM_W`] (the rule builder's rows).
    pub fn width(mut self, width: f32) -> Self {
        self.width = width;
        self
    }

    /// The host's own buttons, in place of Cancel and the confirm button.
    pub fn footer(mut self, footer: impl IntoElement) -> Self {
        self.footer = Some(footer.into_any_element());
        self
    }

    /// The destructive action on the footer's far left (a Base `Danger`
    /// button: "Remove workspace"), which opens its own confirm.
    pub fn destructive(mut self, button: impl IntoElement) -> Self {
        self.actions.destructive = Some(button.into_any_element());
        self
    }
}

impl ParentElement for FormDialog {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.fields.extend(elements);
    }
}

impl Actions {
    fn new(id: SharedString, confirm: SharedString, kind: ButtonKind) -> Self {
        Self {
            id,
            confirm,
            kind,
            on_cancel: None,
            on_confirm: None,
            disabled: None,
            busy: None,
            focus: None,
            destructive: None,
        }
    }

    fn render(self, theme: &Theme) -> Div {
        let id = self.id;
        let part = |name: &str| -> SharedString { format!("{id}-{name}").into() };
        let focused = |f: DialogFocus| self.focus == Some(f);
        let size = ButtonSize::Base;
        let cancel = style::button(part("cancel"), "Cancel", ButtonKind::Ghost, size, focused(DialogFocus::Cancel), theme)
            .when_some(self.on_cancel, |b, f| b.on_click(f));
        let confirm = if let Some(busy) = self.busy {
            let spinner = spinner::spinner_sized(part("spinner"), style::button_colors(self.kind, theme).text, BUTTON_SPINNER);
            style::pending_button(part("confirm"), busy, spinner, self.kind, size, theme)
        } else if let Some(why) = self.disabled {
            style::disabled_button(part("confirm"), self.confirm, self.kind, size, theme).tooltip(tooltip(why))
        } else {
            style::button(part("confirm"), self.confirm, self.kind, size, focused(DialogFocus::Confirm), theme)
                .when_some(self.on_confirm, |b, f| b.on_click(f))
        };
        let destructive = self.destructive.map(|d| {
            let selector = part("destructive");
            div().flex_none().debug_selector(move || selector.to_string()).child(d)
        });
        div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(BUTTON_GAP))
            .children(destructive)
            .child(div().flex_1())
            .child(cancel)
            .child(confirm)
    }
}

/// A dialog's error line: the 16pt triangle and `text`, `Small`, `error`.
fn error_line(selector: SharedString, text: SharedString, theme: &Theme) -> Div {
    div()
        .debug_selector(move || selector.to_string())
        .flex()
        .flex_row()
        .items_start()
        .gap(px(ERROR_ICON_GAP))
        .type_style(Type::Small)
        .text_color(theme.error)
        .child(
            // The 16pt icon centered on the first 18pt line.
            div()
                .flex_none()
                .py(px(1.0))
                .child(heroicon(icons::EXCLAMATION_TRIANGLE).size(px(ERROR_ICON)).text_color(theme.error)),
        )
        .child(div().flex_1().min_w_0().child(text))
}

/// A dialog's panel: the raised surface, its shadow, `w` wide, padded `pad`.
fn panel(id: &SharedString, w: f32, pad: f32, theme: &Theme) -> Stateful<Div> {
    let selector = id.clone();
    style::dialog(
        div()
            .id(id.clone())
            .debug_selector(move || selector.to_string())
            .flex()
            .flex_col()
            .w(px(w))
            .max_w_full()
            .max_h_full()
            .p(px(pad))
            .font_family("Geist")
            .type_style(Type::Base)
            .occlude(),
        theme,
    )
}

impl RenderOnce for ConfirmDialog {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        let theme = self.theme;
        let id = self.id;
        let part = |name: &str| -> SharedString { format!("{id}-{name}").into() };
        let selector = |name: SharedString| move || name.to_string();
        panel(&id, CONFIRM_W, CONFIRM_PAD, &theme)
            .child(
                div()
                    .debug_selector(selector(part("title")))
                    .type_style(Type::BaseSemibold)
                    .text_color(theme.text_loud)
                    .child(self.title),
            )
            .child(
                div()
                    .debug_selector(selector(part("body")))
                    .mt(px(CONFIRM_TITLE_BODY_GAP))
                    .type_style(Type::Base)
                    .text_color(theme.foreground)
                    .child(self.body),
            )
            .children(
                self.error
                    .map(|e| error_line(part("error"), e, &theme).mt(px(ERROR_GAP))),
            )
            .child(self.actions.render(&theme).mt(px(FOOTER_GAP)))
    }
}

impl RenderOnce for FormDialog {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        let theme = self.theme;
        let id = self.id;
        let part = |name: &str| -> SharedString { format!("{id}-{name}").into() };
        let selector = |name: SharedString| move || name.to_string();
        let header = div()
            .flex()
            .flex_col()
            .flex_none()
            .gap(px(FORM_TITLE_DESCRIPTION_GAP))
            .child(
                div()
                    .debug_selector(selector(part("title")))
                    .type_style(Type::Heading)
                    .text_color(theme.text_loud)
                    .child(self.title),
            )
            .children(self.description.map(|text| {
                div()
                    .debug_selector(selector(part("description")))
                    .type_style(Type::Base)
                    .text_color(theme.muted)
                    .child(text)
            }));
        // The fields scroll when the window is too short for them; the
        // header and footer stay put.
        let fields = div()
            .id(part("fields"))
            .debug_selector(selector(part("fields")))
            .flex()
            .flex_col()
            .flex_shrink(1.0)
            .min_h_0()
            .gap(px(FIELD_GAP))
            // Room for a focus ring inside what the scroll cuts off.
            .p(px(RING_ROOM))
            .mx(px(-RING_ROOM))
            .mb(px(-RING_ROOM))
            .mt(px(FORM_HEADER_GAP - RING_ROOM))
            .overflow_y_scroll()
            .when_some(self.scroll, |d, scroll| d.track_scroll(&scroll))
            .children(self.fields);
        let footer = match self.footer {
            Some(footer) => div().child(footer),
            None => self.actions.render(&theme),
        };
        panel(&id, self.width, FORM_PAD, &theme)
            .child(header)
            .child(fields)
            .children(
                self.error
                    .map(|e| error_line(part("error"), e, &theme).flex_none().mt(px(FIELD_GAP))),
            )
            .child(footer.flex_none().mt(px(FORM_FOOTER_GAP)))
    }
}

/// One of a form dialog's fields: `label` (`BaseMedium`, `text_loud`), an
/// optional helper under it (`Small`, `muted`), the control full width
/// below, and an error line under the control. `id` is its debug selector,
/// and its parts' prefix (`{id}-label`, `{id}-helper`, `{id}-control`,
/// `{id}-error`).
pub fn form_field(id: impl Into<SharedString>, label: impl Into<SharedString>, theme: &Theme) -> FormField {
    FormField {
        id: id.into(),
        label: label.into(),
        helper: None,
        error: None,
        control: None,
        theme: theme.opaque(),
    }
}

/// A form dialog's field under construction. See [`form_field`].
#[derive(IntoElement)]
pub struct FormField {
    id: SharedString,
    label: SharedString,
    helper: Option<SharedString>,
    error: Option<SharedString>,
    control: Option<AnyElement>,
    theme: Theme,
}

impl FormField {
    /// The helper under the label: what the field affects, or why it's
    /// disabled.
    pub fn helper(mut self, text: impl Into<SharedString>) -> Self {
        self.helper = Some(text.into());
        self
    }

    /// The error under the control (`None` clears it). The control draws
    /// its own error edge.
    pub fn error(mut self, error: Option<impl Into<SharedString>>) -> Self {
        self.error = error.map(Into::into);
        self
    }

    /// The field's control, which takes the dialog's width.
    pub fn control(mut self, control: impl IntoElement) -> Self {
        self.control = Some(control.into_any_element());
        self
    }
}

impl RenderOnce for FormField {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        let theme = self.theme;
        let id = self.id;
        let part = |name: &str| -> SharedString { format!("{id}-{name}").into() };
        let selector = |name: SharedString| move || name.to_string();
        let text = div()
            .flex()
            .flex_col()
            .gap(px(LABEL_HELPER_GAP))
            .child(
                div()
                    .debug_selector(selector(part("label")))
                    .type_style(Type::BaseMedium)
                    .text_color(theme.text_loud)
                    .child(self.label),
            )
            .children(self.helper.map(|text| {
                div()
                    .debug_selector(selector(part("helper")))
                    .type_style(Type::Small)
                    .text_color(theme.muted)
                    .child(text)
            }));
        div()
            .debug_selector(selector(id.clone()))
            .flex()
            .flex_col()
            .flex_none()
            .w_full()
            .child(text)
            .children(self.control.map(|control| {
                div()
                    .debug_selector(selector(part("control")))
                    .w_full()
                    .mt(px(FIELD_CONTROL_GAP))
                    .child(control)
            }))
            .children(
                self.error
                    .map(|e| error_line(part("error"), e, &theme).mt(px(ERROR_GAP))),
            )
    }
}

#[cfg(test)]
mod tests {
    use gpui::{div, px, size, Context, TestAppContext, VisualTestContext, Window, WindowAppearance};
    use shelbi_app::theme::ThemePreference;

    use super::*;
    use crate::theme::style::{button, ButtonKind, ButtonSize};

    struct Fixture(bool);

    impl Render for Fixture {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let theme = *cx.global::<Theme>();
            let dialog = if self.0 {
                form_dialog("test-form", "Edit charlie", "Save changes", &theme)
                    .description("Where it runs and which work it gets.")
                    .destructive(button("test-remove", "Remove workspace", ButtonKind::Danger, ButtonSize::Base, false, &theme))
                    .child(form_field("test-name", "Name", &theme).control(div().h(px(32.0))))
                    .child(
                        form_field("test-tags", "Tags", &theme)
                            .helper("Workflows use tags to pick a workspace.")
                            .error(Some("Use letters, digits and dashes."))
                            .control(div().h(px(32.0))),
                    )
                    .into_any_element()
            } else {
                confirm_dialog("test-confirm", "Delete reviewer?", "Its instructions and skills are deleted.", "Delete agent", &theme)
                    .error(Some("Nothing was deleted."))
                    .into_any_element()
            };
            div().relative().size_full().child(scrim("test-scrim", &theme).child(dialog))
        }
    }

    fn open(cx: &mut TestAppContext, form: bool) -> VisualTestContext {
        cx.update(|cx| cx.set_global(Theme::resolve(ThemePreference::Dark, WindowAppearance::Dark)));
        let window = cx.add_window(move |_, _| Fixture(form));
        let vcx = VisualTestContext::from_window(window.into(), cx);
        vcx.simulate_resize(size(px(1160.0), px(900.0)));
        vcx.run_until_parked();
        vcx
    }

    #[gpui::test]
    fn the_confirm_is_400_wide_centered_with_cancel_then_the_verb_at_the_right(cx: &mut TestAppContext) {
        let mut vcx = open(cx, false);
        let panel = vcx.debug_bounds("test-confirm").expect("the dialog draws");
        assert_eq!(panel.size.width, px(CONFIRM_W));
        assert_eq!(panel.center().x, px(580.0));
        let cancel = vcx.debug_bounds("test-confirm-cancel").unwrap();
        let confirm = vcx.debug_bounds("test-confirm-confirm").unwrap();
        assert!(cancel.origin.x < confirm.origin.x, "Cancel, then the confirm");
        assert_eq!(confirm.origin.x + confirm.size.width, panel.origin.x + panel.size.width - px(CONFIRM_PAD));
        assert_eq!(confirm.size.height, px(32.0), "Base buttons");
        let body = vcx.debug_bounds("test-confirm-body").unwrap();
        let error = vcx.debug_bounds("test-confirm-error").expect("the error line draws");
        assert!(error.origin.y >= body.origin.y + body.size.height);
        assert!(error.origin.y + error.size.height <= confirm.origin.y);
    }

    #[gpui::test]
    fn the_form_dialog_is_560_with_its_destructive_action_far_left(cx: &mut TestAppContext) {
        let mut vcx = open(cx, true);
        let panel = vcx.debug_bounds("test-form").expect("the dialog draws");
        assert_eq!(panel.size.width, px(FORM_W));
        let remove = vcx.debug_bounds("test-form-destructive").unwrap();
        assert_eq!(remove.origin.x, panel.origin.x + px(FORM_PAD));
        let confirm = vcx.debug_bounds("test-form-confirm").unwrap();
        assert_eq!(confirm.origin.x + confirm.size.width, panel.origin.x + panel.size.width - px(FORM_PAD));
        // Fields 20 apart, each control the dialog's width.
        let name = vcx.debug_bounds("test-name").unwrap();
        let tags = vcx.debug_bounds("test-tags").unwrap();
        assert_eq!(tags.origin.y - (name.origin.y + name.size.height), px(FIELD_GAP));
        let control = vcx.debug_bounds("test-name-control").unwrap();
        assert_eq!(control.size.width, px(FORM_W - 2.0 * FORM_PAD));
        // The error goes under the control.
        let tags_control = vcx.debug_bounds("test-tags-control").unwrap();
        let error = vcx.debug_bounds("test-tags-error").unwrap();
        assert!(error.origin.y >= tags_control.origin.y + tags_control.size.height);
    }
}
