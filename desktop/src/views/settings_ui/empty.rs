//! What a card or table holds while it has nothing to show: the empty state
//! (what's missing and how to add it) and, while a read is in flight, the
//! skeleton.
//!
//! The skeleton appears only once a read has taken [`SKELETON_DELAY`], so a
//! fast read never flashes it ([`Skeleton`]). A page never hides its body
//! without saying why.

use std::time::Duration;

use gpui::{div, prelude::*, px, relative, AnyElement, Context, Div, SharedString, Task, Window};

use super::section::{frame, rule};
use super::{ROW_MIN_H, ROW_PAD_X};
use crate::assets::{heroicon, Icon};
use crate::theme::style::{Type, Typography};
use crate::theme::Theme;

/// How long a read runs before its skeleton shows.
pub const SKELETON_DELAY: Duration = Duration::from_millis(150);

/// The empty state's space above and below.
const EMPTY_PAD_Y: f32 = 32.0;
/// Its icon.
const EMPTY_ICON: f32 = 20.0;
/// The icon to the line.
const EMPTY_ICON_GAP: f32 = 12.0;
/// The line to the hint.
const EMPTY_HINT_GAP: f32 = 2.0;
/// The hint to the action.
const EMPTY_ACTION_GAP: f32 = 16.0;
/// A skeleton's rows.
const SKELETON_ROWS: usize = 3;
/// A skeleton bar's height.
const BAR_H: f32 = 12.0;
/// A skeleton bar's corners.
const BAR_RADIUS: f32 = 4.0;
/// Each bar's share of its row, left to right (as a table's columns read).
const BARS: [f32; 3] = [0.40, 0.25, 0.15];
/// Between a row's bars (a table's columns are 16 apart).
const BAR_GAP: f32 = 16.0;

/// The empty state that goes inside a card or table frame: a 20pt `icon`,
/// `line` (what's missing) and `hint` (how to add it), centered with 32
/// above and below, and the action (a Small `Secondary` button) under
/// them. `id` is its debug selector.
pub fn empty_state(
    id: impl Into<SharedString>,
    icon: Icon,
    line: impl Into<SharedString>,
    hint: impl Into<SharedString>,
    action: Option<AnyElement>,
    theme: &Theme,
) -> Div {
    let id: SharedString = id.into();
    div()
        .debug_selector(move || id.to_string())
        .flex()
        .flex_col()
        .items_center()
        .w_full()
        .py(px(EMPTY_PAD_Y))
        .px(px(ROW_PAD_X))
        .text_center()
        .child(heroicon(icon).size(px(EMPTY_ICON)).text_color(theme.icon))
        .child(
            div()
                .mt(px(EMPTY_ICON_GAP))
                .type_style(Type::BaseMedium)
                .text_color(theme.text_loud)
                .child(line.into()),
        )
        .child(
            div()
                .mt(px(EMPTY_HINT_GAP))
                .type_style(Type::Small)
                .text_color(theme.muted)
                .child(hint.into()),
        )
        .children(action.map(|a| div().mt(px(EMPTY_ACTION_GAP)).child(a)))
}

/// The skeleton a loading card or table shows: its frame with three rows of
/// `toolbar` bars, each row as tall as a setting row and ruled as a card's
/// rows are. [`Skeleton`] shows it only after [`SKELETON_DELAY`].
pub fn skeleton(theme: &Theme) -> Div {
    let row = || {
        div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(BAR_GAP))
            .h(px(ROW_MIN_H))
            .px(px(ROW_PAD_X))
            .children(BARS.map(|share| {
                div()
                    .flex_none()
                    .w(relative(share))
                    .h(px(BAR_H))
                    .rounded(px(BAR_RADIUS))
                    .bg(theme.toolbar)
            }))
    };
    let mut rows = Vec::with_capacity(SKELETON_ROWS * 2);
    for i in 0..SKELETON_ROWS {
        if i > 0 {
            rows.push(rule(theme));
        }
        rows.push(row());
    }
    frame(theme).children(rows)
}

/// A read's skeleton, held back until the read has run for
/// [`SKELETON_DELAY`]. A page makes one when it starts a read and drops it
/// when the read lands; until the delay passes it draws nothing.
///
/// Debug selectors: `settings-skeleton` once shown, `settings-skeleton-held`
/// before.
pub struct Skeleton {
    shown: bool,
    _delay: Task<()>,
}

impl Skeleton {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let delay = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SKELETON_DELAY).await;
            let _ = this.update(cx, |this, cx| {
                this.shown = true;
                cx.notify();
            });
        });
        Self {
            shown: false,
            _delay: delay,
        }
    }

    /// Whether the delay has passed and the skeleton draws.
    #[cfg(test)]
    pub fn is_shown(&self) -> bool {
        self.shown
    }
}

impl Render for Skeleton {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *cx.global::<Theme>();
        if self.shown {
            skeleton(&theme).debug_selector(|| "settings-skeleton".into())
        } else {
            div().debug_selector(|| "settings-skeleton-held".into())
        }
    }
}
