//! The checklist of a machine being set up (`tn-setup-ui`): what's done,
//! what's running and what failed, drawn the same in the three places that
//! install Shelbi on another machine: the Connect dialog
//! ([`super::connect_remote`]), the machine screen ([`super::bootstrap`]) and
//! the machine forms ([`super::machine_form`]).
//!
//! The words, the marks and the buttons come from the shared models
//! (`shelbi_app::launch::setup`, `shelbi_app::settings::machine_check`); this
//! paints them. [`begin`] runs a [`HostSetup`] on the background executor.

use std::sync::Arc;
use std::time::Duration;

use gpui::{div, prelude::*, px, AnyElement, App, BackgroundExecutor, ClickEvent, Div, Role, SharedString, Stateful, Window};
use shelbi_app::launch::setup::{HostSetup, SetupFlow, SetupKind, SetupPress};
use shelbi_app::settings::machine_check::StageState;

use crate::assets::{heroicon, icons};
use crate::elements::spinner;
use crate::theme::style::{self, ButtonKind, ButtonSize, Type, Typography};
use crate::theme::Theme;

/// A row's mark.
const MARK: f32 = 16.0;
/// How often a setup's clock runs (it looks at a busy machine now and then).
const TICK: Duration = Duration::from_secs(1);

/// Start `kind` on `host` (its button was pressed), and what wakes when it
/// changes.
pub fn begin(host: &str, kind: SetupKind, cx: &App) -> (HostSetup, async_channel::Receiver<()>) {
    let installer = crate::platform::launch::host_installer(cx);
    // One waiting wake says everything: the flow is read whole.
    let (tx, rx) = async_channel::bounded(1);
    let executor = cx.background_executor().clone();
    let setup = HostSetup::start(
        installer,
        host,
        kind,
        Arc::new(move |job| executor.spawn(async move { job() }).detach()),
        Arc::new(move || {
            let _ = tx.try_send(());
        }),
    );
    (setup, rx)
}

/// Wait for `changed`, or for the setup's clock.
pub async fn turn(changed: &async_channel::Receiver<()>, executor: &BackgroundExecutor) {
    use futures::FutureExt;
    futures::select_biased! {
        _ = changed.recv().fuse() => {}
        _ = executor.timer(TICK).fuse() => {}
    }
}

/// One line: its mark, then `text`.
pub fn row(id: impl Into<SharedString>, state: StageState, text: impl IntoElement, theme: &Theme) -> Div {
    let id: SharedString = id.into();
    let icon = |icon, color| heroicon(icon).size(px(MARK)).text_color(color).into_any_element();
    let mark: AnyElement = match state {
        StageState::Passed => icon(icons::CHECK, theme.success),
        StageState::Running => spinner::spinner_sized(format!("{id}-spinner"), theme.muted, MARK).into_any_element(),
        StageState::Attention => icon(icons::EXCLAMATION_TRIANGLE, theme.warning),
        StageState::Failed => icon(icons::X_MARK, theme.error),
        StageState::Waiting | StageState::Skipped => div()
            .flex()
            .size(px(MARK))
            .items_center()
            .justify_center()
            .child(div().size(px(10.0)).rounded_full().border_1().border_color(theme.muted))
            .into_any_element(),
    };
    let waiting = matches!(state, StageState::Waiting | StageState::Skipped);
    div()
        .debug_selector(move || id.to_string())
        .flex()
        .items_start()
        .gap(px(8.0))
        .w_full()
        .child(div().flex().flex_none().items_center().h(px(20.0)).child(mark))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_color(if waiting { theme.muted } else { theme.foreground })
                .child(text),
        )
}

/// The checklist and what it ended with. Selectors: `host-setup-<n>` and
/// `host-setup-message`.
pub fn checklist(flow: &SetupFlow, theme: &Theme) -> Div {
    let rows = flow
        .rows()
        .into_iter()
        .enumerate()
        .map(|(ix, r)| row(format!("host-setup-{ix}"), r.state, r.text, theme));
    div()
        .debug_selector(|| "host-setup".into())
        .flex()
        .flex_col()
        .gap(px(12.0))
        .w_full()
        .child(div().flex().flex_col().gap(px(6.0)).w_full().type_style(Type::Small).children(rows))
        .children(flow.message().map(|message| {
            div()
                .debug_selector(|| "host-setup-message".into())
                .type_style(Type::Small)
                .text_color(if flow.failed() { theme.error } else { theme.muted })
                .child(message)
        }))
}

/// The checklist's buttons, the main one last. Selectors:
/// `host-setup-cancel`, `-copy`, `-retry` and `-restart`.
pub fn buttons(
    flow: &SetupFlow,
    theme: &Theme,
    on_press: impl Fn(SetupPress, &mut Window, &mut App) + Clone + 'static,
) -> Vec<Stateful<Div>> {
    flow.buttons()
        .into_iter()
        .map(|b| {
            let (id, kind) = match b.press {
                SetupPress::Cancel => ("host-setup-cancel", ButtonKind::Secondary),
                SetupPress::CopyDetails => ("host-setup-copy", ButtonKind::Secondary),
                SetupPress::TryAgain => ("host-setup-retry", ButtonKind::Primary),
                SetupPress::Restart => ("host-setup-restart", ButtonKind::Primary),
            };
            let button = if b.enabled {
                let on_press = on_press.clone();
                style::button(id, b.label, kind, ButtonSize::Base, false, theme)
                    .on_click(move |_: &ClickEvent, window, cx| on_press(b.press, window, cx))
            } else {
                style::disabled_button(id, b.label, kind, ButtonSize::Base, theme)
            };
            button.role(Role::Button).aria_label(b.label)
        })
        .collect()
}
