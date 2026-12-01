//! The page header's save indicator: what a page that saves itself says
//! about its last write, on the eyebrow's line before the ⋯ menu.
//!
//! ```text
//!  My project                    ◌ Saving…  ⋯     a write in flight
//!  My project                      ✓ Saved  ⋯     for 2s after it lands
//!  My project                               ⋯     then nothing
//! ```
//!
//! Both states are `Small` in `muted`: "Saving…" after a 12pt spinner,
//! "Saved" after the 16pt check. A failed write never says Saved; the page
//! shows its callout instead.
//!
//! [`SaveIndicator`] follows a page's [`SaveStatus`] and holds "Saved" for
//! [`SAVED_FOR`]; [`save_indicator`] draws one state, for a view (or a
//! visual frame) that keeps its own.

use std::time::Duration;

use gpui::{div, prelude::*, px, Context, Div, SharedString, Task, Window};
use shelbi_app::settings::general::SaveStatus;

use crate::assets::{heroicon, icons};
use crate::elements::spinner;
use crate::theme::style::{Type, Typography};
use crate::theme::Theme;

/// How long "Saved" stays after a write lands.
pub const SAVED_FOR: Duration = Duration::from_secs(2);

/// The spinner beside "Saving…".
const SPINNER: f32 = 12.0;
/// The check beside "Saved" (the 16pt grid's check, its stroke the
/// spinner's size).
const CHECK: f32 = 16.0;
/// The icon to the word.
const ICON_GAP: f32 = 4.0;

/// What the indicator shows.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum SaveShown {
    /// Nothing: no write since the page opened, or "Saved" has had its 2s.
    #[default]
    Hidden,
    /// A write is in flight.
    Saving,
    /// The last write landed, under [`SAVED_FOR`] ago.
    Saved,
}

/// The indicator in state `shown`. `id` is its debug selector, and its
/// states' prefix (`{id}-saving`, `{id}-saved`). Hidden, it draws an empty
/// box, so the header keeps its slot.
pub fn save_indicator(id: impl Into<SharedString>, shown: SaveShown, theme: &Theme) -> Div {
    let id: SharedString = id.into();
    let line = |state: &str| {
        let selector = format!("{id}-{state}");
        div()
            .debug_selector(move || selector)
            .flex()
            .flex_row()
            .flex_none()
            .items_center()
            .gap(px(ICON_GAP))
            .type_style(Type::Small)
            .text_color(theme.muted)
    };
    let body = match shown {
        SaveShown::Hidden => None,
        SaveShown::Saving => Some(
            line("saving")
                .child(spinner::spinner_sized(format!("{id}-spinner"), theme.muted, SPINNER))
                .child("Saving…"),
        ),
        SaveShown::Saved => Some(
            line("saved")
                .child(heroicon(icons::CHECK_MENU).size(px(CHECK)).text_color(theme.muted))
                .child("Saved"),
        ),
    };
    let selector = id.clone();
    div()
        .debug_selector(move || selector.to_string())
        .flex()
        .flex_none()
        .children(body)
}

/// A page's save indicator, following its [`SaveStatus`]: "Saving…" while
/// a write is in flight, "Saved" for [`SAVED_FOR`] once it lands, then
/// nothing. A page makes one and calls [`SaveIndicator::follow`] whenever
/// its status changes (calling it again with the same status is a no-op,
/// so a page may call it on every render).
///
/// Debug selectors: `settings-save-indicator`, with
/// `settings-save-indicator-saving` or `-saved` while either shows.
pub struct SaveIndicator {
    shown: SaveShown,
    /// Whether the status last followed was Saved, so "Saved" shows once
    /// per landed write rather than for as long as the status stays Saved.
    was_saved: bool,
    hide: Option<Task<()>>,
}

impl SaveIndicator {
    pub fn new(_: &mut Context<Self>) -> Self {
        Self {
            shown: SaveShown::Hidden,
            was_saved: false,
            hide: None,
        }
    }

    /// What it shows now.
    #[cfg(test)]
    pub fn shown(&self) -> SaveShown {
        self.shown
    }

    /// Follow the page's save `status`.
    pub fn follow(&mut self, status: &SaveStatus, cx: &mut Context<Self>) {
        let landed = status.is_saved() && !self.was_saved;
        self.was_saved = status.is_saved();
        let shown = if status.is_saving() {
            SaveShown::Saving
        } else if landed {
            SaveShown::Saved
        } else if status.is_saved() {
            // Still the write that already showed Saved (or is showing it).
            self.shown
        } else {
            // Idle, or a failed write: the page's callout speaks for it.
            SaveShown::Hidden
        };
        if landed {
            self.hide = Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(SAVED_FOR).await;
                let _ = this.update(cx, |this, cx| {
                    this.shown = SaveShown::Hidden;
                    this.hide = None;
                    cx.notify();
                });
            }));
        } else if shown != SaveShown::Saved {
            self.hide = None;
        }
        if shown != self.shown {
            self.shown = shown;
            cx.notify();
        }
    }
}

impl Render for SaveIndicator {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *cx.global::<Theme>();
        save_indicator("settings-save-indicator", self.shown, &theme)
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use gpui::{div, Context, Entity, TestAppContext, VisualTestContext, Window, WindowAppearance};
    use shelbi_app::theme::ThemePreference;

    use super::*;

    /// A view holding the indicator as a page's header does.
    struct Header(Entity<SaveIndicator>);

    impl Render for Header {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().size_full().child(self.0.clone())
        }
    }

    fn header(cx: &mut TestAppContext) -> (Entity<SaveIndicator>, VisualTestContext) {
        cx.update(|cx| cx.set_global(Theme::resolve(ThemePreference::Dark, WindowAppearance::Dark)));
        let window = cx.add_window(|_, cx| Header(cx.new(SaveIndicator::new)));
        let indicator = window.update(cx, |h, _, _| h.0.clone()).unwrap();
        let vcx = VisualTestContext::from_window(window.into(), cx);
        (indicator, vcx)
    }

    fn follow(indicator: &Entity<SaveIndicator>, status: SaveStatus, vcx: &mut VisualTestContext) {
        indicator.update(vcx, |i, cx| i.follow(&status, cx));
        vcx.run_until_parked();
    }

    fn shown(indicator: &Entity<SaveIndicator>, vcx: &mut VisualTestContext) -> SaveShown {
        indicator.read_with(vcx, |i, _| i.shown())
    }

    #[gpui::test]
    fn saving_then_saved_for_two_seconds_then_nothing(cx: &mut TestAppContext) {
        let (indicator, mut vcx) = header(cx);
        vcx.run_until_parked();
        assert_eq!(shown(&indicator, &mut vcx), SaveShown::Hidden, "nothing before the first write");
        assert!(vcx.debug_bounds("settings-save-indicator").is_some(), "the slot is there");

        follow(&indicator, SaveStatus::Saving, &mut vcx);
        assert_eq!(shown(&indicator, &mut vcx), SaveShown::Saving);
        assert!(vcx.debug_bounds("settings-save-indicator-saving").is_some());

        follow(&indicator, SaveStatus::Saved, &mut vcx);
        assert_eq!(shown(&indicator, &mut vcx), SaveShown::Saved);
        assert!(vcx.debug_bounds("settings-save-indicator-saved").is_some());

        vcx.executor().advance_clock(SAVED_FOR - Duration::from_millis(1));
        vcx.run_until_parked();
        assert_eq!(shown(&indicator, &mut vcx), SaveShown::Saved, "Saved holds for 2s");

        vcx.executor().advance_clock(Duration::from_millis(1));
        vcx.run_until_parked();
        assert_eq!(shown(&indicator, &mut vcx), SaveShown::Hidden);
        assert!(vcx.debug_bounds("settings-save-indicator-saved").is_none());
    }

    #[gpui::test]
    fn a_status_that_stays_saved_shows_saved_once(cx: &mut TestAppContext) {
        let (indicator, mut vcx) = header(cx);
        follow(&indicator, SaveStatus::Saving, &mut vcx);
        follow(&indicator, SaveStatus::Saved, &mut vcx);
        vcx.executor().advance_clock(SAVED_FOR);
        vcx.run_until_parked();
        // A page that follows its status on every render keeps saying
        // Saved; the indicator has had its 2s.
        follow(&indicator, SaveStatus::Saved, &mut vcx);
        assert_eq!(shown(&indicator, &mut vcx), SaveShown::Hidden);

        // The next write shows it again, for a fresh 2s.
        follow(&indicator, SaveStatus::Saving, &mut vcx);
        follow(&indicator, SaveStatus::Saved, &mut vcx);
        vcx.executor().advance_clock(SAVED_FOR / 2);
        follow(&indicator, SaveStatus::Saved, &mut vcx);
        assert_eq!(shown(&indicator, &mut vcx), SaveShown::Saved, "re-following doesn't cut it short");
        vcx.executor().advance_clock(SAVED_FOR / 2);
        vcx.run_until_parked();
        assert_eq!(shown(&indicator, &mut vcx), SaveShown::Hidden);
    }

    #[gpui::test]
    fn a_failed_write_never_says_saved(cx: &mut TestAppContext) {
        let (indicator, mut vcx) = header(cx);
        follow(&indicator, SaveStatus::Saving, &mut vcx);
        follow(&indicator, SaveStatus::Failed("Permission denied".into()), &mut vcx);
        assert_eq!(shown(&indicator, &mut vcx), SaveShown::Hidden, "the page's callout speaks for it");

        // A write that fails while Saved still shows drops it at once.
        follow(&indicator, SaveStatus::Saving, &mut vcx);
        follow(&indicator, SaveStatus::Saved, &mut vcx);
        follow(&indicator, SaveStatus::Saving, &mut vcx);
        follow(&indicator, SaveStatus::Failed("Disk full".into()), &mut vcx);
        assert_eq!(shown(&indicator, &mut vcx), SaveShown::Hidden);
        vcx.executor().advance_clock(SAVED_FOR);
        vcx.run_until_parked();
        assert_eq!(shown(&indicator, &mut vcx), SaveShown::Hidden);
    }
}
