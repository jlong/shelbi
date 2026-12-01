//! The Settings design system's scaffold (`Plans/desktop-settings-redesign.md`,
//! "The Settings design system"): the pieces every Settings page is built
//! from, so pages built in parallel land on the same pixels.
//!
//! - [`page()`]: the centered 800pt column, its eyebrow, title, one-line
//!   description and header actions (the primary action, the save
//!   indicator's slot, the ⋯ menu), callouts under the header, then the
//!   sections 40 apart. The whole page scrolls; the header doesn't stick.
//! - [`section()`]: a section's title, description and action over its
//!   content, and an optional footnote under it.
//! - [`card()`]: the default frame for setting rows, with no fill, a 1px
//!   `divider` edge, 10pt corners and inset rules between its rows.
//! - [`row_inline()`] and [`row_stacked()`]: the setting row's two
//!   patterns, with the error line and the disabled state.
//! - [`footnote()`], [`callout()`], [`empty_state()`], [`skeleton()`] (and
//!   [`Skeleton`], which shows it only after [`SKELETON_DELAY`]).
//! - [`SaveIndicator`] (and [`save_indicator()`]): the header's "Saving…",
//!   then "Saved" for 2s, then nothing.
//! - [`confirm_dialog()`] and [`form_dialog()`] (with [`form_field()`]) over
//!   the [`scrim()`]: the confirm before a destructive action, and the
//!   shape every draft's dialog shares.
//! - [`form_bar()`]: a draft's Save row, pinned to the main area's foot
//!   while the draft differs from disk ([`with_form_bar`]).
//! - [`table`]: the one table component (frame, sortable header, typed
//!   cells, hover and keyboard selection, row actions, narrow wrap,
//!   loading / empty / failed, drag reorder, the inline draft row), over the
//!   toolkit-free sort model in `shelbi_app::settings::table`.
//!
//! Every value is in points and comes from the spec. Spacing uses the
//! Figma scale (2, 4, 6, 8, 12, 16) plus 24, 32, 40 and 80 for layout, and
//! every color is an existing theme role: the scaffold adds none.

mod callout;
mod dialog;
mod empty;
mod form_bar;
mod page;
mod row;
mod save;
mod section;
pub mod table;

pub use callout::{callout, CalloutTone};
pub use dialog::{confirm_dialog, form_dialog, form_field, scrim, DialogFocus, CONFIRM_W};
pub use empty::{empty_state, Skeleton, SKELETON_DELAY};
pub use form_bar::{form_bar, with_form_bar, FormBar};
pub use page::{eyebrow, menu_button, page};
pub use row::{row_inline, row_stacked};
pub use save::SaveIndicator;
pub use section::{card, footnote, section};
// What only the tests and the visual frames reach for.
#[cfg(test)]
pub use dialog::FORM_W;
#[cfg(feature = "visual-check")]
pub use empty::skeleton;
#[cfg(feature = "visual-check")]
pub use save::save_indicator;
#[cfg(any(test, feature = "visual-check"))]
pub use save::SaveShown;

// ---- Page ------------------------------------------------------------------

/// The content column's widest, on every page (forms and tables alike),
/// centered in the main area.
pub const PAGE_MAX_W: f32 = 800.0;
/// The least space either side of the column: below an 880pt main area the
/// column shrinks and keeps this much on each side (a 940pt window's 660pt
/// main area gives a 580pt column).
pub const PAGE_PAD_X: f32 = 40.0;
/// Above the eyebrow.
pub const PAGE_PAD_TOP: f32 = 40.0;
/// Below the last section, so the last card never sits on the window's
/// edge.
pub const PAGE_PAD_BOTTOM: f32 = 80.0;
/// The eyebrow's line ("Global", or the project's name).
pub const EYEBROW_H: f32 = 18.0;
/// The eyebrow's foot to the title's line.
pub const EYEBROW_TITLE_GAP: f32 = 2.0;
/// The title's line to the description's.
pub const TITLE_DESCRIPTION_GAP: f32 = 4.0;
/// The page description's widest (one line).
pub const DESCRIPTION_MAX_W: f32 = 560.0;
/// The header to the first section (or the first callout under it).
pub const HEADER_GAP: f32 = 32.0;
/// Between sections.
pub const SECTION_GAP: f32 = 40.0;
/// Between the callouts stacked under the header.
pub const CALLOUT_GAP: f32 = 8.0;
/// Between the header's actions (the primary action, the save indicator,
/// the ⋯ menu).
pub const HEADER_ACTION_GAP: f32 = 8.0;
/// The ⋯ menu button's side (an X-Small icon button).
pub const MENU_BUTTON: f32 = 24.0;

// ---- Sections and cards ----------------------------------------------------

/// A section title's line to its description's.
pub const SECTION_TITLE_DESCRIPTION_GAP: f32 = 2.0;
/// A section's head (title, description, action) to its content.
pub const SECTION_HEAD_GAP: f32 = 12.0;
/// A section's content to its footnote.
pub const FOOTNOTE_GAP: f32 = 8.0;
/// A card's (and a table's, and a callout's) corners.
pub const CARD_RADIUS: f32 = 10.0;
/// How far in from both of a card's edges the rules between its rows stop.
pub const RULE_INSET: f32 = 16.0;

// ---- Rows ------------------------------------------------------------------

/// A row's padding above and below.
pub const ROW_PAD_Y: f32 = 12.0;
/// A row's padding either side.
pub const ROW_PAD_X: f32 = 16.0;
/// An inline row's least height: a 32pt control plus 12 above and below.
pub const ROW_MIN_H: f32 = 56.0;
/// A row's text column's widest, so descriptions wrap before they reach
/// the control.
pub const ROW_TEXT_MAX_W: f32 = 440.0;
/// A row's label to its description (and a stacked row's text to its
/// control is [`STACK_GAP`]).
pub const LABEL_DESCRIPTION_GAP: f32 = 2.0;
/// The least space between an inline row's text and its control.
pub const ROW_CONTROL_GAP: f32 = 24.0;
/// A stacked row's text to the control below it.
pub const STACK_GAP: f32 = 12.0;
/// A disabled control's opacity (`button/disabled/opacity`).
pub const DISABLED_OPACITY: f32 = 0.4;
/// The error line's icon.
pub const ERROR_ICON: f32 = 16.0;
/// The error line's icon to its text.
pub const ERROR_ICON_GAP: f32 = 6.0;

/// The width an inline row gives each kind of control.
pub mod control_w {
    /// A Select, and the widest a Select grows to.
    pub const SELECT: f32 = 220.0;
    pub const SELECT_MAX: f32 = 280.0;
    /// A text field.
    pub const TEXT: f32 = 280.0;
    /// A path field, its buttons inside it.
    pub const PATH: f32 = 320.0;
    /// A number field, its unit inside it.
    #[cfg_attr(not(feature = "visual-check"), allow(dead_code))]
    pub const NUMBER: f32 = 96.0;
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use gpui::{div, prelude::*, px, size, Context, Entity, TestAppContext, VisualTestContext, Window, WindowAppearance};
    use shelbi_app::theme::ThemePreference;

    use super::*;
    use crate::theme::Theme;

    #[test]
    fn a_remote_projects_eyebrow_names_its_host() {
        assert_eq!(eyebrow("My project", None), "My project");
        assert_eq!(eyebrow("My project", Some("")), "My project");
        assert_eq!(eyebrow("My project", Some("devbox")), "My project · devbox");
    }

    /// A page with one card of rows, as Settings lays one out in the main
    /// area.
    struct Fixture;

    impl Render for Fixture {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let theme = *cx.global::<Theme>();
            div().size_full().child(
                page("settings-test", "Global", "General", &theme)
                    .description("How Shelbi looks and works on this Mac.")
                    .menu(menu_button("settings-test-menu", false, &theme))
                    .child(
                        section("settings-test-section", &theme).title("Appearance").child(
                            card("settings-test-card", &theme)
                                .child(row_inline("settings-test-theme", "Theme", &theme).control(div().w(px(200.0)).h(px(32.0))))
                                .child(
                                    row_inline("settings-test-cli", "Shelbi CLI", &theme)
                                        .description("Used by every agent.")
                                        .error(Some("Choose a file named shelbi."))
                                        .disabled(true)
                                        .control(div().w(px(control_w::PATH)).h(px(32.0))),
                                ),
                        ),
                    ),
            )
        }
    }

    fn themed(cx: &mut TestAppContext) {
        cx.update(|cx| cx.set_global(Theme::resolve(ThemePreference::Dark, WindowAppearance::Dark)));
    }

    fn fixture(cx: &mut TestAppContext, width: f32) -> VisualTestContext {
        themed(cx);
        let window = cx.add_window(|_, _| Fixture);
        let vcx = VisualTestContext::from_window(window.into(), cx);
        vcx.simulate_resize(size(px(width), px(900.0)));
        vcx.run_until_parked();
        vcx
    }

    #[gpui::test]
    fn the_column_centers_at_800_in_a_wide_main_area(cx: &mut TestAppContext) {
        let mut vcx = fixture(cx, 1160.0);
        let column = vcx.debug_bounds("settings-test-column").expect("the column draws");
        assert_eq!(column.size.width, px(PAGE_MAX_W));
        assert_eq!(column.origin.x, px((1160.0 - PAGE_MAX_W) / 2.0));
        assert_eq!(column.origin.y, px(PAGE_PAD_TOP));
    }

    #[gpui::test]
    fn a_narrow_main_area_keeps_40_either_side_of_the_column(cx: &mut TestAppContext) {
        let mut vcx = fixture(cx, 660.0);
        let column = vcx.debug_bounds("settings-test-column").expect("the column draws");
        assert_eq!(column.size.width, px(580.0));
        assert_eq!(column.origin.x, px(PAGE_PAD_X));
        // The card, and the rows in it, take the column's width.
        let card = vcx.debug_bounds("settings-test-card").unwrap();
        assert_eq!(card.size.width, px(580.0));
    }

    #[gpui::test]
    fn an_inline_row_puts_its_control_right_and_its_error_under_the_text(cx: &mut TestAppContext) {
        let mut vcx = fixture(cx, 1160.0);
        let row = vcx.debug_bounds("settings-test-theme").unwrap();
        assert!(row.size.height >= px(ROW_MIN_H), "an inline row is at least 56 tall");
        let control = vcx.debug_bounds("settings-test-theme-control").unwrap();
        assert_eq!(control.origin.x + control.size.width, row.origin.x + row.size.width - px(ROW_PAD_X));
        assert_eq!(control.center().y, row.center().y, "centered on the row");
        let label = vcx.debug_bounds("settings-test-cli-label").unwrap();
        let error = vcx.debug_bounds("settings-test-cli-error").expect("the error line draws");
        let description = vcx.debug_bounds("settings-test-cli-description").unwrap();
        assert!(error.origin.y >= description.origin.y + description.size.height);
        assert_eq!(error.origin.x, label.origin.x, "under the text, not beside it");
    }

    /// A view holding a [`Skeleton`] as a page holds one while it reads.
    struct Loading(Entity<Skeleton>);

    impl Render for Loading {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().size_full().child(self.0.clone())
        }
    }

    #[gpui::test]
    fn the_skeleton_waits_150ms_before_it_shows(cx: &mut TestAppContext) {
        themed(cx);
        let window = cx.add_window(|_, cx| Loading(cx.new(Skeleton::new)));
        let skeleton = window.update(cx, |l, _, _| l.0.clone()).unwrap();
        let mut vcx = VisualTestContext::from_window(window.into(), cx);
        vcx.run_until_parked();
        assert!(vcx.debug_bounds("settings-skeleton-held").is_some());
        assert!(vcx.debug_bounds("settings-skeleton").is_none(), "a fast read never flashes it");

        vcx.executor().advance_clock(SKELETON_DELAY - Duration::from_millis(1));
        vcx.run_until_parked();
        assert!(!skeleton.read_with(&vcx, |s, _| s.is_shown()));
        assert!(vcx.debug_bounds("settings-skeleton").is_none());

        vcx.executor().advance_clock(Duration::from_millis(1));
        vcx.run_until_parked();
        assert!(skeleton.read_with(&vcx, |s, _| s.is_shown()));
        assert!(vcx.debug_bounds("settings-skeleton").is_some(), "shown once the read has run 150ms");
    }
}
