//! The callout: a toned box for what a page needs to say about itself (a
//! read or write failure, an operation's result, the Linear-managed
//! statuses banner, the PATH warning).
//!
//! ```text
//!  ┌────────────────────────────────────────────────────────────────┐
//!  │ ⚠  Couldn't save config.yaml.                          [Retry] │  12 × 16 padding, 10 corners
//!  │    Permission denied (os error 13)                             │
//!  └────────────────────────────────────────────────────────────────┘
//! ```
//!
//! Its edge is the tone's color at 30%, its fill a soft wash of the tone's
//! chip tint (the `notice` band for a warning, the `danger_fill` and
//! `success_fill` rests for the others), its first sentence `text_loud` and
//! its detail `form_text`, both `Small`.

use gpui::{div, prelude::*, px, AnyElement, App, Hsla, SharedString, Window};

use super::CARD_RADIUS;
use crate::assets::{heroicon, icons, Icon};
use crate::theme::style::{Type, Typography};
use crate::theme::Theme;

/// The callout's icon.
const ICON: f32 = 16.0;
/// The icon to the text.
const ICON_GAP: f32 = 12.0;
/// The tone's color at this opacity is the callout's edge.
const EDGE_OPACITY: f32 = 0.3;
/// How much of its chip tint a callout's fill keeps. The tints are made for
/// a chip or a button, a small mark on the canvas; across a full-width box
/// they read as a solid slab, so a callout lays a fraction of one, a soft
/// wash the text sits on (as Linear's banners do).
const FILL_SHARE: f32 = 0.5;

/// What a callout says about the page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CalloutTone {
    /// Something failed: a write, a read, an operation.
    Error,
    /// Something to know before going on: the managed statuses, a reserved
    /// shortcut, Reduce Transparency.
    Warning,
    /// An operation worked: a connection tested, docs set up.
    Success,
}

impl CalloutTone {
    /// The tone's own color: its icon, and its edge at 30%.
    pub fn color(self, theme: &Theme) -> Hsla {
        match self {
            CalloutTone::Error => theme.error,
            CalloutTone::Warning => theme.warning,
            CalloutTone::Success => theme.success,
        }
    }

    /// The tone's chip tint.
    pub fn tint(self, theme: &Theme) -> Hsla {
        match self {
            CalloutTone::Error => theme.danger_fill,
            CalloutTone::Warning => theme.notice,
            CalloutTone::Success => theme.success_fill,
        }
    }

    /// The callout's fill: [`FILL_SHARE`] of the tone's chip tint.
    pub fn fill(self, theme: &Theme) -> Hsla {
        self.tint(theme).opacity(FILL_SHARE)
    }

    /// The tone's 16pt icon.
    pub fn icon(self) -> Icon {
        match self {
            CalloutTone::Error | CalloutTone::Warning => icons::EXCLAMATION_TRIANGLE,
            CalloutTone::Success => icons::CHECK,
        }
    }

    fn name(self) -> &'static str {
        match self {
            CalloutTone::Error => "error",
            CalloutTone::Warning => "warning",
            CalloutTone::Success => "success",
        }
    }
}

/// A callout in `tone` saying `message` (one sentence: what happened).
/// `id` is its debug selector, and its parts' prefix (`{id}-detail`,
/// `{id}-action`); `{id}-{tone}` marks its tone.
pub fn callout(
    id: impl Into<SharedString>,
    tone: CalloutTone,
    message: impl Into<SharedString>,
    theme: &Theme,
) -> Callout {
    Callout {
        id: id.into(),
        tone,
        message: message.into(),
        detail: None,
        action: None,
        theme: *theme,
    }
}

/// A callout under construction. See [`callout`].
#[derive(IntoElement)]
pub struct Callout {
    id: SharedString,
    tone: CalloutTone,
    message: SharedString,
    detail: Option<SharedString>,
    action: Option<AnyElement>,
    theme: Theme,
}

impl Callout {
    /// The detail after the message (the error itself, what to do).
    pub fn detail(mut self, detail: impl Into<SharedString>) -> Self {
        self.detail = Some(detail.into());
        self
    }

    /// The action on the right (a Small `Secondary` button: Retry, Open
    /// System Settings).
    pub fn action(mut self, action: impl IntoElement) -> Self {
        self.action = Some(action.into_any_element());
        self
    }
}

impl RenderOnce for Callout {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        let theme = self.theme;
        let id = self.id;
        let tone = self.tone;
        let sel = |part: &str| -> SharedString { format!("{id}-{part}").into() };
        let selector = |name: SharedString| move || name.to_string();
        let color = tone.color(&theme);
        let text = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .type_style(Type::Small)
            .child(div().text_color(theme.text_loud).child(self.message))
            .children(self.detail.map(|detail| {
                div()
                    .debug_selector(selector(sel("detail")))
                    .text_color(theme.form_text)
                    .child(detail)
            }));
        div()
            .debug_selector(selector(id.clone()))
            .relative()
            .flex()
            .flex_row()
            .items_start()
            .gap(px(ICON_GAP))
            .w_full()
            .px(px(16.0))
            .py(px(12.0))
            .rounded(px(CARD_RADIUS))
            .border_1()
            .border_color(color.opacity(EDGE_OPACITY))
            .bg(tone.fill(&theme))
            .child(div().absolute().size_0().debug_selector(selector(sel(tone.name()))))
            .child(
                // The 16pt icon centered on the first 18pt line.
                div()
                    .flex_none()
                    .py(px(1.0))
                    .child(heroicon(tone.icon()).size(px(ICON)).text_color(color)),
            )
            .child(text)
            .children(
                self.action
                    .map(|a| div().flex_none().self_center().debug_selector(selector(sel("action"))).child(a)),
            )
    }
}
